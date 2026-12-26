pub mod access;
pub mod connect;
pub mod dpop;
pub mod oauth;
pub mod peer;
use access::{READ_ACCESS, WRITE_ACCESS};
use axum::{
    Form, Json,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, TimeDelta, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Mutex;
use subtle::ConstantTimeEq;
use tokio::{
    sync::{OwnedSemaphorePermit, broadcast, watch},
    time::Instant,
};
use uuid::Uuid;

use crate::App;

pub(crate) const OPERATE: &str = "orchestration:operate";
const READ: &str = "orchestration:read";
const TOKEN: &str = "urn:ietf:params:oauth:token-type:access_token";
const BOOTSTRAP: &str = "urn:t3:params:oauth:token-type:environment-bootstrap";
const GRANT: &str = "urn:ietf:params:oauth:grant-type:token-exchange";
const SESSION_SECONDS: i64 = 3600;

pub fn random_token() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

struct Credential {
    token: String,
    expires: DateTime<Utc>,
}

impl Credential {
    fn matches(&self, input: &str) -> bool {
        self.expires > Utc::now() && bool::from(self.token.as_bytes().ct_eq(input.as_bytes()))
    }
}

struct Session {
    client: Value,
    issued_at: DateTime<Utc>,
    bound: Option<dpop::Binding>,
    mcp: Option<oauth::Client>,
    permissions: Permissions,
    id: Uuid,
    access: Credential,
    tickets: Vec<Credential>,
    media_tickets: Vec<Credential>,
    browser: bool,
    alive: watch::Sender<()>,
    last_connected: Option<DateTime<Utc>>,
    connections: usize,
}

struct StateData {
    owners: std::collections::HashSet<Uuid>,
    connected: std::collections::HashMap<Uuid, String>,
    cloud: Vec<connect::Pending>,
    devices: std::collections::BTreeMap<String, Value>,
    replays: dpop::Replays,
    pending: Option<Credential>,
    sessions: Vec<Session>,
    pairs: Vec<access::Pair>,
    grants: Vec<peer::Grant>,
    revision: u64,
    events: broadcast::Sender<std::sync::Arc<Value>>,
}

pub struct Auth {
    turns: Mutex<std::collections::HashMap<Uuid, std::sync::Weak<()>>>,
    pub(crate) dev_token: Option<String>,
    mcp_key: String,
    state: Mutex<StateData>,
    desktop: Option<String>,
    cookie: String,
    proxied: bool,
}

fn desktop_token(secret: &str, input: &str) -> bool {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    let current = Utc::now().timestamp() / (12 * 60 * 60);
    (current - 1..=current + 1).any(|window| {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC key");
        mac.update(format!("t3-desktop-bootstrap:{window}").as_bytes());
        let expected = format!("{:x}", mac.finalize().into_bytes());
        bool::from(expected.as_bytes().ct_eq(input.as_bytes()))
    })
}

impl Auth {
    pub fn new(
        credential: String,
        desktop: Option<String>,
        port: u16,
        proxied: bool,
        mcp_key: String,
    ) -> Self {
        let pending = desktop.is_none().then(|| Credential {
            token: credential,
            expires: Utc::now() + TimeDelta::minutes(5),
        });
        Self {
            turns: Default::default(),
            dev_token: None,
            state: Mutex::new(StateData {
                owners: Default::default(),
                connected: Default::default(),
                cloud: Vec::new(),
                devices: Default::default(),
                replays: dpop::Replays::default(),
                pending,
                sessions: Vec::new(),
                pairs: Vec::new(),
                grants: Vec::new(),
                revision: 0,
                events: broadcast::channel(256).0,
            }),
            mcp_key,
            desktop,
            proxied,
            cookie: if proxied {
                format!("__Host-cadre_rust_{port}")
            } else {
                format!("cadre_rust_{port}")
            },
        }
    }

    pub(crate) fn peer_git(&self, id: Uuid) -> bool {
        self.state.lock().is_ok_and(|state| {
            state.sessions.iter().any(|s| {
                s.id == id
                    && s.mcp.as_ref().is_some_and(|m| m.peer)
                    && s.permissions.git_write
                    && s.access.expires > Utc::now()
            })
        })
    }
    // These handles have no cookie, bearer, OAuth grant or network login.
    pub(crate) fn register_turn(&self, id: Uuid, lease: &std::sync::Arc<()>) {
        let mut turns = self.turns.lock().unwrap_or_else(|e| e.into_inner());
        turns.retain(|_, v| v.strong_count() > 0);
        turns.insert(id, std::sync::Arc::downgrade(lease));
    }
    pub(crate) fn active_turn(&self, id: Uuid) -> bool {
        self.turns
            .lock()
            .is_ok_and(|m| m.get(&id).is_some_and(|v| v.strong_count() > 0))
    }
    pub(crate) fn active_mcp(&self, id: Uuid) -> bool {
        self.active_turn(id) || self.active(id)
    }
    pub fn active(&self, id: Uuid) -> bool {
        self.state.lock().is_ok_and(|state| {
            state
                .sessions
                .iter()
                .any(|s| s.id == id && s.access.expires > Utc::now())
        })
    }

    pub fn descriptor(&self) -> Value {
        json!({"policy":if self.proxied{"remote-reachable"}else{"loopback-browser"},"sessionCookieName":self.cookie,
            "bootstrapMethods":[if self.desktop.is_some(){"desktop-bootstrap"}else{"one-time-token"}],
            "sessionMethods":["bearer-access-token","browser-session-cookie","dpop-access-token"]})
    }

    fn issue(
        &self,
        input: &str,
        permissions: Permissions,
        requested: Option<&str>,
        client: Option<Value>,
        proof: Option<dpop::Proof>,
        headers: &HeaderMap,
    ) -> Option<Value> {
        let browser = client.is_none();
        let client = client.unwrap_or_else(|| json!({"deviceType":"unknown"}));
        let mut state = self.state.lock().ok()?;
        let now = Utc::now();
        state.purge();
        if state.sessions.len() >= 128 {
            return None;
        }
        let id = Uuid::new_v4();
        let cloud = state.cloud.iter().position(|c| c.credential.matches(input));
        let (permissions, bound, pair) = if let Some(index) = cloud {
            let p = proof?;
            if browser || state.cloud[index].approval || state.cloud[index].jkt != p.thumbprint {
                return None;
            }
            (
                permissions,
                Some(p.bind(self, id, &mut state.replays, false).ok()?),
                None,
            )
        } else if let Some(i) = state
            .pairs
            .iter()
            .position(|p| p.mcp.is_none() && p.credential.matches(input))
        {
            let delegated = state.pairs[i].permissions.grant(requested)?;
            let bound = proof
                .map(|p| p.bind(self, id, &mut state.replays, true))
                .transpose()
                .ok()?;
            (delegated, bound, Some(i))
        } else {
            if !self.proxied && headers.contains_key("x-forwarded-proto") {
                return None;
            }
            if let Some(secret) = &self.desktop {
                if !desktop_token(secret, input) {
                    return None;
                }
            } else if !self.dev_token.as_deref().is_some_and(|token| {
                browser && bool::from(token.as_bytes().ct_eq(input.as_bytes()))
            }) && !state.pending.as_ref()?.matches(input)
            {
                return None;
            }
            let bound = proof
                .map(|p| p.bind(self, id, &mut state.replays, false))
                .transpose()
                .ok()?;
            (permissions, bound, None)
        };
        let access = Credential {
            token: random_token(),
            expires: now
                + if bound.as_ref().is_some_and(|b| b.renewable) {
                    dpop::WINDOW
                } else {
                    TimeDelta::seconds(SESSION_SECONDS)
                },
        };
        let session = Session {
            client,
            issued_at: now,
            bound,
            mcp: None,
            permissions,
            id,
            access,
            tickets: Vec::new(),
            media_tickets: Vec::new(),
            browser,
            alive: watch::channel(()).0,
            last_connected: None,
            connections: 0,
        };
        if let Some(store) = &state.replays.store {
            store.save(&session).ok()?;
        }
        if let Some(i) = pair {
            state.remove_pair(i);
        } else if let Some(i) = cloud {
            let key = state.cloud[i].jkt.clone();
            state.connected.insert(id, key);
            state.remove_pending(i);
        } else {
            if !self.proxied {
                state.owners.insert(id);
            }
            state.pending = None;
        }
        let mut reply = if session.bound.is_some() {
            dpop::issued(&session, now)
        } else {
            json!({"access_token":session.access.token,"token_type":"Bearer","issued_token_type":TOKEN,
            "scope":permissions.scopes().join(" "),"expires_in":SESSION_SECONDS,"expiresAt":session.access.expires})
        };
        if browser {
            reply["localOwner"] = json!(state.owners.contains(&id));
        }
        state.emit("clientUpserted", session.describe(Uuid::nil()));
        state.sessions.push(session);
        Some(reply)
    }

    fn lookup<'a>(&self, state: &'a mut StateData, headers: &HeaderMap) -> Option<&'a mut Session> {
        let browser = !headers.contains_key(header::AUTHORIZATION);
        let signed = authorization(headers, "DPoP");
        let token = if browser {
            let mut values = headers
                .get_all(header::COOKIE)
                .iter()
                .filter_map(|v| v.to_str().ok())
                .flat_map(|v| v.split(';'))
                .filter_map(|pair| pair.trim().split_once('='))
                .filter(|(name, _)| *name == self.cookie);
            let (_, value) = values.next()?;
            if values.next().is_some() {
                return None;
            }
            value
        } else {
            signed.or_else(|| bearer(headers))?
        };
        state.sessions.iter_mut().find(|s| {
            !(headers.contains_key("x-forwarded-proto") && state.owners.contains(&s.id))
                && s.mcp.is_none()
                && s.browser == browser
                && s.bound.is_some() == signed.is_some()
                && s.access.matches(token)
        })
    }

    pub fn is_authenticated(&self, headers: &HeaderMap) -> bool {
        self.state
            .lock()
            .is_ok_and(|mut state| self.lookup(&mut state, headers).is_some())
    }

    pub fn can_operate(&self, headers: &HeaderMap) -> bool {
        self.state.lock().is_ok_and(|mut state| {
            self.lookup(&mut state, headers)
                .is_some_and(|s| s.permissions.editable)
        })
    }

    pub fn media(
        &self,
        headers: &HeaderMap,
        ticket: Option<&str>,
    ) -> Option<(Permissions, DateTime<Utc>, watch::Receiver<()>)> {
        let mut state = self.state.lock().ok()?;
        let session = if let Some(value) = ticket {
            if headers.contains_key(header::AUTHORIZATION) {
                return None;
            }
            state.sessions.iter().find(|s| {
                !(headers.contains_key("x-forwarded-proto") && state.owners.contains(&s.id))
                    && s.access.expires > Utc::now()
                    && s.media_tickets.iter().any(|t| t.matches(value))
            })?
        } else {
            self.lookup(&mut state, headers)?
        };
        Some((
            session.permissions,
            session.access.expires,
            session.alive.subscribe(),
        ))
    }

    pub async fn wait_expired(&self, id: Uuid, mut expires: DateTime<Utc>) {
        loop {
            tokio::time::sleep((expires - Utc::now()).to_std().unwrap_or_default()).await;
            let Some(next) = self.state.lock().ok().and_then(|s| {
                s.sessions
                    .iter()
                    .find(|s| s.id == id && s.access.expires > Utc::now())
                    .map(|s| s.access.expires)
            }) else {
                return;
            };
            expires = next;
        }
    }

    pub fn authorize_socket(
        &self,
        headers: &HeaderMap,
        ticket: Option<&str>,
        proof: Option<dpop::Proof>,
    ) -> Option<(DateTime<Utc>, Permissions, Uuid)> {
        let mut state = self.state.lock().ok()?;
        if let Some(value) = ticket {
            if headers.contains_key(header::AUTHORIZATION) {
                return None;
            }
            let StateData {
                sessions,
                replays,
                owners,
                ..
            } = &mut *state;
            for session in sessions {
                if !(headers.contains_key("x-forwarded-proto") && owners.contains(&session.id))
                    && session.access.expires > Utc::now()
                    && let Some(i) = session.tickets.iter().position(|t| t.matches(value))
                {
                    dpop::check_ticket(session, proof, replays).ok()?;
                    session.tickets.swap_remove(i);
                    return Some((session.access.expires, session.permissions, session.id));
                }
            }
            return None;
        }
        // Cookies alone are never a WebSocket credential.
        headers.get(header::AUTHORIZATION)?;
        let session = self.lookup(&mut state, headers)?;
        Some((session.access.expires, session.permissions, session.id))
    }
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    authorization(headers, "Bearer")
}

