//! Paired access tokens expire independently of their revocable session.
mod storage;
use super::*;
use axum::{extract::Request, middleware::Next};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use ring::{hmac, signature};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
pub use storage::restore;

const SKEW: i64 = 300;
const INVALID: &str = "invalid_proof";
const MISMATCH: &str = "key_mismatch";
pub(super) const WINDOW: TimeDelta = TimeDelta::days(30);
type Result<T> = std::result::Result<T, &'static str>;

#[derive(Deserialize)]
struct Header {
    typ: String,
    alg: String,
    jwk: Jwk,
}
#[derive(Deserialize)]
struct Jwk {
    kty: String,
    crv: String,
    x: String,
    y: String,
    d: Option<serde::de::IgnoredAny>,
}
#[derive(Deserialize)]
struct Claims {
    htm: String,
    htu: String,
    jti: String,
    iat: i64,
    ath: Option<String>,
}

pub struct Proof {
    pub(super) thumbprint: String,
    key: [u8; 32],
    replay: [u8; 32],
    until: i64,
}
pub(super) struct Binding {
    key: [u8; 32],
    pub renewable: bool,
    signer: hmac::Key,
}

fn decode(s: &str) -> Result<Vec<u8>> {
    B64.decode(s).map_err(|_| INVALID)
}

fn verify(raw: &str, method: &str, url: &str, token: Option<&str>) -> Result<Proof> {
    if raw.len() > 8192 {
        return Err(INVALID);
    }
    let (signed, signature) = raw.rsplit_once('.').ok_or(INVALID)?;
    let (header, payload) = signed.split_once('.').ok_or(INVALID)?;
    let Header { typ, alg, jwk } = serde_json::from_slice(&decode(header)?).map_err(|_| INVALID)?;
    if typ != "dpop+jwt"
        || alg != "ES256"
        || jwk.kty != "EC"
        || jwk.crv != "P-256"
        || jwk.d.is_some()
    {
        return Err(INVALID);
    }
    let thumbprint = B64.encode(Sha256::digest(
        json!({"crv":"P-256","kty":"EC","x":jwk.x,"y":jwk.y}).to_string(),
    ));
    let mut point = [4u8; 65];
    for (slot, value) in point[1..].chunks_exact_mut(32).zip([jwk.x, jwk.y]) {
        let bytes: [u8; 32] = decode(&value)?.try_into().map_err(|_| INVALID)?;
        slot.copy_from_slice(&bytes);
    }
    signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, point)
        .verify(signed.as_bytes(), &decode(signature)?)
        .map_err(|_| INVALID)?;
    let claims: Claims = serde_json::from_slice(&decode(payload)?).map_err(|_| INVALID)?;
    if claims.jti.is_empty() {
        return Err(INVALID);
    }
    if !claims.htm.eq_ignore_ascii_case(method) || claims.htu != url {
        return Err("request_mismatch");
    }
    if token.is_some_and(|t| claims.ath != Some(B64.encode(Sha256::digest(t)))) {
        return Err("token_mismatch");
    }
    if Utc::now().timestamp().abs_diff(claims.iat) > SKEW as u64 {
        return Err("time_window");
    }
    let key = Sha256::digest(point).into();
    let replay = Sha256::new()
        .chain_update(key)
        .chain_update(claims.jti)
        .finalize()
        .into();
    Ok(Proof {
        thumbprint,
        key,
        replay,
        until: claims.iat + SKEW,
    })
}

#[derive(Default)]
pub(super) struct Replays {
    seen: HashMap<[u8; 32], i64>,
    pub(super) store: Option<storage::Database>,
}
impl Replays {
    pub fn expire(&mut self) {
        let now = Utc::now().timestamp();
        if let Some(store) = &self.store {
            let _ = store.expire();
        }
        self.seen.retain(|_, until| *until >= now);
    }
    fn consume(&mut self, p: Proof) -> Result<()> {
        if self.seen.len() >= 65536 {
            self.expire();
        }
        if self.seen.contains_key(&p.replay) {
            return Err("replay");
        }
        if self.seen.len() >= 65536 {
            return Err(INVALID);
        }
        if let Some(store) = &self.store {
            store.record(&p).map_err(|_| INVALID)?;
        }
        self.seen.insert(p.replay, p.until);
        Ok(())
    }
}

