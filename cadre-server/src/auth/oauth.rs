//! Registration is stateless. Only a user approval allocates a single-use grant.
use super::*;
use axum::extract::{Query, RawQuery};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use url::Url;

pub(super) struct Client {
    pub name: String,
    pub access: String,
    pub peer: bool,
    pub id: String,
}

pub fn key(dir: &std::path::Path, editable: bool) -> anyhow::Result<String> {
    if !editable {
        return Ok(random_token());
    }
    let path = dir.join("mcp-registration-key.json");
    if path.try_exists()? {
        let meta = path.symlink_metadata()?;
        anyhow::ensure!(meta.is_file() && meta.len() <= 128, "Invalid MCP key file");
        let secret: String = serde_json::from_slice(&std::fs::read(path)?)?;
        anyhow::ensure!(secret.len() == 64, "Invalid MCP registration key");
        return Ok(secret);
    }
    let secret = random_token();
    crate::settings::save(&path, &json!(secret))?;
    Ok(secret)
}

fn sign(app: &App, purpose: &str, data: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(app.auth.mcp_key.as_bytes()).expect("HMAC key");
    mac.update(purpose.as_bytes());
    mac.update(data.as_bytes());
    B64.encode(mac.finalize().into_bytes())
}

pub(crate) fn issuer(app: &App) -> &str {
    app.peers
        .resource()
        .strip_suffix("/mcp")
        .expect("MCP resource")
}

pub async fn resource(State(app): State<App>) -> Json<Value> {
    Json(
        json!({"resource":app.peers.resource(),"authorization_servers":[issuer(&app)],"resource_name":"Cadre",
        "scopes_supported":[READ,OPERATE],"bearer_methods_supported":["header"]}),
    )
}

pub async fn metadata(State(app): State<App>) -> Json<Value> {
    let base = issuer(&app);
    Json(
        json!({"issuer":base,"authorization_endpoint":format!("{base}/oauth/mcp/authorize"),
        "registration_endpoint":format!("{base}/oauth/mcp/register"),"token_endpoint":format!("{base}/oauth/mcp/token"),
        "revocation_endpoint":format!("{base}/oauth/mcp/revoke"),"response_types_supported":["code"],
        "grant_types_supported":["authorization_code"],"token_endpoint_auth_methods_supported":["none"],
        "scopes_supported":[READ,OPERATE],"authorization_response_iss_parameter_supported":true,"code_challenge_methods_supported":["S256"]}),
    )
}

fn redirect(s: &str) -> Option<Url> {
    if s.len() > 512 || s.contains('#') {
        return None;
    }
    let url = Url::parse(s).ok()?;
    (url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
        && (url.scheme() == "https"
            || (url.scheme() == "http"
                && matches!(url.host_str()?, "localhost" | "127.0.0.1" | "[::1]"))))
    .then_some(url)
}

fn matches(registered: &str, presented: &Url) -> bool {
    let Some(mut registered) = redirect(registered) else {
        return false;
    };
    if registered.scheme() == "http" {
        let _ = registered.set_port(presented.port());
    }
    registered == *presented
}

pub(super) fn resource_matches(app: &App, input: Option<&str>) -> bool {
    input.is_none_or(|s| {
        Url::parse(s).is_ok_and(|url| {
            url.query().is_none()
                && url.fragment().is_none()
                && url.username().is_empty()
                && url.password().is_none()
                && url.as_str().trim_end_matches('/') == app.peers.resource()
        })
    })
}