fn authorization<'a>(headers: &'a HeaderMap, scheme: &str) -> Option<&'a str> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let (kind, token) = values.next()?.to_str().ok()?.split_once(' ')?;
    (kind.eq_ignore_ascii_case(scheme) && values.next().is_none()).then_some(token)
}

pub const PREVIEW: &str = "preview:operate";
pub const MAINTAIN: &str = "environment:maintain";
pub const DIAGNOSTICS: &str = "diagnostics:read";
pub const SETTINGS_WRITE: &str = "settings:write";
pub const FILE_WRITE: &str = "filesystem:write";
pub const FILE_READ: &str = "filesystem:read";
pub const PROVIDERS_MANAGE: &str = "providers:manage";
pub const GIT_WRITE: &str = "source-control:write";
pub const RELAY_READ: &str = "relay:read";
pub const RELAY_WRITE: &str = "relay:write";
pub const TERMINAL_READ: &str = "terminal:read";
pub const TERMINAL_OPERATE: &str = "terminal:operate";

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Permissions {
    pub editable: bool,
    pub settings_write: bool,
    pub preview: bool,
    pub maintain: bool,
    pub diagnostics: bool,
    pub access_read: bool,
    pub access_write: bool,
    pub file_read: bool,
    pub file_write: bool,
    pub git_write: bool,
    pub providers_manage: bool,
    pub relay_read: bool,
    pub relay_write: bool,
    pub terminal_read: bool,
    pub terminal_operate: bool,
}