impl Proof {
    pub(super) fn bind(
        self,
        auth: &Auth,
        id: Uuid,
        seen: &mut Replays,
        renewable: bool,
    ) -> Result<Binding> {
        let key = self.key;
        seen.consume(self)?;
        Ok(Binding::new(auth, id, key, renewable))
    }
}

impl Binding {
    fn new(auth: &Auth, id: Uuid, key: [u8; 32], renewable: bool) -> Self {
        let master = hmac::Key::new(hmac::HMAC_SHA256, auth.mcp_key.as_bytes());
        let derived = hmac::sign(
            &master,
            format!("dpop-session:{id}:{}", B64.encode(key)).as_bytes(),
        );
        Self {
            key,
            renewable,
            signer: hmac::Key::new(hmac::HMAC_SHA256, derived.as_ref()),
        }
    }
}
pub(super) fn check_ticket(s: &Session, proof: Option<Proof>, seen: &mut Replays) -> Result<()> {
    match (&s.bound, proof) {
        (None, None) => Ok(()),
        (Some(b), Some(p)) if b.key == p.key => seen.consume(p),
        _ => Err(MISMATCH),
    }
}

pub(super) fn issued(s: &Session, now: DateTime<Utc>) -> Value {
    let body = format!(
        "{}.{}.{}",
        s.id,
        (now + TimeDelta::seconds(SESSION_SECONDS)).timestamp(),
        Uuid::new_v4()
    );
    let tag = hmac::sign(
        &s.bound.as_ref().expect("DPoP session").signer,
        body.as_bytes(),
    );
    json!({"access_token": format!("{body}.{}",B64.encode(tag)), "token_type":"DPoP",
        "issued_token_type":TOKEN,"expires_in":SESSION_SECONDS,"scope":s.permissions.scopes().join(" ")})
}

fn authorize<'a>(
    state: &'a mut StateData,
    token: &str,
    p: Proof,
    renewal: bool,
) -> Result<&'a mut Session> {
    let (body, tag) = token.rsplit_once('.').ok_or(INVALID)?;
    let mut parts = body.split('.');
    let id = parts
        .next()
        .and_then(|v| Uuid::parse_str(v).ok())
        .ok_or(INVALID)?;
    let expiry = parts
        .next()
        .and_then(|v| v.parse::<i64>().ok())
        .ok_or(INVALID)?;
    let now = Utc::now();
    let s = state
        .sessions
        .iter_mut()
        .find(|s| s.id == id && s.access.expires > now)
        .ok_or(INVALID)?;
    let b = s.bound.as_ref().ok_or(INVALID)?;
    hmac::verify(&b.signer, body.as_bytes(), &decode(tag)?).map_err(|_| INVALID)?;
    if b.key != p.key {
        return Err(MISMATCH);
    }
    if (renewal && !b.renewable) || (!renewal && expiry <= now.timestamp()) {
        return Err(INVALID);
    }
    state.replays.consume(p)?;
    if renewal {
        let expires = now + WINDOW;
        if let Some(store) = &state.replays.store {
            store.extend(s.id, expires).map_err(|_| INVALID)?;
        }
        s.access.expires = expires;
    }
    Ok(s)
}

pub(super) fn renew(app: &App, token: &str, p: Proof) -> Result<Value> {
    let mut state = app.auth.state.lock().map_err(|_| INVALID)?;
    let s = authorize(&mut state, token, p, true)?;
    let now = Utc::now();
    let reply = issued(s, now);
    let info = s.describe(Uuid::nil());
    state.emit("clientUpserted", info);
    Ok(reply)
}

