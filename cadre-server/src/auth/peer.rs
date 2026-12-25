//! MCP OAuth grants are a distinct audience. They never mint WebSocket tickets.
use super::*;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};

pub(crate) const REDIRECT: &str = "http://127.0.0.1/t3code-peer-link";

pub(super) struct Grant {
    pub(super) code: Credential,
    pub(super) challenge: String,
    pub(super) client: oauth::Client,
    pub(super) redirect: String,
    pub(super) permissions: Permissions,
}

pub(crate) fn level(access: &str) -> Option<&'static str> {
    Some(match access {
        "read-only" => "READ",
        "approval-required" => "SUPERVISED",
        "auto-accept-edits" => "EDITS",
        "auto" => "AUTO",
        "full-access" => "FULL",
        _ => return None,
    })
}

pub(crate) fn scopes(p: Permissions, access: &str) -> Option<Permissions> {
    level(access)?;
    let full = access == "full-access";
    let editable = access != "read-only";
    if (editable && !p.editable) || (full && (!p.settings_write || !p.git_write)) {
        return None;
    }
    Some(Permissions {
        editable,
        settings_write: full,
        git_write: full,
        ..Permissions::default()
    })
}

pub(super) fn pairing_code(prefix: &str) -> String {
    let bytes = Uuid::new_v4();
    let tail: String = bytes
        .as_bytes()
        .iter()
        .enumerate()
        .filter(|(i, _)| !matches!(i, 6 | 8))
        .take(12)
        .map(|(_, b)| b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ"[(b & 31) as usize] as char)
        .collect();
    format!("{prefix}-{tail}")
}

fn denied() -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"error":"invalid_grant","error_description":"Invalid or expired authorization grant."})),
    )
        .into_response()
}

pub async fn token(
    State(app): State<App>,
    Form(v): Form<std::collections::HashMap<String, String>>,
) -> Response {
    let param = |k: &str| v.get(k).map(String::as_str).unwrap_or_default();
    let verifier = param("code_verifier");
    if param("grant_type") != "authorization_code"
        || !verifier
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~'))
        || !(43..=128).contains(&verifier.len())
    {
        return denied();
    }
    let Ok(mut s) = app.auth.state.lock() else {
        return denied();
    };
    s.purge();
    if s.sessions.len() >= 128 {
        return denied();
    }
    let Some(i) = s.grants.iter().position(|g| g.code.matches(param("code"))) else {
        return denied();
    };
    let grant = s.grants.swap_remove(i);
    if grant.client.id != param("client_id")
        || grant.redirect != param("redirect_uri")
        || !oauth::resource_matches(&app, v.get("resource").map(String::as_str))
        || !bool::from(
            grant.challenge.as_bytes().ct_eq(
                URL_SAFE_NO_PAD
                    .encode(Sha256::digest(verifier.as_bytes()))
                    .as_bytes(),
            ),
        )
    {
        return denied();
    }
    let token = random_token();
    let reply = json!({"access_token":token,"token_type":"Bearer","scope":grant.permissions.scopes().join(" "),"expires_in":SESSION_SECONDS});
    let session = Session {
        issued_at: Utc::now(),
        bound: None,
        client: json!({"deviceType":"bot","label":grant.client.name}),
        mcp: Some(grant.client),
        permissions: grant.permissions,
        id: Uuid::new_v4(),
        access: Credential {
            token,
            expires: Utc::now() + TimeDelta::seconds(SESSION_SECONDS),
        },
        tickets: vec![],
        media_tickets: vec![],
        browser: false,
        alive: watch::channel(()).0,
        last_connected: None,
        connections: 0,
    };
    s.emit("clientUpserted", session.describe(Uuid::nil()));
    s.sessions.push(session);
    ([(header::CACHE_CONTROL, "no-store")], Json(reply)).into_response()
}

pub async fn revoke(
    State(app): State<App>,
    Form(v): Form<std::collections::HashMap<String, String>>,
) -> StatusCode {
    if let Some(token) = v.get("token")
        && let Ok(mut s) = app.auth.state.lock()
        && let Some(i) = s.sessions.iter().position(|u| {
            u.mcp
                .as_ref()
                .is_some_and(|m| v.get("client_id").is_none_or(|id| id == &m.id))
                && u.access.matches(token)
        })
    {
        s.remove_client(i);
    }
    StatusCode::OK
}

pub(crate) fn admit(
    app: &App,
    headers: &HeaderMap,
) -> Option<(String, watch::Receiver<()>, std::time::Duration, Uuid)> {
    let (mode, revoked, ttl, id, peer) = admit_mcp(app, headers)?;
    peer.then_some((mode, revoked, ttl, id))
}

pub(crate) fn admit_mcp(
    app: &App,
    headers: &HeaderMap,
) -> Option<(String, watch::Receiver<()>, std::time::Duration, Uuid, bool)> {
    if headers.contains_key(header::ORIGIN) {
        return None;
    }
    let token = bearer(headers)?;
    let state = app.auth.state.lock().ok()?;
    let s = state
        .sessions
        .iter()
        .find(|u| u.mcp.is_some() && u.access.matches(token))?;
    Some((
        s.mcp.as_ref()?.access.clone(),
        s.alive.subscribe(),
        (s.access.expires - Utc::now()).to_std().ok()?,
        s.id,
        s.mcp.as_ref()?.peer,
    ))
}

pub async fn client_pairing(
    State(app): State<App>,
    headers: HeaderMap,
    Json(input): Json<Value>,
) -> Response {
    let Some((mode, _, _, _)) = admit(&app, &headers) else {
        return invalid();
    };
    if mode != "full-access" {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(mut state) = app.auth.state.lock() else {
        return invalid();
    };
    state.purge();
    let Some(token) = bearer(&headers) else {
        return invalid();
    };
    if !state.sessions.iter().any(|s| {
        s.mcp
            .as_ref()
            .is_some_and(|m| m.peer && m.access == "full-access")
            && s.access.matches(token)
    }) {
        return invalid();
    }
    let available = available(&app);
    let pair = if let Some(link) = input.get("link") {
        json!({"purpose":"peer-link","access":link["access"],"label":"Peer link"})
    } else {
        let allowed = available.scopes();
        let Some(wanted) = input["scopes"].as_array() else {
            return denied();
        };
        let filtered: Vec<_> = allowed
            .into_iter()
            .filter(|v| wanted.iter().any(|w| w == *v))
            .collect();
        json!({"scopes":filtered,"label":"Peer client"})
    };
    access::issue(&mut state, available, pair)
}

pub(super) fn purge(s: &mut StateData) {
    s.grants.retain(|g| g.code.expires > Utc::now());
}