impl Permissions {
    fn grant(self, requested: Option<&str>) -> Option<Self> {
        let Some(scope) = requested else {
            return Some(self);
        };
        let mut grant = Self::default();
        let mut read = false;
        for name in scope.split_ascii_whitespace() {
            match name {
                READ => read = true,
                PREVIEW if self.preview => grant.preview = true,
                MAINTAIN if self.maintain => grant.maintain = true,
                DIAGNOSTICS if self.diagnostics => grant.diagnostics = true,
                READ_ACCESS if self.access_read => grant.access_read = true,
                WRITE_ACCESS if self.access_write => grant.access_write = true,
                SETTINGS_WRITE if self.settings_write => grant.settings_write = true,
                OPERATE if self.editable => grant.editable = true,
                FILE_WRITE if self.file_write => grant.file_write = true,
                FILE_READ if self.file_read => grant.file_read = true,
                PROVIDERS_MANAGE if self.providers_manage => grant.providers_manage = true,
                GIT_WRITE if self.git_write => grant.git_write = true,
                RELAY_READ if self.relay_read => grant.relay_read = true,
                RELAY_WRITE if self.relay_write => grant.relay_write = true,
                TERMINAL_READ if self.terminal_read => grant.terminal_read = true,
                TERMINAL_OPERATE if self.terminal_operate => grant.terminal_operate = true,
                _ => return None,
            }
        }
        read.then_some(grant)
    }

