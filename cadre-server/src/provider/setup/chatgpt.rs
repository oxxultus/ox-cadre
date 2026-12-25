//! Managed Codex uses a private credential store. The auth helper pins a session generation,
//! so a process left over from another login cannot request the new account's token.
use super::*;
use crate::net;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header, jwk::JwkSet};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use tokio::net::TcpListener;

const ISSUER: &str = "https://auth.openai.com";
const RESOURCE: &str = "https://api.openai.com/v1";
const DIRECT: &str = "chatgpt.tokens.use.direct";
const PREFIX: &str = "chatgpt-profile:";
const TTL: u64 = 600;

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Registration {
    client_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    subject: Option<String>,
    email: Option<String>,
    redirect_uri: String,
    #[serde(default)]
    sharing_enabled: bool,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Credentials {
    client_id: String,
    access_token: String,
    refresh_token: Option<String>,
    id_token: String,
    issuer: String,
    expires_at: i64,
    earliest_refresh_at: Option<i64>,
    scopes: Vec<String>,
    subject: String,
    email: Option<String>,
}
#[derive(Serialize, Deserialize)]
struct Profile {
    registration: Registration,
    credentials: Credentials,
}
#[derive(Serialize, Deserialize, Default)]
struct Vault {
    registrations: Vec<Registration>,
    selected: Option<String>,
    credentials: Option<Credentials>,
    generation: Uuid,
}
fn check_client(id: &str) -> Result<()> {
    ensure!(
        id.strip_prefix("oaiapp_").is_some_and(|s| !s.is_empty()
            && s.len() <= 100
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')),
        "Invalid client"
    );
    Ok(())
}
fn check_redirect(raw: &str) -> Result<()> {
    let u = Url::parse(raw)?;
    ensure!(
        matches!(u.host_str(), Some("localhost" | "127.0.0.1"))
            && u.port().is_some_and(|p| p != 0)
            && raw == format!("{}/auth/callback", u.origin().ascii_serialization())
            && u.scheme() == "http",
        "Invalid redirect"
    );
    Ok(())
}
fn token(s: &str) -> Result<()> {
    ensure!(
        !s.is_empty() && s.len() <= 16384 && s.bytes().all(|b| b.is_ascii_graphic()),
        "Invalid token"
    );
    Ok(())
}
impl Vault {
    fn read(dir: &Path) -> Result<Self> {
        let path = dir.join("chatgpt.json");
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        let meta = path.symlink_metadata()?;
        ensure!(
            meta.is_file() && meta.len() < 1024 * 1024,
            "Invalid credential store"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ensure!(
                meta.mode() & 0o077 == 0 && meta.nlink() == 1,
                "Unsafe credentials"
            );
        }
        Ok(serde_json::from_slice(&fs::read(path)?)?)
    }
    fn write(&self, dir: &Path) -> Result<()> {
        let mut file = crate::settings::private_file(dir, "")?;
        serde_json::to_writer(&mut file, self)?;
        file.as_file().sync_all()?;
        file.persist(dir.join("chatgpt.json"))?;
        Ok(())
    }
    fn profile(&self, method: &str) -> Result<Option<&Registration>> {
        let id = match method {
            "chatgpt-change-account" => return Ok(None),
            "chatgpt" => match &self.selected {
                Some(id) => id,
                None => return Ok(None),
            },
            _ => method
                .strip_prefix(PREFIX)
                .context("Unknown sign-in method")?,
        };
        Ok(Some(
            self.registrations
                .iter()
                .find(|r| r.client_id == id)
                .context("Unknown profile")?,
        ))
    }
    fn methods(&self) -> Vec<Value> {
        let mut list = vec![
            json!({"id":"chatgpt","name":"Sign in with ChatGPT","type":"agent","description":null}),
            json!({"id":"chatgpt-change-account","name":"Use a different ChatGPT account","type":"agent","description":null}),
        ];
        for (i, r) in self.registrations.iter().enumerate() {
            let mut v = json!({"id":format!("{PREFIX}{}",r.client_id),"name":format!("{} · {}",r.email.as_deref().unwrap_or("ChatGPT"),i+1),"description":null,"type":"agent","canRemove":r.subject.is_none()});
            if let Some(email) = &r.email {
                v["accountEmail"] = json!(email)
            }
            list.push(v);
        }
        list
    }
    fn register(&mut self, r: Registration) -> Result<()> {
        if let Some(existing) = self
            .registrations
            .iter_mut()
            .find(|p| p.client_id == r.client_id)
        {
            ensure!(
                existing.subject.is_none() || existing.subject == r.subject,
                "Account changed"
            );
            *existing = r
        } else {
            ensure!(self.registrations.len() < 30, "Too many accounts");
            self.registrations.push(r);
        }
        Ok(())
    }
}
fn lock_file(dir: &Path) -> Result<fs::File> {
    Ok(fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("chatgpt.lock"))?)
}
struct Endpoints {
    auth: Url,
    token: Url,
    jwks: Url,
    client: reqwest::Client,
}
impl Endpoints {
    async fn discover() -> Result<Self> {
        let client = net::client()?;
        let doc = net::json(
            client.get(format!("{ISSUER}/.well-known/openid-configuration")),
            262144,
        )
        .await?;
        ensure!(doc["issuer"] == ISSUER, "Unknown issuer");
        let endpoint = |key| -> Result<Url> {
            let u = Url::parse(required(&doc, key)?)?;
            ensure!(
                u.origin().ascii_serialization() == ISSUER
                    && u.username().is_empty()
                    && u.password().is_none()
                    && u.fragment().is_none(),
                "Unexpected endpoint"
            );
            Ok(u)
        };
        Ok(Self {
            auth: endpoint("authorization_endpoint")?,
            token: endpoint("token_endpoint")?,
            jwks: endpoint("jwks_uri")?,
            client,
        })
    }
    async fn claims(&self, raw: &str, client: &str) -> Result<Value> {
        token(raw)?;
        let h = decode_header(raw)?;
        ensure!(
            matches!(h.alg, Algorithm::RS256 | Algorithm::ES256),
            "Unsupported signature"
        );
        let keys: JwkSet =
            serde_json::from_value(net::json(self.client.get(self.jwks.clone()), 524288).await?)?;
        let key = keys
            .find(h.kid.as_deref().context("Missing key id")?)
            .context("Unknown issuer key")?;
        let mut v = Validation::new(h.alg);
        v.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        v.set_audience(&[client]);
        v.set_issuer(&[ISSUER]);
        v.validate_nbf = true;
        let c = decode::<Value>(raw, &DecodingKey::from_jwk(key)?, &v)?.claims;
        ensure!(
            c.get("azp").is_none_or(|v| v == client)
                && c["aud"]
                    .as_array()
                    .is_none_or(|a| a.len() <= 1 || c["azp"] == client),
            "Unexpected audience"
        );
        Ok(c)
    }
    async fn verify(&self, p: &Profile) -> Result<()> {
        check_client(&p.credentials.client_id)?;
        let claims = self
            .claims(&p.credentials.id_token, &p.credentials.client_id)
            .await?;
        check_claims(p, &claims)
    }
    async fn exchange(&self, form: &[(&str, &str)]) -> Result<Value> {
        net::json(self.client.post(self.token.clone()).form(form), 131072).await
    }
}
fn expires(v: &Value) -> Result<i64> {
    let ttl = v["expires_in"]
        .as_i64()
        .filter(|n| *n > 0 && *n <= 31536000)
        .context("Bad expiry")?;
    Ok(Utc::now().timestamp_millis() + ttl * 1000)
}
fn earliest(v: &Value) -> Option<i64> {
    let n = &v["earliest_refresh_at"];
    n.as_i64().and_then(|n| n.checked_mul(1000)).or_else(|| {
        chrono::DateTime::parse_from_rfc3339(n.as_str()?)
            .ok()
            .map(|d| d.timestamp_millis())
    })
}
fn scopes(v: &Value) -> Result<Vec<String>> {
    let list: Vec<_> = required(v, "scope")?
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    ensure!(list.iter().any(|s| s == DIRECT), "Sharing not authorized");
    Ok(list)
}
pub(crate) async fn helper(dir: PathBuf, generation: Uuid) -> Result<()> {
    let lock = lock_file(&dir)?;
    lock.lock()?;
    let mut vault = Vault::read(&dir)?;
    ensure!(vault.generation == generation, "Login changed");
    let c = vault.credentials.as_mut().context("Signed out")?;
    let now = Utc::now().timestamp_millis();
    if c.expires_at - now < 90000
        && c.earliest_refresh_at.is_none_or(|n| n <= now)
        && let Some(refresh) = &c.refresh_token
    {
        let endpoints = Endpoints::discover().await?;
        let v = endpoints
            .exchange(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh),
                ("resource", RESOURCE),
                ("client_id", &c.client_id),
            ])
            .await?;
        c.access_token = required(&v, "access_token")?.into();
        token(&c.access_token)?;
        if let Some(raw) = v["refresh_token"].as_str() {
            token(raw)?;
            c.refresh_token = Some(raw.into())
        }
        if let Some(raw) = v["id_token"].as_str() {
            ensure!(
                endpoints.claims(raw, &c.client_id).await?["sub"] == c.subject,
                "Identity changed"
            );
            c.id_token = raw.into();
        }
        c.scopes = scopes(&v)?;
        c.expires_at = expires(&v)?;
        c.earliest_refresh_at = earliest(&v);
        vault.write(&dir)?;
    }
    let c = vault.credentials.context("Missing login")?;
    ensure!(
        c.expires_at > Utc::now().timestamp_millis() && c.scopes.iter().any(|s| s == DIRECT),
        "Token expired"
    );
    token(&c.access_token)?;
    println!("{}", c.access_token);
    Ok(())
}
pub(crate) fn config(dir: &Path) -> Result<Vec<String>> {
    let v = Vault::read(dir)?;
    ensure!(v.credentials.is_some(), "Sign in to ChatGPT first");
    let command = serde_json::to_string(&std::env::current_exe()?)?;
    let args = serde_json::to_string(&json!(["--cadre-codex-token", dir, v.generation]))?;
    Ok(vec![
        "model_provider=\"openai_token_sharing\"".into(),
        format!(
            r#"model_providers.openai_token_sharing={{name="OpenAI Token Sharing",base_url="{RESOURCE}",model_catalog_url="{RESOURCE}/models",wire_api="responses",requires_openai_auth=false,supports_websockets=false,auth={{command={command},args={args},timeout_ms=35000,refresh_interval_ms=60000}}}}"#
        ),
        "features.api_key_model_discovery=true".into(),
        "features.multi_agent=false".into(),
        "features.multi_agent_v2=false".into(),
        "agents.enabled=false".into(),
    ])
}
fn check_claims(p: &Profile, claims: &Value) -> Result<()> {
    let r = &p.registration;
    let c = &p.credentials;
    check_client(&r.client_id)?;
    check_redirect(&r.redirect_uri)?;
    token(&c.access_token)?;
    if let Some(t) = &c.refresh_token {
        token(t)?
    }
    ensure!(
        c.issuer == ISSUER
            && c.client_id == r.client_id
            && c.expires_at > Utc::now().timestamp_millis()
            && c.scopes.iter().any(|s| s == DIRECT),
        "Invalid credentials"
    );
    ensure!(
        required(claims, "sub")? == c.subject
            && r.subject.as_ref() == Some(&c.subject)
            && c.email == r.email
            && claims["email"].as_str() == c.email.as_deref()
            && c.email.as_ref().is_none_or(|s| !s.trim().is_empty()
                && s.len() < 512
                && !s.chars().any(char::is_control)),
        "Unexpected identity"
    );
    if let Some(hash) = claims.get("at_hash") {
        ensure!(
            *hash == URL_SAFE_NO_PAD.encode(&Sha256::digest(c.access_token.as_bytes())[..16]),
            "Wrong access token"
        );
    }
    Ok(())
}

