//! Outbound links use the peer's OAuth audience, never a normal desktop credential.
pub mod handoff;
pub mod thread;
pub(crate) mod tools;
use crate::{
    App,
    auth::{self, Permissions},
    command::required,
    net, settings,
};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::watch;
use url::Url;
use uuid::Uuid;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Link {
    environment_id: String,
    label: String,
    urls: Vec<String>,
    access: String,
    linked_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    last_reached_at: Option<DateTime<Utc>>,
    last_error: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Record {
    link: Link,
    token: String,
}
struct Active {
    entry: Arc<Record>,
    cancel: watch::Sender<()>,
}
impl Active {
    fn new(entry: Record) -> Self {
        Self {
            entry: Arc::new(entry),
            cancel: watch::channel(()).0,
        }
    }
}
struct Lease {
    entry: Arc<Record>,
    cancel: watch::Receiver<()>,
}
impl Lease {
    async fn ended(&mut self) {
        let ttl = (self.entry.link.expires_at - Utc::now())
            .to_std()
            .unwrap_or_default();
        tokio::select! {_=self.cancel.changed()=>{},_=tokio::time::sleep(ttl)=>{}}
    }
}

type Links = BTreeMap<String, Active>;
pub struct Peers {
    resource: String,
    path: PathBuf,
    http: reqwest::Client,
    links: Mutex<Links>,
    imports: Mutex<()>,
    sending: Mutex<std::collections::HashSet<String>>,
    update: tokio::sync::Mutex<()>,
}

use crate::net::origin;
fn failure(reason: &str) -> Value {
    json!({"_tag":"PeerLinkError","reason":reason,"message":match reason{
        "pairing_rejected"=>"Pairing was refused. Check the code and access level.",
        "self"=>"Choose a different environment.",
        "expired"=>"This link has expired. Pair again.",
        "unknown_link"=>"This environment is no longer linked.",
        "storage"=>"Could not save the link.",
        "disabled"=>"Linked environments require an editable server.",
        "not_a_t3_environment"=>"The address does not match the chosen environment.",
        _=>"Cannot reach this environment. Check its address and connection."
    }})
}
fn denied(scope: &str) -> Value {
    json!({"_tag":"EnvironmentAuthorizationError","requiredScope":scope,"message":"Insufficient access to linked environments."})
}
impl Peers {
    pub fn new(local: &str, dir: &Path, enabled: bool) -> Result<Self> {
        let path = dir.join("peer-credentials.json");
        let mut links = Links::new();
        if enabled && cfg!(any(unix, windows)) && path.try_exists()? {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                let info = path.symlink_metadata()?;
                ensure!(
                    info.mode() & 0o077 == 0 && info.uid() == dir.metadata()?.uid(),
                    "Expected private peer credentials"
                );
            }
            for entry in serde_json::from_value::<Vec<Record>>(settings::read(&path, json!([]))?)? {
                let id = entry.link.environment_id.clone();
                ensure!(
                    entry
                        .link
                        .urls
                        .iter()
                        .all(|u| origin(u).is_ok_and(|v| &v == u))
                        && auth::peer::level(&entry.link.access).is_some()
                        && links.insert(id, Active::new(entry)).is_none(),
                    "Invalid stored peer"
                );
            }
        }
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .connect_timeout(Duration::from_secs(5))
            .build()?;
        Ok(Self {
            path,
            links: Mutex::new(links),
            http,
            resource: format!("{local}/mcp"),
            imports: Default::default(),
            sending: Default::default(),
            update: Default::default(),
        })
    }
    pub fn resource(&self) -> &str {
        &self.resource
    }
    fn links(&self) -> std::sync::MutexGuard<'_, Links> {
        self.links.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn lease(&self, id: &str) -> Result<Lease, Value> {
        let links = self.links();
        let active = links.get(id).ok_or_else(|| failure("unknown_link"))?;
        if active.entry.link.expires_at <= Utc::now() {
            return Err(failure("expired"));
        }
        Ok(Lease {
            entry: active.entry.clone(),
            cancel: active.cancel.subscribe(),
        })
    }
    fn replace(&self, id: &str, next: Option<Record>) -> Result<Option<Arc<Record>>, Value> {
        if !cfg!(any(unix, windows)) {
            return Err(failure("disabled"));
        }
        let mut links = self.links();
        let mut rows: Vec<_> = links
            .iter()
            .filter(|(key, _)| *key != id)
            .map(|(_, v)| v.entry.as_ref())
            .collect();
        if let Some(v) = &next {
            rows.push(v)
        }
        if rows.len() > 64 {
            return Err(failure("storage"));
        }
        settings::save(&self.path, &json!(rows)).map_err(|_| failure("storage"))?;
        let previous = links.remove(id);
        if let Some(v) = next {
            links.insert(id.into(), Active::new(v));
        }
        Ok(previous.map(|a| a.entry))
    }
    async fn describe(&self, address: &str) -> Result<(String, String)> {
        let data = net::json(
            self.http
                .get(format!("{address}/.well-known/t3/environment"))
                .timeout(Duration::from_secs(5)),
            128 * 1024,
        )
        .await?;
        let id = required(&data, "environmentId")?;
        let label = required(&data, "label")?;
        ensure!(
            id.len() <= 256
                && label.len() <= 256
                && data["orchestrationProtocolVersion"] == crate::PROTOCOL,
            "Incompatible descriptor"
        );
        Ok((id.into(), label.into()))
    }
    async fn resolve(&self, entry: &Record) -> Result<String> {
        for url in &entry.link.urls {
            if self
                .describe(url)
                .await
                .is_ok_and(|(id, _)| id == entry.link.environment_id)
            {
                return Ok(url.clone());
            }
        }
        anyhow::bail!("Peer unavailable")
    }
    async fn exchange(
        &self,
        base: &str,
        code: &str,
        access: &str,
    ) -> Result<(String, DateTime<Utc>)> {
        use auth::peer::REDIRECT;
        let post = |path: &str| {
            self.http
                .post(format!("{base}/oauth/mcp/{path}"))
                .timeout(Duration::from_secs(12))
        };
        let reg=net::json(post("register").json(&json!({"client_name":"T3 Code · Cadre","software_id":"t3code-peer-link","redirect_uris":[REDIRECT]})),32768).await?;
        let client = required(&reg, "client_id")?;
        let verifier = auth::random_token();
        let state = Uuid::new_v4().simple().to_string();
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let resource = format!("{base}/mcp");
        let decision=net::json(post("decision").json(&json!({"authorization":{"response_type":"code","client_id":client,
            "redirect_uri":REDIRECT,"code_challenge":challenge,"code_challenge_method":"S256","state":state,"resource":resource},
            "decision":{"_tag":"pairing-code","access":access,"code":code}})),32768).await?;
        let mut redirect = Url::parse(required(&decision, "redirectTo")?)?;
        let mut query = BTreeMap::new();
        for (k, v) in redirect.query_pairs() {
            ensure!(
                query.insert(k.into_owned(), v.into_owned()).is_none(),
                "Duplicate OAuth parameter"
            )
        }
        redirect.set_query(None);
        ensure!(
            redirect.as_str() == REDIRECT
                && query.get("state") == Some(&state)
                && !query.contains_key("error"),
            "Invalid OAuth callback"
        );
        let reply = net::json(
            post("token").form(&[
                ("grant_type", "authorization_code"),
                ("code", query.get("code").context("Missing code")?.as_str()),
                ("client_id", client),
                ("redirect_uri", REDIRECT),
                ("code_verifier", &verifier),
                ("resource", &resource),
            ]),
            65536,
        )
        .await?;
        let token = required(&reply, "access_token")?;
        let ttl = reply["expires_in"]
            .as_i64()
            .filter(|v| *v > 0)
            .context("Missing expiry")?;
        ensure!(
            token.len() <= 16384
                && token.bytes().all(|c| c.is_ascii_graphic())
                && reply["token_type"] == "Bearer",
            "Bad token"
        );
        Ok((
            token.into(),
            Utc::now()
                .checked_add_signed(TimeDelta::try_seconds(ttl).context("Expiry overflow")?)
                .context("Expiry overflow")?,
        ))
    }
    async fn revoke(&self, entry: &Record) -> bool {
        let Ok(base) = self.resolve(entry).await else {
            return false;
        };
        self.http
            .post(format!("{base}/oauth/mcp/revoke"))
            .timeout(Duration::from_secs(8))
            .form(&[
                ("token", entry.token.as_str()),
                ("token_type_hint", "access_token"),
            ])
            .send()
            .await
            .is_ok_and(|r| r.status().is_success())
    }
    async fn link(&self, app: &App, access: Permissions, input: &Value) -> Result<Value, Value> {
        let err = || failure("pairing_rejected");
        let mode = required(input, "access").map_err(|_| err())?;
        if auth::peer::scopes(access, mode).is_none() {
            return Err(err());
        }
        let code = required(input, "pairingCode").map_err(|_| err())?;
        if code.len() > 2048 {
            return Err(err());
        }
        let _lock = self.update.lock().await;
        let mut urls = vec![];
        let mut peer = None;
        for value in std::iter::once(&input["url"])
            .chain(input["alternateUrls"].as_array().into_iter().flatten())
            .take(5)
        {
            let Ok(url) = origin(value.as_str().unwrap_or_default()) else {
                continue;
            };
            if urls.contains(&url) {
                continue;
            }
            let Ok((id, label)) = self.describe(&url).await else {
                continue;
            };
            if input.get("expectedEnvironmentId").is_some_and(|v| v != &id) {
                continue;
            }
            if app.config["environment"]["environmentId"] == id {
                return Err(failure("self"));
            }
            if peer.get_or_insert((id.clone(), label)).0 == id {
                urls.push(url)
            }
        }
        let Some((id, label)) = peer else {
            return Err(failure("not_a_t3_environment"));
        };
        let (token, expires_at) = self
            .exchange(&urls[0], code, mode)
            .await
            .map_err(|_| err())?;
        let now = Utc::now();
        let entry = Record {
            token,
            link: Link {
                environment_id: id.clone(),
                label,
                urls,
                access: mode.into(),
                linked_at: now,
                expires_at,
                last_reached_at: Some(now),
                last_error: None,
            },
        };
        let result = json!(entry.link);
        match self.replace(&id, Some(entry.clone())) {
            Ok(Some(old)) => {
                self.revoke(&old).await;
            }
            Ok(None) => {}
            Err(error) => {
                self.revoke(&entry).await;
                return Err(error);
            }
        }
        Ok(result)
    }
    async fn list(&self, names: bool) -> Value {
        use futures_util::{StreamExt, stream};
        let items: Vec<_> = self.links().values().map(|v| v.entry.clone()).collect();
        let links = stream::iter(items)
            .map(|entry| async move {
                let v = &entry.link;
                let expired = v.expires_at <= Utc::now();
                if names {
                    return (!expired)
                        .then(|| json!({"environmentId":v.environment_id,"label":v.label}));
                }
                let mut data = json!(v);
                data["status"] = json!(if expired {
                    "expired"
                } else if self.resolve(&entry).await.is_ok() {
                    data["lastReachedAt"] = json!(Utc::now());
                    "reachable"
                } else {
                    "unreachable"
                });
                Some(data)
            })
            .buffered(6)
            .filter_map(std::future::ready)
            .collect::<Vec<_>>()
            .await;
        json!({"links":links})
    }
    async fn pair(
        &self,
        lease: Lease,
        p: Permissions,
        link: Option<&Value>,
    ) -> Result<Value, Value> {
        let r = &lease.entry;
        let mut result = json!({"environmentId":r.link.environment_id,"label":r.link.label,"urls":r.link.urls,"type":"unsupported"});
        let mut body = json!({"clientLabel":"Cadre","scopes":p.scopes()});
        if let Some(level) = link {
            if auth::peer::scopes(p, level.as_str().unwrap_or_default()).is_none() {
                return Err(failure("pairing_rejected"));
            }
            body["link"] = json!({"access":level});
        }
        let reason = if r.link.access != "full-access" {
            "link_access"
        } else if let Ok(base) = self.resolve(r).await {
            let res = self
                .http
                .post(format!("{base}/api/peer-link/client-pairing"))
                .bearer_auth(&r.token)
                .timeout(Duration::from_secs(12))
                .json(&body)
                .send()
                .await;
            match res {
                Ok(resp) if resp.status().is_success() => {
                    let credential = net::read(resp, 32768)
                        .await
                        .map_err(|_| failure("incompatible"))?;
                    if lease.cancel.has_changed().is_err() {
                        return Err(failure("unknown_link"));
                    }
                    result["credential"] = json!(
                        required(&credential, "credential").map_err(|_| failure("incompatible"))?
                    );
                    result["expiresAt"] = credential["expiresAt"].clone();
                    result["type"] = json!("credential");
                    return Ok(result);
                }
                Ok(resp) if resp.status().as_u16() == 404 => "version",
                Ok(_) => "refused",
                Err(_) => "unreachable",
            }
        } else {
            "unreachable"
        };
        result["reason"] = json!(reason);
        Ok(result)
    }
}