    pub(crate) fn scopes(self) -> Vec<&'static str> {
        let mut names = vec![READ];
        if self.settings_write {
            names.push(SETTINGS_WRITE);
        }
        if self.editable {
            names.push(OPERATE);
        }
        if self.file_read {
            names.push(FILE_READ);
        }
        if self.file_write {
            names.push(FILE_WRITE);
        }
        if self.git_write {
            names.push(GIT_WRITE);
        }
        if self.providers_manage {
            names.push(PROVIDERS_MANAGE);
        }
        if self.relay_read {
            names.push(RELAY_READ);
        }
        if self.relay_write {
            names.push(RELAY_WRITE);
        }
        if self.terminal_read {
            names.push(TERMINAL_READ);
        }
        if self.terminal_operate {
            names.push(TERMINAL_OPERATE);
        }
        if self.preview {
            names.push(PREVIEW);
        }
        if self.maintain {
            names.push(MAINTAIN);
        }
        if self.diagnostics {
            names.push(DIAGNOSTICS);
        }
        if self.access_read {
            names.push(READ_ACCESS);
        }
        if self.access_write {
            names.push(WRITE_ACCESS);
        }
        names
    }
}

pub async fn local_command(
    State(app): State<App>,
    headers: HeaderMap,
    Json(input): Json<Value>,
) -> Response {
    if headers.contains_key(header::ORIGIN)
        || headers.contains_key("x-forwarded-proto")
        || !bearer(&headers)
            .is_some_and(|token| bool::from(token.as_bytes().ct_eq(app.cli_key.as_bytes())))
    {
        return invalid();
    }
    let session = match input["action"].as_str() {
        Some("doctor") => {
            return Json(json!({"status":"ok","environment":app.environment()})).into_response();
        }
        Some("pair") => false,
        Some("session") => true,
        Some(
            "workflow.list" | "workflow.start" | "workflow.show" | "workflow.resume"
            | "workflow.cancel" | "project.add" | "thread.start" | "thread.send" | "thread.show",
        ) => {
            return match crate::rpc::local::local(&app, &input).await {
                Ok(value) => Json(value).into_response(),
                Err(error) => (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error":error.to_string()})),
                )
                    .into_response(),
            };
        }
        _ => return invalid_scope(),
    };
    let Some(seconds) = input["seconds"]
        .as_i64()
        .filter(|n| (1..=86400).contains(n))
    else {
        return invalid_scope();
    };
    let label = input["label"].as_str().unwrap_or("Cadre CLI");
    if label.trim().is_empty() || label.len() > 256 {
        return invalid_scope();
    }
    let permissions = available(&app);
    let token = random_token();
    {
        let Ok(mut state) = app.auth.state.lock() else {
            return invalid();
        };
        state.purge();
        if state.pairs.len() >= 32 {
            return StatusCode::TOO_MANY_REQUESTS.into_response();
        }
        let pair = access::Pair {
            id: Uuid::new_v4(),
            mcp: None,
            for_peer: false,
            credential: Credential {
                token: token.clone(),
                expires: Utc::now() + TimeDelta::seconds(if session { 10 } else { seconds }),
            },
            permissions,
            label: Some(label.to_owned()),
        };
        let reply = json!({"credential":token,"id":pair.id,"expiresAt":pair.credential.expires,"label":label});
        state.emit("pairingLinkUpserted", pair.describe());
        state.pairs.push(pair);
        if !session {
            return Json(reply).into_response();
        }
    }
    match app.auth.issue(
        &token,
        permissions,
        None,
        Some(json!({"deviceType":"unknown","name":label})),
        None,
        &headers,
    ) {
        Some(result) => Json(result).into_response(),
        None => invalid(),
    }
}