pub async fn register(
    State(app): State<App>,
    body: Result<Json<Value>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let error = |code: &str, msg: &str| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":code,"error_description":msg})),
        )
            .into_response()
    };
    let Ok(Json(v)) = body else {
        return error("invalid_client_metadata", "Invalid registration.");
    };
    let Some(uris) = v["redirect_uris"].as_array().filter(|uris| {
        (1..=10).contains(&uris.len())
            && uris.iter().all(|s| s.as_str().and_then(redirect).is_some())
    }) else {
        return error(
            "invalid_redirect_uri",
            "Register 1 to 10 HTTPS or loopback HTTP redirect URIs.",
        );
    };
    if ["client_name", "software_id"]
        .iter()
        .any(|k| v.get(k).is_some_and(|x| !x.is_string()))
    {
        return error("invalid_client_metadata", "Invalid client description.");
    }
    let name: String = v["client_name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("MCP client")
        .chars()
        .take(100)
        .collect();
    let peer = v["software_id"] == "t3code-peer-link";
    if peer && !app.store.can_edit() {
        return error("invalid_client_metadata", "Peer links disabled.");
    }
    let body = B64.encode(json!([name, uris, peer]).to_string());
    let client = format!("{}.{}", body, sign(&app, "client:", &body));
    if client.len() > 10240 {
        return error("invalid_redirect_uri", "Redirect list too large.");
    }
    (StatusCode::CREATED,Json(json!({"client_id":client,"client_name":name,"redirect_uris":uris,
        "grant_types":["authorization_code"],"response_types":["code"],"token_endpoint_auth_method":"none"}))).into_response()
}

struct Request {
    name: String,
    peer: bool,
    target: Url,
    id: String,
    original: String,
    challenge: String,
    state: Option<String>,
}
enum Error {
    Invalid,
    Redirect(String),
}
fn invalid() -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(
            json!({"_tag":"AuthMcpApprovalError","message":"Invalid or expired sign-in request."}),
        ),
    )
        .into_response()
}
impl Error {
    fn response(self) -> Response {
        match self {
            Self::Invalid => invalid(),
            Self::Redirect(url) => Json(json!({"redirectTo":url})).into_response(),
        }
    }
}
impl Request {
    fn parse(app: &App, v: &Value) -> Result<Self, Error> {
        let id = v["client_id"]
            .as_str()
            .filter(|s| s.len() <= 10240)
            .ok_or(Error::Invalid)?;
        let (body, tag) = id.split_once('.').ok_or(Error::Invalid)?;
        if !bool::from(sign(app, "client:", body).as_bytes().ct_eq(tag.as_bytes())) {
            return Err(Error::Invalid);
        }
        let (name, urls, peer): (String, Vec<String>, bool) =
            serde_json::from_slice(&B64.decode(body).map_err(|_| Error::Invalid)?)
                .map_err(|_| Error::Invalid)?;
        let original = v["redirect_uri"].as_str().ok_or(Error::Invalid)?;
        let target = redirect(original).ok_or(Error::Invalid)?;
        if !urls.iter().any(|s| matches(s, &target)) || (peer && !app.store.can_edit()) {
            return Err(Error::Invalid);
        }
        let challenge = v["code_challenge"].as_str().unwrap_or_default();
        let req = Self {
            name,
            peer,
            target,
            id: id.into(),
            original: original.into(),
            challenge: challenge.into(),
            state: v["state"].as_str().map(str::to_owned),
        };
        let error = if v["response_type"] != "code" {
            "unsupported_response_type"
        } else if v["code_challenge_method"] != "S256"
            || challenge.len() != 43
            || !challenge
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            "invalid_request"
        } else if v.get("resource").is_some_and(|r| !r.is_string())
            || !resource_matches(app, v["resource"].as_str())
        {
            "invalid_target"
        } else {
            return Ok(req);
        };
        Err(Error::Redirect(req.reply(app, "error", error)))
    }
    fn reply(&self, app: &App, key: &str, value: &str) -> String {
        let mut url = self.target.clone();
        let query: Vec<_> = url
            .query_pairs()
            .filter(|(k, _)| {
                !matches!(
                    k.as_ref(),
                    "code" | "state" | "iss" | "error" | "error_description"
                )
            })
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        url.query_pairs_mut()
            .clear()
            .extend_pairs(query)
            .append_pair(key, value)
            .append_pair("iss", issuer(app));
        if let Some(state) = &self.state {
            url.query_pairs_mut().append_pair("state", state);
        }
        url.into()
    }
    fn approving(
        &self,
        app: &App,
        s: &mut StateData,
        headers: &HeaderMap,
    ) -> Option<(Permissions, String)> {
        let session = app.auth.lookup(s, headers)?;
        if !session.permissions.access_write {
            return None;
        }
        let data = json!([
            session.id,
            self.id,
            self.original,
            self.state,
            self.challenge,
            issuer(app)
        ])
        .to_string();
        Some((session.permissions, sign(app, "csrf:", &data)))
    }
}