pub(crate) fn existing(app: &App, id: &Value) -> Result<Value, Value> {
    let lease = app.peers.lease(id.as_str().unwrap_or_default())?;
    Ok(json!(lease.entry.link))
}
pub async fn call(
    app: &App,
    access: Permissions,
    tag: &str,
    input: &Value,
) -> Result<Value, Value> {
    let peers = &app.peers;
    if tag == "peerLinks.names" {
        return Ok(peers.list(true).await);
    }
    if tag == "peerLinks.list" {
        if !access.access_read {
            return Err(denied("access:read"));
        }
        return Ok(peers.list(false).await);
    }
    if matches!(tag, "peerLinks.threadHistoryPage" | "peerLinks.threadItem") {
        return thread::read(app, tag, input).await;
    }
    if !access.access_write {
        return Err(denied("access:write"));
    }
    let id = || required(input, "environmentId").map_err(|_| failure("unknown_link"));
    match tag {
        "peerLinks.link" => peers.link(app, access, input).await,
        "peerLinks.unlink" => {
            let _lock = peers.update.lock().await;
            let Some(previous) = peers.replace(id()?, None)? else {
                return Ok(json!({"removed":false}));
            };
            Ok(json!({"removed":true,"endedThere":peers.revoke(&previous).await}))
        }
        "peerLinks.pairClient" => peers.pair(peers.lease(id()?)?, access, None).await,
        "peerLinks.pairLink" => {
            peers
                .pair(peers.lease(id()?)?, access, Some(&input["access"]))
                .await
        }
        _ => Err(failure("disabled")),
    }
}