pub(crate) fn scope_required(scope: &str) -> Response {
    (StatusCode::FORBIDDEN,Json(json!({"_tag":"EnvironmentScopeRequiredError","code":"insufficient_scope","requiredScope":scope,"traceId":Uuid::new_v4()}))).into_response()
}

pub fn invalid() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({
            "_tag": "EnvironmentAuthInvalidError", "code": "auth_invalid",
            "reason": "invalid_credential", "traceId": Uuid::new_v4().to_string()
        })),
    )
        .into_response()
}

#[derive(Deserialize)]
pub struct Exchange {
    grant_type: String,
    subject_token: String,
    subject_token_type: String,
    requested_token_type: String,
    scope: Option<String>,
    client_label: Option<String>,
    client_device_type: Option<String>,
    client_os: Option<String>,
}

impl Exchange {
    fn client(&self) -> Option<Value> {
        let device = self.client_device_type.as_deref().unwrap_or("unknown");
        if !matches!(device, "desktop" | "mobile" | "tablet" | "bot" | "unknown") {
            return None;
        }
        let mut value = json!({"deviceType":device});
        for (key, input) in [("label", &self.client_label), ("os", &self.client_os)] {
            if let Some(text) = input {
                let text = text.trim();
                if text.is_empty() || text.len() > 512 || text.chars().any(char::is_control) {
                    return None;
                }
                value[key] = json!(text);
            }
        }
        Some(value)
    }
}