struct Attempt {
    endpoints: Endpoints,
    nonce: String,
    verifier: String,
    expected: Option<Registration>,
    redirect: String,
    state: String,
    snapshot: Value,
    listener: Option<TcpListener>,
}
impl Attempt {
    async fn begin(
        instance: &str,
        environment: &str,
        expected: Option<Registration>,
    ) -> Result<Self> {
        ensure!(
            !environment.trim().is_empty() && environment.len() <= 256,
            "Invalid environment"
        );
        if let Some(r) = &expected {
            check_client(&r.client_id)?;
            check_redirect(&r.redirect_uri)?;
        }
        let endpoints = Endpoints::discover().await?;
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let redirect = format!(
            "http://127.0.0.1:{}/auth/callback",
            listener.local_addr()?.port()
        );
        let (state, verifier, nonce) = (
            auth::random_token(),
            auth::random_token(),
            auth::random_token(),
        );
        let mut url = endpoints.auth.clone();
        {
            let mut pairs = url.query_pairs_mut();
            if let Some(r) = &expected {
                pairs.append_pair("client_id", &r.client_id);
                if let Some(email) = &r.email {
                    pairs.append_pair("login_hint", email);
                }
                if !r.sharing_enabled {
                    pairs.append_pair("prompt", "consent");
                }
            } else {
                pairs
                    .append_pair("client_id", "dynamic_agent_client")
                    .append_pair("agent_name_hint", "Cadre");
            }
            pairs.extend_pairs([
                ("ext_agent_host_id", environment),
                ("response_type", "code"),
                ("redirect_uri", &redirect),
                (
                    "scope",
                    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct",
                ),
                ("resource", RESOURCE),
                ("state", &state),
                ("nonce", &nonce),
                ("code_challenge_method", "S256"),
                (
                    "code_challenge",
                    &URL_SAFE_NO_PAD.encode(Sha256::digest(&verifier)),
                ),
            ]);
        }
        let id = Uuid::new_v4().to_string();
        let snapshot = json!({"instanceId":instance,"flowId":id,"phase":"waiting","credentialOwner":"t3",
            "message":null,"expiresAt":Utc::now()+chrono::TimeDelta::seconds(TTL as i64),"authorizationUrl":url.as_str(),
            "interaction":{"id":id,"type":"browser","url":url.as_str(),"acceptsCallback":true,"requiresConsent":false}});
        Ok(Self {
            endpoints,
            nonce,
            verifier,
            expected,
            redirect,
            state,
            snapshot,
            listener: Some(listener),
        })
    }
    async fn receive(&mut self, mut manual: oneshot::Receiver<String>) -> Result<String> {
        let (tx, mut rx) = mpsc::channel(1);
        let state = self.state.clone();
        let redirect = self.redirect.clone();
        let host = self
            .listener
            .as_ref()
            .context("Closed")?
            .local_addr()?
            .to_string();
        let router = axum::Router::new().route(
            "/auth/callback",
            axum::routing::get(
                move |headers: axum::http::HeaderMap, uri: axum::http::Uri| async move {
                    let raw = format!("{redirect}?{}", uri.query().unwrap_or_default());
                    if headers.get("host").and_then(|h| h.to_str().ok()) != Some(&host)
                        || callback(&raw, &redirect, &state).is_err()
                    {
                        return (axum::http::StatusCode::BAD_REQUEST, "Invalid callback.");
                    }
                    let _ = tx.try_send(raw);
                    (
                        axum::http::StatusCode::OK,
                        "Return to Cadre to check your sign-in.",
                    )
                },
            ),
        );
        let socket = self.listener.take().context("Closed")?;
        let server = axum::serve(socket, router).into_future();
        tokio::select! {
            Ok(url)=&mut manual=>Ok(url),
            Some(url)=rx.recv()=>Ok(url),
            _=server=>bail!("Callback closed"),
        }
    }
    async fn exchange(&self, raw: &str, partial: &mut Option<Registration>) -> Result<Profile> {
        let params = callback(raw, &self.redirect, &self.state)?;
        ensure!(!params.contains_key("error"), "Sign-in declined");
        let client = self
            .expected
            .as_ref()
            .map(|r| &r.client_id)
            .or_else(|| params.get("client_id"))
            .context("Missing client")?;
        check_client(client)?;
        ensure!(
            params.get("client_id").is_none_or(|v| v == client),
            "Client mismatch"
        );
        let code = params.get("code").context("Missing code")?;
        token(code)?;
        let v = self
            .endpoints
            .exchange(&[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("client_id", client),
                ("redirect_uri", &self.redirect),
                ("code_verifier", &self.verifier),
                ("resource", RESOURCE),
            ])
            .await?;
        let id_token = required(&v, "id_token")?;
        let claims = self.endpoints.claims(id_token, client).await?;
        ensure!(claims["nonce"] == self.nonce, "Invalid sign-in");
        let subject = required(&claims, "sub")?.to_owned();
        ensure!(
            self.expected
                .as_ref()
                .and_then(|r| r.subject.as_ref())
                .is_none_or(|s| s == &subject),
            "Account mismatch"
        );
        let email = claims["email"].as_str().map(str::to_owned);
        if self.expected.is_none() {
            *partial = Some(Registration {
                client_id: client.clone(),
                subject: None,
                email: None,
                redirect_uri: self.redirect.clone(),
                sharing_enabled: false,
            });
        }
        let credentials = Credentials {
            client_id: client.clone(),
            access_token: required(&v, "access_token")?.into(),
            refresh_token: v["refresh_token"].as_str().map(str::to_owned),
            id_token: id_token.into(),
            issuer: ISSUER.into(),
            expires_at: expires(&v)?,
            earliest_refresh_at: earliest(&v),
            scopes: scopes(&v)?,
            subject: subject.clone(),
            email: email.clone(),
        };
        let registration = Registration {
            client_id: client.clone(),
            subject: Some(subject),
            email,
            redirect_uri: self.redirect.clone(),
            sharing_enabled: true,
        };
        let profile = Profile {
            credentials,
            registration,
        };
        check_claims(&profile, &claims)?;
        Ok(profile)
    }
}
fn callback(
    raw: &str,
    redirect: &str,
    state: &str,
) -> Result<std::collections::HashMap<String, String>> {
    let url = Url::parse(raw)?;
    ensure!(
        raw.len() <= 16384
            && raw
                .split_once('?')
                .is_some_and(|(base, _)| base == redirect)
            && url.fragment().is_none(),
        "Wrong redirect"
    );
    let mut m = std::collections::HashMap::new();
    for (k, v) in url.query_pairs() {
        ensure!(
            m.insert(k.into_owned(), v.into_owned()).is_none(),
            "Repeated parameter"
        );
    }
    ensure!(
        m.get("state").is_some_and(|s| s == state)
            && (m.contains_key("code") || m.contains_key("error")),
        "Wrong state"
    );
    Ok(m)
}

