//! CLI account authorization and environment enrollment have independent lifetimes.
use super::*;
use crate::{net, settings};
use anyhow::{Context, Result, anyhow, bail, ensure};
use axum::{
    Router,
    routing::{get, post},
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, Ordering};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::Mutex as AsyncMutex;
mod account;
pub(crate) use account::{Mode, relay_url};
mod activity;
mod device;
use device::device;
pub(super) use device::{Pending, pending};
mod jwt;
mod tunnel;
use jwt::{Identity, Keys};

pub(crate) struct Host {
    env: String,
    dir: PathBuf,
    port: u16,
    identity: Identity,
    http: reqwest::Client,
    link: Mutex<Option<Arc<Link>>>,
    revoked: Mutex<Value>,
    publishing: AtomicBool,
    gate: AsyncMutex<()>,
}
struct Link {
    hold: AtomicBool,
    config: Value,
    keys: Mutex<Keys>,
    refresh: AsyncMutex<Option<std::time::Instant>>,
    verified: tokio::sync::Notify,
    preference: tokio::sync::Notify,
    rejected: tokio::sync::Notify,
    tunnel: tunnel::Connector,
}
fn field<'a>(v: &'a Value, name: &str) -> Result<&'a str> {
    v[name]
        .as_str()
        .filter(|s| !s.is_empty() && s.trim() == *s && s.len() <= 32768)
        .context("Missing Connect field")
}
fn secure(url: &str) -> Result<String> {
    crate::parse_public_origin(url.trim_end_matches('/')).map_err(anyhow::Error::msg)
}
impl Link {
    fn new(config: Value, keys: Keys) -> Result<Self> {
        keys.validate()?;
        secure(field(&config, "relayUrl")?)?;
        secure(field(&config, "relayIssuer")?)?;
        field(&config, "linkId")?;
        field(&config, "cloudUserId")?;
        field(&config, "environmentCredential")?;
        let rt = config
            .get("endpointRuntime")
            .context("Missing endpoint runtime")?;
        if !rt.is_null() {
            ensure!(
                rt["providerKind"] == "cloudflare_tunnel",
                "Unsupported connector"
            );
            field(rt, "connectorToken")?;
        }
        Ok(Self {
            hold: AtomicBool::new(config["holdWebhooksWhileOffline"] == true),
            config,
            keys: Mutex::new(keys),
            refresh: Default::default(),
            verified: Default::default(),
            preference: Default::default(),
            rejected: Default::default(),
            tunnel: Default::default(),
        })
    }
    fn id(&self) -> &str {
        self.config["linkId"].as_str().unwrap()
    }
    fn user(&self) -> &str {
        self.config["cloudUserId"].as_str().unwrap()
    }
    fn url(&self) -> &str {
        self.config["relayUrl"].as_str().unwrap()
    }
    fn issuer(&self) -> &str {
        self.config["relayIssuer"].as_str().unwrap()
    }
    fn managed(&self) -> bool {
        !self.config["endpointRuntime"].is_null()
    }
    async fn post(&self, host: &Host, path: &str, request: Value) -> Result<Value> {
        self.post_segments(host, &path.split('/').collect::<Vec<_>>(), request)
            .await
    }
    // HTTP controls hold the enrollment lock. Revoke before replying instead of waiting on the worker.
    async fn control(&self, app: &App, host: &Host, path: &str, body: Value) -> Result<Value> {
        let result = self.post(host, path, body).await;
        if result.as_ref().is_err_and(|e| {
            e.downcast_ref::<reqwest::Error>()
                .and_then(reqwest::Error::status)
                == Some(StatusCode::UNAUTHORIZED)
        }) {
            host.reject(app, self)?;
        }
        result
    }
    async fn post_segments(&self, host: &Host, path: &[&str], request: Value) -> Result<Value> {
        let mut url = url::Url::parse(self.url())?;
        url.path_segments_mut()
            .map_err(|_| anyhow!("Invalid relay URL"))?
            .extend(["v1", "environments", &host.env])
            .extend(path);
        let req = host
            .http
            .post(url)
            .bearer_auth(field(&self.config, "environmentCredential")?)
            .json(&request);
        let response = req.header("accept", "application/json").send().await?;
        if response.status() == StatusCode::UNAUTHORIZED {
            self.rejected.notify_one();
        }
        net::read(response.error_for_status()?, 256 * 1024).await
    }
}