pub async fn exchange(
    State(app): State<App>,
    headers: HeaderMap,
    Form(input): Form<Exchange>,
) -> Response {
    if input.grant_type != GRANT || input.requested_token_type != TOKEN {
        return invalid();
    }
    let proof = match dpop::exchange(&app, &headers) {
        Ok(p) => p,
        Err(e) => return dpop::reject(e),
    };
    if input.subject_token_type == TOKEN {
        let Some(p) = proof else {
            return dpop::reject("invalid_proof");
        };
        if input.scope.is_some() {
            return invalid_scope();
        }
        return match dpop::renew(&app, &input.subject_token, p) {
            Ok(reply) => Json(reply).into_response(),
            Err(reason) => dpop::reject(reason),
        };
    }
    if input.subject_token_type != BOOTSTRAP {
        return invalid();
    }
    let Some(client) = input.client() else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if let Some(reply) = connect::pending(&app, &input.subject_token, proof.as_ref(), &client) {
        return reply;
    }
    let available = available(&app);
    // Desktop and browser onboarding send the complete T3 client scope set.
    // Return only the subset actually offered by this process.
    let requested = input
        .scope
        .as_deref()
        .filter(|scope| !standard_client(scope));
    let Some(permissions) = available.grant(requested) else {
        return invalid_scope();
    };
    let Some(mut reply) = app.auth.issue(
        &input.subject_token,
        permissions,
        requested,
        Some(client),
        proof,
        &headers,
    ) else {
        return invalid();
    };
    reply.as_object_mut().unwrap().remove("expiresAt");
    Json(reply).into_response()
}

fn invalid_scope() -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({
            "_tag": "EnvironmentRequestInvalidError", "code": "invalid_request",
            "reason": "invalid_scope", "traceId": Uuid::new_v4().to_string()
        })),
    )
        .into_response()
}

fn standard_client(scope: &str) -> bool {
    use std::collections::BTreeSet;
    let standard = BTreeSet::from([
        READ,
        OPERATE,
        SETTINGS_WRITE,
        PROVIDERS_MANAGE,
        "environment:maintain",
        "preview:operate",
        "diagnostics:read",
        TERMINAL_READ,
        TERMINAL_OPERATE,
        GIT_WRITE,
        FILE_READ,
        FILE_WRITE,
        RELAY_READ,
        "access:read",
        "access:write",
        RELAY_WRITE,
    ]);
    scope.split_ascii_whitespace().collect::<BTreeSet<_>>() == standard
}

pub(crate) fn available(app: &App) -> Permissions {
    Permissions {
        editable: app.store.can_edit(),
        settings_write: app.store.can_edit(),
        preview: app.store.can_edit(),
        maintain: app.store.can_edit(),
        diagnostics: app.store.can_edit(),
        access_read: app.store.can_edit(),
        access_write: app.store.can_edit(),
        relay_read: app.relay.is_some(),
        relay_write: app.relay.is_some(),
        terminal_read: app.terminals.is_some(),
        terminal_operate: app.terminals.is_some(),
        file_read: app.files || app.git.is_some(),
        file_write: app.file_write,
        providers_manage: app.providers.managed
            || app.providers.iter().any(|agent| agent.auth_enabled),
        git_write: app.git.as_ref().is_some_and(|git| git.write),
    }
}

#[derive(Deserialize)]
pub struct BrowserInput {
    credential: String,
}