pub async fn authorize(
    State(app): State<App>,
    Query(v): Query<Value>,
    RawQuery(raw): RawQuery,
) -> Response {
    let to = match Request::parse(&app, &v) {
        Ok(_) => format!("/connect-agent?{}", raw.unwrap_or_default()),
        Err(Error::Redirect(to)) => to,
        Err(Error::Invalid) => return invalid(),
    };
    (
        StatusCode::FOUND,
        [
            (header::LOCATION, to),
            (header::REFERRER_POLICY, "no-referrer".into()),
        ],
    )
        .into_response()
}

pub async fn approval(
    State(app): State<App>,
    headers: HeaderMap,
    Json(v): Json<Value>,
) -> Response {
    let req = match Request::parse(&app, &v) {
        Ok(r) => r,
        Err(e) => return e.response(),
    };
    let mut details = json!({"clientName":req.name,"redirectHost":&req.target[url::Position::BeforeHost..url::Position::AfterPort],
        "environmentHost":issuer(&app).split_once("://").unwrap().1});
    if let Ok(mut s) = app.auth.state.lock()
        && let Some((p, csrf)) = req.approving(&app, &mut s, &headers)
    {
        details["csrfToken"] = json!(csrf);
        details["oneClickAccess"] = json!(
            [
                "read-only",
                "approval-required",
                "auto-accept-edits",
                "auto",
                "full-access"
            ]
            .into_iter()
            .filter(|a| peer::scopes(p, a).is_some())
            .collect::<Vec<_>>()
        );
    }
    Json(details).into_response()
}

pub async fn decide(State(app): State<App>, headers: HeaderMap, Json(v): Json<Value>) -> Response {
    let req = match Request::parse(&app, &v["authorization"]) {
        Ok(r) => r,
        Err(e) => return e.response(),
    };
    let action = &v["decision"];
    if action["_tag"] == "deny" {
        return Json(json!({"redirectTo":req.reply(&app,"error","access_denied")})).into_response();
    }
    let Some(access) = action["access"].as_str() else {
        return invalid();
    };
    let Ok(mut s) = app.auth.state.lock() else {
        return invalid();
    };
    s.purge();
    if s.grants.len() >= 32 {
        return invalid();
    }
    let permissions = match action["_tag"].as_str() {
        Some("browser-session") => {
            let Some((p, csrf)) = req.approving(&app, &mut s, &headers) else {
                return invalid();
            };
            if !action["csrfToken"]
                .as_str()
                .is_some_and(|t| bool::from(csrf.as_bytes().ct_eq(t.as_bytes())))
            {
                return invalid();
            }
            peer::scopes(p, access)
        }
        Some("pairing-code") => {
            let Some(code) = action["code"].as_str().map(str::trim) else {
                return invalid();
            };
            let Some(i) = s.pairs.iter().position(|p| {
                p.for_peer == req.peer
                    && p.mcp.as_deref() == Some(access)
                    && p.credential.matches(code)
            }) else {
                return invalid();
            };
            let p = s.pairs[i].permissions;
            s.remove_pair(i);
            Some(p)
        }
        _ => None,
    };
    let Some(permissions) = permissions else {
        return invalid();
    };
    let token = random_token();
    let redirect = req.reply(&app, "code", &token);
    s.grants.push(peer::Grant {
        code: Credential {
            token,
            expires: Utc::now() + TimeDelta::minutes(1),
        },
        client: Client {
            name: req.name,
            id: req.id,
            access: access.into(),
            peer: req.peer,
        },
        redirect: req.original,
        challenge: req.challenge,
        permissions,
    });
    Json(json!({"redirectTo":redirect})).into_response()
}
