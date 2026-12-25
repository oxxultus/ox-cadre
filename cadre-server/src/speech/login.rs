use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};

pub(super) struct Flow {
    state: String,
    verifier: Option<String>,
    expires: Instant,
    status: &'static str,
    callback: bool,
    session: tokio::sync::watch::Receiver<()>,
    session_expires: chrono::DateTime<chrono::Utc>,
}
impl Flow {
    fn active(&self) -> bool {
        self.expires > Instant::now()
            && self.session_expires > chrono::Utc::now()
            && !self.session.has_changed().unwrap_or(true)
    }
}
fn error(reason: &str) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({"_tag":"OpenRouterSignInError","reason":reason})),
    )
        .into_response()
}
fn allowed(value: &str) -> bool {
    value.len() <= 2048
        && url::Url::parse(value).is_ok_and(|u| {
            u.path() == "/api/voice/cloud/openrouter/callback"
                && u.username().is_empty()
                && u.password().is_none()
                && (u.scheme() == "https"
                    || u.scheme() == "http" && u.host_str() == Some("localhost"))
        })
}
pub(super) async fn start(
    State(app): State<App>,
    headers: HeaderMap,
    Json(input): Json<Value>,
) -> Reply {
    let (p, session_expires, session) = app.auth.media(&headers, None).ok_or_else(auth::invalid)?;
    if !p.settings_write {
        return Err(auth::scope_required(auth::SETTINGS_WRITE));
    }
    let mut url = url::Url::parse("https://openrouter.ai/auth").unwrap();
    let callback = match input.get("callbackUrl") {
        Some(Value::Null) => false,
        Some(Value::String(v)) if allowed(v) => {
            url.query_pairs_mut().append_pair("callback_url", v);
            true
        }
        _ => return Err(invalid("invalid_command")),
    };
    let state = auth::random_token();
    let verifier = auth::random_token();
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    url.query_pairs_mut()
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("key_label", "Cadre")
        .append_pair("state", &state);
    let mut entries = app.speech.logins.lock().await;
    entries.retain(Flow::active);
    if entries.len() >= 16 {
        entries.remove(0);
    }
    entries.push(Flow {
        state: state.clone(),
        verifier: Some(verifier),
        session,
        session_expires,
        expires: Instant::now() + Duration::from_secs(600),
        status: "pending",
        callback,
    });
    Ok(Json(json!({"authorizationUrl":url.as_str(),"state":state})).into_response())
}
pub(super) async fn status(
    State(app): State<App>,
    headers: HeaderMap,
    Json(input): Json<Value>,
) -> Reply {
    access(&app, &headers, true)?;
    let entries = app.speech.logins.lock().await;
    let status = entries
        .iter()
        .find(|f| f.active() && input["state"] == f.state)
        .map_or("expired", |f| f.status);
    Ok(Json(json!({"status":status})).into_response())
}
async fn exchange(
    speech: &Speech,
    state: &str,
    code: &str,
    callback: bool,
) -> Result<(), &'static str> {
    if state.is_empty() || state.len() > 128 || code.is_empty() || code.len() > 4096 {
        return Err("expired");
    }
    let verifier = speech
        .logins
        .lock()
        .await
        .iter_mut()
        .find(|f| f.state == state && f.active() && (!callback || f.callback))
        .and_then(|f| f.verifier.take())
        .ok_or("expired")?;
    let request = speech
        .client
        .post("https://openrouter.ai/api/v1/auth/keys")
        .json(&json!({"code":code,"code_verifier":verifier,"code_challenge_method":"S256"}));
    let outcome = async {
        let response = request.send().await.map_err(|_| "unavailable")?;
        if matches!(response.status().as_u16(), 400 | 403) {
            return Err("rejected");
        }
        let key = net::read(response, 16384)
            .await
            .map_err(|_| "unavailable")?["key"]
            .take();
        if !key.as_str().is_some_and(valid_key) {
            return Err("unavailable");
        }
        Ok(key)
    }
    .await;
    let mut entries = speech.logins.lock().await;
    let flow = entries
        .iter_mut()
        .find(|f| f.state == state && f.active())
        .ok_or("expired")?;
    let result = match outcome {
        Ok(key) => speech
            .save("openrouter", key)
            .await
            .map_err(|_| "unavailable"),
        Err(reason) => Err(reason),
    };
    flow.status = result.err().unwrap_or("signed-in");
    result
}
pub(super) async fn finish(
    State(app): State<App>,
    headers: HeaderMap,
    Json(input): Json<Value>,
) -> Reply {
    access(&app, &headers, true)?;
    exchange(
        &app.speech,
        input["state"].as_str().unwrap_or_default(),
        input["code"].as_str().unwrap_or_default().trim(),
        false,
    )
    .await
    .map_err(error)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}
pub(super) async fn callback(
    State(app): State<App>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let success = match (params.get("state"), params.get("code")) {
        (Some(state), Some(code)) => exchange(&app.speech, state, code, true).await.is_ok(),
        _ => false,
    };
    (
        [
            ("cache-control", "no-store"),
            ("referrer-policy", "no-referrer"),
            (
                "content-security-policy",
                "default-src 'none'; frame-ancestors 'none'",
            ),
        ],
        if success {
            "OpenRouter connected. Return to Cadre."
        } else {
            "OpenRouter sign-in failed. Start again in Cadre."
        },
    )
        .into_response()
}