pub async fn browser_session(
    State(app): State<App>,
    headers: HeaderMap,
    Json(input): Json<BrowserInput>,
) -> Response {
    let permissions = available(&app);
    let Some(reply) = app
        .auth
        .issue(&input.credential, permissions, None, None, None, &headers)
    else {
        return invalid();
    };
    let granted: Vec<_> = reply["scope"]
        .as_str()
        .unwrap()
        .split_ascii_whitespace()
        .collect();
    let remote = app.auth.proxied || headers.contains_key("x-forwarded-proto");
    let secure = if headers
        .get("x-forwarded-proto")
        .is_some_and(|v| v == "https")
    {
        "; Secure"
    } else {
        ""
    };
    let mut permissions = granted.clone();
    if !remote
        && app.cloud.is_some()
        && reply["localOwner"] == true
        && granted.contains(&RELAY_WRITE)
    {
        permissions.push("relay:configure");
    }
    let cookie = format!(
        "{}={}; Path=/; HttpOnly; SameSite=Lax; Max-Age={SESSION_SECONDS}{secure}",
        app.auth.cookie,
        reply["access_token"].as_str().unwrap()
    );
    ([(header::SET_COOKIE,cookie)],Json(json!({"authenticated":true,"scopes":granted,
        "permissions":permissions,"sessionMethod":"browser-session-cookie","expiresAt":reply["expiresAt"]}))).into_response()
}

pub async fn session(State(app): State<App>, headers: HeaderMap) -> Json<Value> {
    let mut descriptor = app.auth.descriptor();
    if headers.contains_key("x-forwarded-proto") {
        descriptor["policy"] = json!("remote-reachable");
        descriptor["bootstrapMethods"] = json!(["one-time-token"]);
    }
    if let Ok(mut state) = app.auth.state.lock()
        && let Some(session) = app.auth.lookup(&mut state, &headers)
    {
        let (id, method, expires, access) = (
            session.id,
            session.method(),
            session.access.expires,
            session.permissions,
        );
        let mut permissions = access.scopes();
        if app.cloud.is_some()
            && !headers.contains_key("x-forwarded-proto")
            && state.owners.contains(&id)
            && access.relay_write
        {
            permissions.push("relay:configure")
        }
        return Json(
            json!({"authenticated":true,"auth":descriptor,"sessionId":id,"sessionMethod":method,"expiresAt":expires,
            "scopes":access.scopes(),"permissions":permissions}),
        );
    }
    Json(json!({"authenticated":false,"auth":descriptor}))
}

pub async fn ticket(State(app): State<App>, headers: HeaderMap) -> Response {
    issue_ticket(&app, &headers, false)
}

pub async fn media_ticket(State(app): State<App>, headers: HeaderMap) -> Response {
    issue_ticket(&app, &headers, true)
}