fn single(headers: &HeaderMap) -> Result<Option<&str>> {
    let mut values = headers.get_all("dpop").iter();
    let value = values
        .next()
        .map(|v| v.to_str().map_err(|_| INVALID))
        .transpose()?;
    if values.next().is_some() {
        return Err(INVALID);
    }
    Ok(value)
}

fn origin(app: &App, headers: &HeaderMap) -> String {
    // The outer listener validates both the exact Host and the transport scheme.
    if let Some(scheme) = headers
        .get("x-forwarded-proto")
        .and_then(|s| s.to_str().ok())
        && let Some(host) = headers.get(header::HOST).and_then(|s| s.to_str().ok())
    {
        return format!("{scheme}://{host}");
    }
    if let Some(origin) = &app.dev_origin
        && let Some((_, authority)) = origin.split_once("://")
        && headers.get(header::HOST).is_some_and(|v| v == authority)
    {
        return origin.clone();
    }
    oauth::issuer(app).to_string()
}
pub fn socket(
    app: &App,
    headers: &HeaderMap,
    query: Option<&str>,
    ticket: Option<&str>,
) -> Result<Option<Proof>> {
    let header = single(headers)?;
    if header.is_some() && query.is_some() {
        return Err(INVALID);
    }
    let Some(raw) = header.or(query) else {
        return Ok(None);
    };
    let token = ticket.ok_or(INVALID)?;
    verify(
        raw,
        "GET",
        &format!("{}/ws", origin(app, headers)),
        Some(token),
    )
    .map(Some)
}

pub(super) fn exchange(app: &App, headers: &HeaderMap) -> Result<Option<Proof>> {
    single(headers)?
        .map(|raw| {
            verify(
                raw,
                "POST",
                &format!("{}/oauth/token", origin(app, headers)),
                None,
            )
        })
        .transpose()
}

pub fn reject(reason: &'static str) -> Response {
    (StatusCode::UNAUTHORIZED,[(header::WWW_AUTHENTICATE,"DPoP")],Json(json!({
        "_tag":"EnvironmentAuthInvalidError","code":"auth_invalid","reason":"invalid_credential",
        "traceId":Uuid::new_v4().to_string(),"dpopFailureReason":reason
    }))).into_response()
}

// Only this middleware translates a signed access token to the opaque session
// credential. Neither that credential nor a DPoP token can be sent as Bearer.
fn authenticate(app: &App, req: &mut Request) -> Result<()> {
    let headers = req.headers();
    let path = req.uri().path();
    if headers
        .get_all(header::AUTHORIZATION)
        .iter()
        .nth(1)
        .is_some()
    {
        return Err(INVALID);
    }
    let Some(token) = authorization(headers, "DPoP") else {
        if headers.contains_key("dpop")
            && !(path == "/oauth/token"
                || path == "/ws" && !headers.contains_key(header::AUTHORIZATION))
        {
            return Err(INVALID);
        }
        return Ok(());
    };
    if path == "/oauth/token" {
        return Err(INVALID);
    }
    let proof = verify(
        single(headers)?.ok_or(INVALID)?,
        req.method().as_str(),
        &format!("{}{path}", origin(app, headers)),
        Some(token),
    )?;
    let mut state = app.auth.state.lock().map_err(|_| INVALID)?;
    let session = authorize(&mut state, token, proof, false)?;
    let mut internal = header::HeaderValue::from_str(&format!("DPoP {}", session.access.token))
        .map_err(|_| INVALID)?;
    internal.set_sensitive(true);
    req.headers_mut().remove("dpop");
    req.headers_mut().insert(header::AUTHORIZATION, internal);
    Ok(())
}

pub async fn guard(State(app): State<App>, mut req: Request, next: Next) -> Response {
    if let Err(reason) = authenticate(&app, &mut req) {
        return reject(reason);
    }
    next.run(req).await
}