impl Host {
    pub fn open(dir: &Path, ca: Option<&Path>, port: u16, env: &str) -> Result<Self> {
        let file = dir.join("connect-link.json");
        let data = settings::read(&file, Value::Null)?;
        let link = if data.is_null() || data["revoked"].is_object() {
            None
        } else {
            ensure!(
                data["environmentId"] == env && dir.join("connect-identity.json").is_file(),
                "Connect profile mismatch"
            );
            Some(Arc::new(Link::new(
                data["config"].clone(),
                serde_json::from_value(data["keys"].clone())?,
            )?))
        };
        Ok(Self {
            env: env.into(),
            dir: dir.into(),
            port,
            identity: Identity::open(dir)?,
            http: net::https(ca)?,
            link: Mutex::new(link),
            revoked: Mutex::new(data["revoked"].clone()),
            publishing: AtomicBool::new(false),
            gate: Default::default(),
        })
    }
    fn current(&self) -> Option<Arc<Link>> {
        self.link.lock().unwrap().clone()
    }
    fn matches(&self, link: &Link) -> bool {
        self.current()
            .is_some_and(|old| std::ptr::eq(old.as_ref(), link))
    }
    fn origin(&self) -> Value {
        json!({"localHttpHost":"127.0.0.1","localHttpPort":self.port})
    }
    fn save(&self, config: &Value, keys: &Keys) -> Result<()> {
        settings::save(
            &self.dir.join("connect-link.json"),
            &json!({"environmentId":self.env,"config":config,"keys":keys}),
        )
    }
    fn replace(&self, app: &App, link: Option<Arc<Link>>, revoked: Value) -> Result<()> {
        let mut active = self.link.lock().unwrap();
        let saved = if let Some(new) = &link {
            self.save(&new.config, &new.keys.lock().unwrap())?;
            Ok(())
        } else {
            let record = if revoked.is_null() {
                Value::Null
            } else {
                json!({"environmentId":self.env,"revoked":revoked})
            };
            // Losing write access to the profile must not extend compromised sessions.
            settings::save(&self.dir.join("connect-link.json"), &record)
        };
        *self.revoked.lock().unwrap() = revoked;
        if let Some(prev) = active.take() {
            prev.tunnel.stop()
        }
        let mut state = app.auth.state.lock().unwrap();
        state.clear_connected();
        *active = link;
        drop(state);
        drop(active);
        self.sync_hooks(app);
        self.sync_publishing(app)?;
        saved?;
        settings::save(&self.dir.join("connect-devices.json"), &Value::Null)?;
        app.store.connection()?.execute(
            "DELETE FROM cadre_connect_activity WHERE link_id IS NOT ?1",
            [self.current().as_deref().map(Link::id)],
        )?;
        Ok(())
    }
    pub fn restore(&self, app: &App) -> Result<()> {
        if let Some(link) = self.current() {
            let saved = settings::read(&self.dir.join("connect-devices.json"), Value::Null)?;
            if saved["id"].is_string() && saved["id"] == link.config["linkId"] {
                app.auth.state.lock().unwrap().devices =
                    serde_json::from_value(saved["devices"].clone())?;
            }
        }
        self.sync_hooks(app);
        self.sync_publishing(app)?;
        self.start(app);
        Ok(())
    }
    pub fn publishing(&self) -> bool {
        self.publishing.load(Ordering::Acquire)
    }
    fn sync_publishing(&self, app: &App) -> Result<()> {
        let active = self.current().is_some() && activity::enabled(app)?;
        if self.publishing.swap(active, Ordering::AcqRel) != active
            && app.settings.events.receiver_count() > 0
        {
            let _ = app.settings.events.send(Arc::new(
                json!({"version":1,"type":"snapshot","config":app.configuration()}),
            ));
        }
        Ok(())
    }
    fn sync_hooks(&self, app: &App) {
        let active = self.link.lock().unwrap();
        let base = active.as_ref().and_then(|link| {
            let runtime = link.runtime();
            let suffix = runtime["tunnelName"].as_str()?.rsplit('-').next()?;
            (suffix.len() == 16
                && suffix
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
            .then(|| format!("{}/v1/hooks/{suffix}", link.url()))
        });
        app.scheduled.set_relay(app, base);
    }
    pub fn start(&self, app: &App) {
        if let Some(link) = self.current() {
            link.tunnel.start(app, &link);
        }
    }
    pub fn hostname(&self) -> Option<String> {
        self.current()?.tunnel.hostname()
    }
}

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route(
            "/api/auth/connect-devices/approve",
            post(|State(a), h, Json(v)| async move { device(a, h, v, true).await }),
        )
        .route(
            "/api/auth/connect-devices/revoke",
            post(|State(a), h, Json(v)| async move { device(a, h, v, false).await }),
        )
        .route(
            "/api/connect/link-state",
            get(|State(a), h| async move { run(a, h, Request::Read).await }),
        )
        .route(
            "/api/connect/reachability",
            post(|State(a), h| async move { run(a, h, Request::Check).await }),
        )
        .route(
            "/api/connect/preferences",
            post(|State(a), h, Json(v)| async move { run(a, h, Request::Save(v)).await }),
        )
        .route(
            "/api/connect/live-activity-preference",
            post(|State(a), h, Json(v)| async move { run(a, h, Request::Live(v)).await }),
        )
        .route(
            "/api/connect/unlink",
            post(|State(a), h| async move { run(a, h, Request::Unlink).await }),
        )
        .route(
            "/api/connect/link-proof",
            post(|State(a), h, Json(v)| async move { run(a, h, Request::Proof(v)).await }),
        )
        .route(
            "/api/connect/relay-config",
            post(|State(a), h, Json(v)| async move { run(a, h, Request::Configure(v)).await }),
        )
        .route(
            "/api/t3-connect/health",
            post(|State(a), Json(v)| async move { respond(a, v, false).await }),
        )
        .route(
            "/api/t3-connect/mint-credential",
            post(|State(a), Json(v)| async move { respond(a, v, true).await }),
        )
}