pub(super) struct Pending {
    redirect: String,
    state: String,
    tx: oneshot::Sender<String>,
}
impl State {
    pub(crate) fn load_profiles(&mut self, dir: &Path) -> Result<()> {
        let v = Vault::read(dir)?;
        self.authenticated = Some(v.credentials.is_some());
        self.logout = true;
        self.chatgpt_methods = Some(v.methods());
        Ok(())
    }
    fn finish(&mut self, p: &Provider, phase: &str) -> Value {
        self.cancel = None;
        self.pending = None;
        self.auth = json!({"phase":phase,"flowId":self.auth["flowId"],"authorizationUrl":null,
            "expiresAt":null,"interaction":null,"message":if phase=="failed"{json!("ChatGPT sign-in failed. Check your account and try again.")}else{Value::Null}});
        self.publish(p);
        self.broadcast_auth(p)
    }
}
impl Provider {
    fn change_login(
        &self,
        edit: impl FnOnce(&mut Vault) -> Result<()>,
        rotate: bool,
    ) -> Result<()> {
        let file = lock_file(&self.directory)?;
        file.try_lock()?;
        let mut v = Vault::read(&self.directory)?;
        edit(&mut v)?;
        let mut pool = self.lock()?;
        if rotate {
            ensure!(pool.running.is_empty(), "Provider busy");
            pool.idle.clear();
            pool.setup.rotate(&self.directory)?;
            v.generation = Uuid::new_v4();
        }
        v.write(&self.directory)?;
        pool.setup.load_profiles(&self.directory)
    }
    fn install_profile(&self, mut p: Profile) -> Result<()> {
        self.change_login(
            |v| {
                p.registration.sharing_enabled = true;
                v.selected = Some(p.registration.client_id.clone());
                v.register(p.registration)?;
                v.credentials = Some(p.credentials);
                Ok(())
            },
            true,
        )
    }
    fn sign_in_done(&self, viewer: Uuid, phase: &str) -> Result<Value> {
        let mut pool = self.lock()?;
        let state = &mut pool.setup;
        state.owner = Some(viewer);
        if state.cancel.is_none() {
            state.auth = Value::Null;
        }
        Ok(state.finish(self, phase))
    }
    pub(super) async fn chatgpt_request(
        &self,
        app: &App,
        viewer: Uuid,
        tag: &str,
        input: &Value,
    ) -> Result<Value> {
        let method = || required(input, "methodId");
        if matches!(tag, "provider.auth.complete" | "provider.auth.cancel") {
            let mut pool = self.lock()?;
            let s = &mut pool.setup;
            ensure!(
                s.owner == Some(viewer)
                    && s.auth["flowId"] == required(input, "flowId")?
                    && s.cancel.is_some(),
                "Unknown sign-in"
            );
            if tag == "provider.auth.cancel" {
                let _ = s.cancel.take().context("No attempt")?.send(());
                return Ok(s.finish(self, "cancelled"));
            }
            let raw = required(input, "callbackUrl")?;
            let pending = s.pending.as_ref().context("Not waiting")?;
            callback(raw, &pending.redirect, &pending.state)?;
            s.pending
                .take()
                .context("Not pending")?
                .tx
                .send(raw.into())
                .map_err(|_| anyhow::anyhow!("Expired sign-in"))?;
            s.auth["authorizationUrl"] = Value::Null;
            return Ok(s.phase(self, "verifying", Value::Null));
        }
        if tag == "provider.chatgpt.reconnect-profile" {
            let v = Vault::read(&self.directory)?;
            return Ok(serde_json::to_value(v.profile(method()?)?)?);
        }
        let lease = self.sessions.clone().try_write_owned()?;
        ensure!(self.lock()?.setup.cancel.is_none(), "Sign-in in progress");
        match tag {
            "provider.auth.removeMethod" => {
                let id = method()?
                    .strip_prefix(PREFIX)
                    .context("Expected saved registration")?;
                self.change_login(
                    |v| {
                        let i = v
                            .registrations
                            .iter()
                            .position(|r| r.client_id == id && r.subject.is_none())
                            .context("Not removable")?;
                        ensure!(
                            v.credentials.as_ref().is_none_or(|c| c.client_id != id),
                            "Account in use"
                        );
                        v.registrations.remove(i);
                        if v.selected.as_deref() == Some(id) {
                            v.selected = None;
                        }
                        Ok(())
                    },
                    false,
                )?;
                self.sign_in_done(viewer, "idle")
            }
            "provider.auth.logout" => {
                self.change_login(
                    |v| {
                        v.credentials = None;
                        Ok(())
                    },
                    true,
                )?;
                self.sign_in_done(viewer, "succeeded")
            }
            "provider.chatgpt.import-profile" => {
                let mut p: Profile = serde_json::from_value(input["profile"].clone())?;
                if p.registration.subject.is_none() {
                    p.registration.subject = Some(p.credentials.subject.clone())
                }
                if p.registration.email.is_none() {
                    p.registration.email = p.credentials.email.clone()
                }
                check_client(&p.registration.client_id)?;
                ensure!(
                    p.credentials.issuer == ISSUER
                        && p.credentials.expires_at > Utc::now().timestamp_millis(),
                    "Invalid issuer or expiry"
                );
                Endpoints::discover().await?.verify(&p).await?;
                ensure!(app.auth.active(viewer), "Session expired");
                self.install_profile(p)?;
                self.sign_in_done(viewer, "succeeded")
            }
            "provider.auth.start" => {
                ensure!(
                    input
                        .get("callbackMode")
                        .is_none_or(|v| v == "server" || v == "client"),
                    "Invalid callback mode"
                );
                let v = Vault::read(&self.directory)?;
                let profile = v
                    .profile(input["methodId"].as_str().unwrap_or("chatgpt"))?
                    .cloned();
                let mut flow = Attempt::begin(
                    &self.instance,
                    required(&app.config["environment"], "environmentId")?,
                    profile,
                )
                .await?;
                let (cancel, stop) = oneshot::channel();
                let (tx, rx) = oneshot::channel();
                let agent =
                    crate::provider::find(app, &self.instance).context("Missing provider")?;
                ensure!(
                    std::ptr::eq(agent.as_ref(), self) && app.auth.active(viewer),
                    "Session expired"
                );
                let state = {
                    let mut pool = self.lock()?;
                    let s = &mut pool.setup;
                    s.owner = Some(viewer);
                    s.cancel = Some(cancel);
                    s.pending = Some(Pending {
                        redirect: flow.redirect.clone(),
                        state: flow.state.clone(),
                        tx,
                    });
                    s.auth = flow.snapshot.clone();
                    s.broadcast_auth(self)
                };
                let app = app.clone();
                tokio::spawn(async move {
                    let _lease = lease;
                    let mut partial = None;
                    let task = async {
                        let raw = flow.receive(rx).await?;
                        {
                            let mut pool = agent.lock()?;
                            let s = &mut pool.setup;
                            ensure!(s.cancel.is_some(), "Cancelled");
                            s.pending = None;
                            s.auth["authorizationUrl"] = Value::Null;
                            s.phase(&agent, "verifying", Value::Null);
                        }
                        flow.exchange(&raw, &mut partial).await
                    };
                    let result = tokio::select! {biased;_=stop=>return, result=timeout(Duration::from_secs(TTL),task)=>result};
                    {
                        let Ok(mut pool) = agent.lock() else { return };
                        if pool.setup.cancel.take().is_none() {
                            return;
                        }
                    }
                    if !app.auth.active(viewer) {
                        let _ = agent.sign_in_done(viewer, "cancelled");
                        return;
                    }
                    let success = match result {
                        Ok(Ok(profile)) => agent.install_profile(profile).is_ok(),
                        _ => {
                            if let Some(reg) = partial {
                                let _ = agent.change_login(|v| v.register(reg), false);
                            }
                            false
                        }
                    };
                    let _ =
                        agent.sign_in_done(viewer, if success { "succeeded" } else { "failed" });
                });
                Ok(state)
            }
            _ => bail!("Unsupported sign-in action"),
        }
    }
}