fn issue_ticket(app: &App, headers: &HeaderMap, media: bool) -> Response {
    let Ok(mut state) = app.auth.state.lock() else {
        return invalid();
    };
    let Some(session) = app.auth.lookup(&mut state, headers) else {
        return invalid();
    };
    let now = Utc::now();
    let tickets = if media {
        &mut session.media_tickets
    } else {
        &mut session.tickets
    };
    tickets.retain(|t| t.expires > now);
    if tickets.len() >= 16 {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    let ticket = Credential {
        token: random_token(),
        expires: (now + TimeDelta::seconds(30)).min(session.access.expires),
    };
    let result = json!({"ticket": ticket.token, "expiresAt": ticket.expires});
    tickets.push(ticket);
    Json(result).into_response()
}

pub(crate) struct MediaLease {
    _slot: OwnedSemaphorePermit,
    expiry: Instant,
    revoked: watch::Receiver<()>,
    enabled: watch::Receiver<bool>,
}
impl MediaLease {
    pub(crate) fn new(
        slot: OwnedSemaphorePermit,
        expires: DateTime<Utc>,
        revoked: watch::Receiver<()>,
        enabled: watch::Receiver<bool>,
    ) -> Self {
        Self {
            _slot: slot,
            expiry: Instant::now() + (expires - Utc::now()).to_std().unwrap_or_default(),
            revoked,
            enabled,
        }
    }
    pub(crate) async fn end(&mut self) {
        tokio::select! {
            _=self.revoked.changed()=>(),
            _=self.enabled.changed()=>(),
            _=tokio::time::sleep_until(self.expiry)=>(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_owner_credentials_stay_on_loopback() {
        let primary = random_token();
        let auth = Auth::new(primary.clone(), None, 4821, false, random_token());
        let remote = HeaderMap::from_iter([(
            header::HeaderName::from_static("x-forwarded-proto"),
            header::HeaderValue::from_static("http"),
        )]);
        let grant = |headers: &HeaderMap| {
            auth.issue(&primary, Permissions::default(), None, None, None, headers)
        };
        assert!(grant(&remote).is_none());
        let session = grant(&HeaderMap::new()).unwrap();
        let mut local = HeaderMap::new();
        local.insert(
            header::COOKIE,
            format!(
                "{}={}",
                auth.cookie,
                session["access_token"].as_str().unwrap()
            )
            .parse()
            .unwrap(),
        );
        assert!(auth.is_authenticated(&local));
        local.extend(remote);
        assert!(!auth.is_authenticated(&local));
    }

    #[test]
    fn enforces_grant_expiry_and_never_falls_back_from_an_invalid_socket_ticket() {
        let basic = Permissions {
            editable: true,
            ..Permissions::default()
        };
        assert!(
            basic
                .grant(Some("orchestration:read terminal:operate"))
                .is_none()
        );
        assert!(
            basic
                .grant(Some("orchestration:read source-control:write"))
                .is_none()
        );
        let full = Permissions {
            terminal_read: true,
            terminal_operate: true,
            providers_manage: true,
            git_write: true,
            file_read: true,
            file_write: true,
            ..basic
        };
        let read = full
            .grant(Some("orchestration:read terminal:read filesystem:read"))
            .unwrap();
        assert!(
            read.terminal_read
                && read.file_read
                && !read.terminal_operate
                && !read.editable
                && !read.providers_manage
                && !read.file_write
                && !read.git_write
        );
        assert_eq!(full.grant(Some(READ)), Some(Permissions::default()));
        assert!(
            basic
                .grant(Some("orchestration:read providers:manage"))
                .is_none()
        );
        assert!(
            full.grant(Some("orchestration:read providers:manage"))
                .unwrap()
                .providers_manage
        );
        assert_eq!(basic.grant(None), Some(basic));
        let now = Utc::now();
        let session = Session {
            client: json!({"deviceType":"unknown"}),
            bound: None,
            issued_at: now,
            mcp: None,
            browser: false,
            alive: watch::channel(()).0,
            connections: 0,
            last_connected: None,
            permissions: Permissions::default(),
            id: Uuid::new_v4(),
            access: Credential {
                token: "bearer".into(),
                expires: now + TimeDelta::minutes(1),
            },
            media_tickets: Vec::new(),
            tickets: vec![
                Credential {
                    token: "expired".into(),
                    expires: now,
                },
                Credential {
                    token: "valid".into(),
                    expires: now + TimeDelta::minutes(1),
                },
            ],
        };
        let headers =
            HeaderMap::from_iter([(header::AUTHORIZATION, "Bearer bearer".parse().unwrap())]);
        let auth = Auth::new(random_token(), None, 0, false, random_token());
        auth.state.lock().unwrap().sessions.push(session);
        assert!(auth.authorize_socket(&headers, None, None).is_some());
        assert!(
            auth.authorize_socket(&headers, Some("wrong"), None)
                .is_none()
        );
        assert!(
            auth.authorize_socket(&HeaderMap::new(), Some("expired"), None)
                .is_none()
        );
        auth.state.lock().unwrap().sessions[0].access.expires = now;
        let expired = auth;
        assert!(!expired.is_authenticated(&headers));
        assert!(
            expired
                .authorize_socket(&HeaderMap::new(), Some("valid"), None)
                .is_none()
        );
    }
}