enum Request {
    Read,
    Check,
    Save(Value),
    Live(Value),
    Unlink,
    Proof(Value),
    Configure(Value),
}
fn error(status: StatusCode, message: &str) -> Response {
    let tag = match status {
        StatusCode::BAD_REQUEST => "EnvironmentHttpBadRequestError",
        StatusCode::UNAUTHORIZED => "EnvironmentHttpUnauthorizedError",
        StatusCode::FORBIDDEN => "EnvironmentHttpForbiddenError",
        StatusCode::CONFLICT => "EnvironmentHttpConflictError",
        _ => "EnvironmentHttpInternalServerError",
    };
    (status, Json(json!({"_tag":tag,"message":message}))).into_response()
}
fn bad(message: &str) -> Response {
    error(StatusCode::BAD_REQUEST, message)
}
fn failed() -> Response {
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Could not complete the Connect request.",
    )
}
fn private(v: Value) -> Response {
    (
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::PRAGMA, "no-cache"),
        ],
        Json(v),
    )
        .into_response()
}
async fn run(app: App, headers: HeaderMap, req: Request) -> Response {
    let (session, owner) = {
        let Ok(mut state) = app.auth.state.lock() else {
            return invalid();
        };
        let Some(s) = app.auth.lookup(&mut state, &headers) else {
            return invalid();
        };
        let (id, p) = (s.id, s.permissions);
        let owner = app.cloud.is_some()
            && !headers.contains_key("x-forwarded-proto")
            && state.owners.contains(&id)
            && p.relay_write;
        let (ok, scope) = match req {
            Request::Read | Request::Check => (p.relay_read, RELAY_READ),
            Request::Proof(_) | Request::Configure(_) => (owner, "relay:configure"),
            _ => (p.relay_write, RELAY_WRITE),
        };
        if !ok {
            return (StatusCode::FORBIDDEN,Json(json!({"_tag":"EnvironmentScopeRequiredError","code":"insufficient_scope",
                "requiredScope":if scope=="relay:configure"{RELAY_WRITE}else{scope},"requiredPermission":scope,"traceId":Uuid::new_v4()}))).into_response();
        }
        (id, owner)
    };
    // An HTTP disconnect must not strand a remote preference update half applied.
    tokio::spawn(async move { serve(&app, session, owner, req).await })
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_else(failed)
}
async fn serve(app: &App, id: Uuid, owner: bool, req: Request) -> Result<Response> {
    let host = app.cloud.as_ref();
    let _guard = match host {
        Some(h) => Some(h.gate.lock().await),
        None => None,
    };
    if !app.auth.active(id) {
        return Ok(invalid());
    }
    let link = host.and_then(Host::current);
    let connected = host.zip(link.as_deref());
    match req {
        Request::Proof(input) => {
            let h = host.context("Disabled")?;
            return Ok(match h.proof(&app.environment(), &input) {
                Ok(token) => private(json!(token)),
                Err(_) => bad("Invalid link challenge or endpoint."),
            });
        }
        Request::Configure(input) => {
            let h = host.context("Disabled")?;
            let Ok(new) = prepare(&input, false) else {
                return Ok(bad("Invalid relay configuration."));
            };
            let revoked = h.revoked.lock().unwrap().clone();
            if link.as_ref().is_some_and(|old| old.user() != new.user())
                || (!revoked.is_null() && revoked["cloudUserId"] != new.user())
            {
                return Ok(error(
                    StatusCode::CONFLICT,
                    "Unlink the current account first.",
                ));
            }
            h.replace(app, Some(new.clone()), Value::Null)?;
            h.start(app);
            drop(_guard);
            if new.managed() {
                return Ok(new.tunnel.confirmed().await);
            }
            return Ok(private(
                json!({"ok":true,"endpointRuntimeStatus":{"status":"disabled"}}),
            ));
        }
        Request::Read => {}
        Request::Check => {
            drop(_guard);
            return Ok(Json(tunnel::check(connected).await).into_response());
        }
        Request::Save(input) => {
            let Some(enabled) = input["publishAgentActivity"].as_bool() else {
                return Ok(bad("Expected publishAgentActivity."));
            };
            if let Some(hold) = input.get("holdWebhooksWhileOffline") {
                let Some((h, l)) = connected else {
                    return Ok(bad("Link this environment to Cadre Connect first."));
                };
                if !hold.is_boolean() {
                    return Ok(bad("Expected holdWebhooksWhileOffline."));
                }
                let response = l
                    .control(
                        app,
                        h,
                        "link-preferences",
                        json!({"holdWebhooksWhileOffline":hold}),
                    )
                    .await?;
                ensure!(
                    response["holdWebhooksWhileOffline"] == *hold,
                    "Relay rejected preferences"
                );
                let state = h.link.lock().unwrap();
                let old = state.as_ref().context("No relay")?;
                let mut config = old.snapshot();
                config["holdWebhooksWhileOffline"] = hold.clone();
                h.save(&config, &old.keys.lock().unwrap())?;
                old.hold.store(hold == true, Ordering::Release);
            }
            app.store.connection()?.execute(
                "INSERT INTO cadre_connect_preferences(id,publish_activity) VALUES(1,?1)
                 ON CONFLICT(id) DO UPDATE SET publish_activity=excluded.publish_activity",
                [enabled],
            )?;
            if let Some((h, l)) = connected {
                h.sync_publishing(app)?;
                l.preference.notify_one()
            }
        }
        Request::Live(input) => {
            let Some(enabled) = input["liveActivitiesEnabled"].as_bool() else {
                return Ok(bad("Expected liveActivitiesEnabled."));
            };
            let ok = if let Some((h, l)) = connected {
                l.control(
                    app,
                    h,
                    "live-activity-preference",
                    json!({"cloudUserId":l.user(),"liveActivitiesEnabled":enabled}),
                )
                .await?["ok"]
                    == true
            } else {
                false
            };
            return Ok(Json(json!({"ok":ok})).into_response());
        }
        Request::Unlink => {
            if let Some(h) = host {
                h.replace(app, None, Value::Null)?
            }
            app.store
                .connection()?
                .execute("DELETE FROM cadre_connect_preferences WHERE id=1", [])?;
            return Ok(
                Json(json!({"ok":true,"endpointRuntimeStatus":{"status":"disabled"}}))
                    .into_response(),
            );
        }
    }
    let publish = crate::connect::publishes_activity(&*app.store.connection()?)?;
    let mut result = json!({"linked":link.is_some(),"cloudUserId":link.as_ref().map(|l|l.user()),"relayUrl":link.as_ref().map(|l|l.url()),"relayIssuer":link.as_ref().map(|l|l.issuer()),
         "managedTunnelActive":link.as_ref().is_some_and(|l|l.managed()),"publishAgentActivity":publish,"holdWebhooksWhileOffline":link.as_ref().is_some_and(|l|l.hold.load(Ordering::Acquire)),
         "linkRevoked":false,"linkableHere":owner});
    if let Some(h) = host
        && let Some(v) = h.revoked.lock().unwrap().as_object()
    {
        result.as_object_mut().unwrap().extend(v.clone());
        result["linked"] = json!(true);
        result["linkRevoked"] = json!(true);
    }
    if let Some(name) = host.and_then(Host::hostname) {
        result["tunnelHostname"] = json!(name)
    }
    Ok(Json(result).into_response())
}
fn prepare(input: &Value, cli: bool) -> Result<Arc<Link>> {
    let url = secure(field(input, "relayUrl")?)?;
    let issuer = if input.get("relayIssuer").is_some() {
        secure(field(input, "relayIssuer")?)?
    } else {
        url.clone()
    };
    let keys = Keys::pin(
        input["cloudMintPublicKey"]
            .as_str()
            .context("Missing relay key")?,
    )?;
    let config = json!({"linkId":Uuid::new_v4(),"cli":cli,"relayUrl":url,"relayIssuer":issuer,"cloudUserId":input["cloudUserId"],
        "environmentCredential":input["environmentCredential"],"endpointRuntime":input.get("endpointRuntime").context("Missing runtime")?});
    Ok(Arc::new(Link::new(config, keys)?))
}
fn consume(store: &crate::store::Store, typ: &str, claims: &Value) -> Result<bool> {
    let mut db = store.connection()?;
    let tx = db.transaction()?;
    let now = Utc::now().timestamp();
    tx.execute("DELETE FROM cadre_connect_replay WHERE until_s<?1", [now])?;
    for key in ["nonce", "jti"] {
        let digest = Sha256::digest(json!([typ, key, field(claims, key)?]).to_string());
        if tx.execute(
            "INSERT OR IGNORE INTO cadre_connect_replay VALUES(?1,?2)",
            rusqlite::params![digest.as_slice(), now + 420],
        )? == 0
        {
            return Ok(false);
        }
    }
    tx.commit()?;
    Ok(true)
}
async fn respond(app: App, input: Value, mint: bool) -> Response {
    let unauthorized = || error(StatusCode::UNAUTHORIZED, "Invalid relay proof.");
    let Some(host) = &app.cloud else {
        return unauthorized();
    };
    let Some(link) = host.current() else {
        return unauthorized();
    };
    let Ok(token) = field(&input, "proof") else {
        return unauthorized();
    };
    let (typ, scope) = if mint {
        ("t3-cloud-mint+jwt", "environment:connect")
    } else {
        ("t3-cloud-health+jwt", "environment:status")
    };
    let proof = match link.verify(host, token, typ, 300).await {
        Ok(Some(proof)) => proof,
        Ok(None) => return unauthorized(),
        Err(_) => return failed(),
    };
    if proof["sub"] != link.user()
        || proof["scope"] != json!([scope])
        || field(&proof, "nonce").is_err()
    {
        return unauthorized();
    }
    let thumb = proof["clientProofKeyThumbprint"]
        .as_str()
        .unwrap_or_default();
    if mint
        && (proof["cnf"]["jkt"] != thumb
            || thumb.len() != 43
            || !thumb
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
    {
        return unauthorized();
    }
    let _guard = host.gate.lock().await;
    if !host.matches(&link) {
        return unauthorized();
    }
    match consume(&app.store, typ, &proof) {
        Ok(true) => {}
        Ok(false) => return error(StatusCode::CONFLICT, "Relay proof already consumed."),
        Err(_) => return failed(),
    }
    let now = Utc::now();
    let mut claims = host.claims(link.issuer(), now.timestamp(), 300);
    claims["requestNonce"] = proof["nonce"].clone();
    if !mint {
        let mut reply = json!({"environmentId":host.env,"descriptor":app.environment(),"status":"online","checkedAt":now});
        claims
            .as_object_mut()
            .unwrap()
            .extend(reply.as_object().unwrap().clone());
        reply["proof"] = json!(host.identity.sign("t3-env-health+jwt", claims));
        return private(reply);
    }
    let require = app.settings.require_connect_approval();
    let Ok(mut state) = app.auth.state.lock() else {
        return failed();
    };
    state.purge();
    let approval = require && !state.devices.contains_key(thumb);
    let index = if let Some(i) = state
        .cloud
        .iter()
        .position(|c| approval && c.approval && c.jkt == thumb)
    {
        i
    } else {
        if state.cloud.len() >= 128 {
            return failed();
        }
        let expires = now + TimeDelta::minutes(if approval { 10 } else { 2 });
        let grant = Pending {
            id: Uuid::new_v4(),
            credential: Credential {
                token: random_token(),
                expires,
            },
            jkt: thumb.into(),
            approval,
            client: None,
            scopes: available(&app).scopes(),
        };
        state.emit("pairingLinkUpserted", grant.describe());
        state.cloud.push(grant);
        state.cloud.len() - 1
    };
    let credential = &state.cloud[index].credential;
    claims["exp"] = json!(credential.expires.timestamp());
    claims["credential"] = json!(credential.token);
    claims["clientProofKeyThumbprint"] = json!(thumb);
    private(
        json!({"credential":credential.token,"expiresAt":credential.expires,"proof":host.identity.sign("t3-env-mint+jwt",claims)}),
    )
}

pub(crate) struct Delivery {
    pub id: String,
    pub received: DateTime<Utc>,
}
pub(crate) async fn delivery(
    app: &App,
    headers: &HeaderMap,
    hook: &str,
) -> Result<Option<Delivery>> {
    let Some(host) = &app.cloud else {
        return Ok(None);
    };
    let Some(link) = host.current() else {
        return Ok(None);
    };
    let get = |k: &str| headers.get(k)?.to_str().ok();
    let (Some(token), Some(id), Some(stamp)) = (
        get("x-t3-relay-delivery"),
        get("x-t3-relay-delivery-id"),
        get("x-t3-relay-received-at"),
    ) else {
        return Ok(None);
    };
    let Some(data) = link
        .verify(host, token, "t3-relay-hook-delivery+jwt", 25 * 3600)
        .await?
    else {
        return Ok(None);
    };
    if !host.matches(&link)
        || data["deliveryId"] != id
        || data["receivedAt"] != stamp
        || data["hookId"] != hook
        || id.trim().is_empty()
    {
        return Ok(None);
    }
    Ok(stamp.parse().ok().map(|received| Delivery {
        id: id.into(),
        received,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    #[test]
    fn revocation_closes_cloud_sessions_and_pending_requests_but_keeps_the_owner() {
        let primary = random_token();
        let auth = Auth::new(primary.clone(), None, 0, false, random_token());
        let issue = |token: &str| {
            auth.issue(
                token,
                Permissions::default(),
                None,
                None,
                None,
                &HeaderMap::new(),
            )
            .unwrap()
        };
        issue(&primary);
        let paired = {
            let mut state = auth.state.lock().unwrap();
            assert_eq!(
                access::issue(&mut state, Permissions::default(), json!({})).status(),
                StatusCode::OK
            );
            state.pairs[0].credential.token.clone()
        };
        issue(&paired);
        let mut state = auth.state.lock().unwrap();
        let client = state.sessions.last().unwrap();
        let (id, alive) = (client.id, client.alive.subscribe());
        state.connected.insert(id, "phone".into());
        state.devices.insert("phone".into(), json!({}));
        state.cloud.push(Pending {
            id: Uuid::new_v4(),
            credential: Credential {
                token: random_token(),
                expires: Utc::now() + TimeDelta::minutes(2),
            },
            jkt: "other".into(),
            approval: true,
            client: None,
            scopes: vec![],
        });
        state.clear_connected();
        assert!(alive.has_changed().is_err());
        assert!(state.cloud.is_empty() && state.devices.is_empty() && state.connected.is_empty());
        assert_eq!(state.sessions.len(), 1);
        assert!(state.owners.contains(&state.sessions[0].id));
    }

    #[test]
    fn rejecting_replayed_claims_is_atomic_across_restarts() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let record = |store: &Store, jti: &str, nonce: &str| {
            consume(
                store,
                "t3-cloud-mint+jwt",
                &json!({"jti":jti,"nonce":nonce}),
            )
        };
        {
            let store = Store::editable(&dir.path().canonicalize()?)?;
            assert!(record(&store, "first", "one")?);
        }
        let store = Store::editable(&dir.path().canonicalize()?)?;
        assert!(!record(&store, "first", "two")?);
        assert!(!record(&store, "second", "one")?);
        assert!(record(&store, "second", "two")?);
        Ok(())
    }
}