pub(crate) struct LinkedPeer {
    lease: Lease,
    base: String,
}

impl Peers {
    pub(crate) fn delegation_targets(&self) -> Value {
        let now = Utc::now();
        let entries = self.links();
        Value::Array(
            entries
                .values()
                .filter_map(|item| {
                    let link = &item.entry.link;
                    (link.expires_at > now && link.access!="read-only").then(||json!({
                "environmentId":link.environment_id, "label":link.label,"access":link.access
            }))
                })
                .collect(),
        )
    }
    pub(crate) fn matches_grant(&self, env: &str, generation: &str) -> bool {
        self.lease(env)
            .is_ok_and(|l| l.entry.link.linked_at.to_rfc3339() == generation)
    }
    pub(crate) async fn linked_peer(&self, env: &str) -> Result<LinkedPeer> {
        let mut lease = self
            .lease(env)
            .map_err(|_| anyhow::anyhow!("Missing link"))?;
        ensure!(lease.entry.link.access != "read-only", "Read-only link");
        let record = lease.entry.clone();
        let base = tokio::select! {_=lease.ended()=>anyhow::bail!("Link revoked"),v=self.resolve(&record)=>v?};
        Ok(LinkedPeer { lease, base })
    }
}
impl LinkedPeer {
    pub(crate) fn generation(&self) -> String {
        self.lease.entry.link.linked_at.to_rfc3339()
    }
    pub(crate) fn label(&self) -> &str {
        &self.lease.entry.link.label
    }
    pub async fn call(&mut self, app: &App, name: &str, args: Value) -> Result<Value> {
        use handoff::mcp;
        let record = self.lease.entry.clone();
        let send = async {
            for attempt in 0..=5 {
                let result = mcp::request(
                    &app.peers,
                    &record,
                    &self.base,
                    name,
                    args.clone(),
                    "full-access/default",
                )
                .await;
                if attempt == 5
                    || result.is_ok()
                    || result.as_ref().is_err_and(|e| e.is::<mcp::Refused>())
                    || name == "t3_project_create"
                {
                    return result;
                }
                tokio::time::sleep(Duration::from_secs(2 << attempt)).await;
            }
            unreachable!()
        };
        tokio::select! {biased;_=self.lease.ended()=>anyhow::bail!("Link revoked"),v=send=>v}
    }
}