type Event = Result<Value, Value>;
pub(crate) fn handoff(
    app: App,
    access: auth::Permissions,
    viewer: Uuid,
    input: Value,
) -> tokio_stream::wrappers::ReceiverStream<Event> {
    let (tx, rx) = mpsc::channel(2);
    tokio::spawn(async move {
        let instance = input["instanceId"].as_str().unwrap_or_default();
        let task = async {
            ensure!(
                !instance.is_empty()
                    && instance.len() <= 128
                    && required(&input, "attemptId")?.len() <= 128
                    && required(&input, "returnUrl")?.len() <= 4096,
                "Invalid request"
            );
            let expected = serde_json::from_value(input["profile"].clone())?;
            let mut flow =
                Attempt::begin(instance, required(&input, "environmentId")?, expected).await?;
            let (_manual, rx) = oneshot::channel();
            tx.send(Ok(json!({"phase":"auth","state":flow.snapshot})))
                .await?;
            let raw = flow.receive(rx).await?;
            let p = flow.exchange(&raw, &mut None).await?;
            ensure!(app.auth.active(viewer), "Session expired");
            Ok::<_, anyhow::Error>(json!({"phase":"finished","profile":p}))
        };
        let event = if !access.providers_manage {
            Err(
                json!({"_tag":"EnvironmentAuthorizationError","message":"Missing provider permission","requiredScope":auth::PROVIDERS_MANAGE}),
            )
        } else {
            tokio::select! {
                _=tx.closed()=>return,
                result=timeout(Duration::from_secs(TTL),task)=>match result{
                    Ok(Ok(v))=>Ok(v),
                    _=>Err(json!({"_tag":"ProviderSetupError","instanceId":instance,"operation":"handoff","detail":"ChatGPT handoff failed or expired."})),
                }
            }
        };
        let _ = tx.send(event).await;
    });
    tokio_stream::wrappers::ReceiverStream::new(rx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callback_and_import_are_bound_to_the_selected_account() -> Result<()> {
        let base = "http://127.0.0.1:49152/auth/callback";
        let url = format!("{base}?state=test&code=example");
        assert!(callback(&url, base, "test").is_ok());
        assert!(callback(&url, base, "other").is_err());
        assert!(callback(&format!("{url}&state=test"), base, "test").is_err());
        assert!(callback(&url.replace("49152", "49153"), base, "test").is_err());
        let mut profile: Profile = serde_json::from_value(json!({
            "registration":{"clientId":"oaiapp_example","redirectUri":base,"subject":"alice"},
            "credentials":{"clientId":"oaiapp_example","accessToken":"example","idToken":"example","issuer":ISSUER,
                "expiresAt":Utc::now().timestamp_millis()+60000,"scopes":[DIRECT],"subject":"alice"}
        }))?;
        let claims = json!({"sub":"alice"});
        check_claims(&profile, &claims)?;
        assert!(check_claims(&profile, &json!({"sub":"bob"})).is_err());
        assert!(check_claims(&profile, &json!({"sub":"alice","at_hash":"mismatch"})).is_err());
        profile.credentials.scopes.clear();
        assert!(check_claims(&profile, &claims).is_err());
        let mut vault = Vault::default();
        vault.register(profile.registration.clone())?;
        profile.registration.subject = Some("bob".into());
        assert!(vault.register(profile.registration).is_err());
        Ok(())
    }
}
