//! Cloud dictation belongs to the selected environment. Credentials never travel back to clients.
mod cleanup;
mod synthesis;
pub(crate) use synthesis::worker as run_read_worker;
mod local;
mod login;
mod native;
mod worker;
pub(crate) use native::serve as run_worker;
pub(crate) fn available() -> bool {
    native::library().is_some()
}
mod upload;

use crate::{App, auth, net, settings};
use axum::{
    Json, Router,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, Semaphore};
use uuid::Uuid;

const NAMES: [&str; 4] = ["openai", "xai", "openrouter", "elevenlabs"];
type Reply = Result<Response, Response>;
pub(super) struct Speech {
    local: std::sync::Arc<local::Local>,
    synthesis: synthesis::Service,
    path: PathBuf,
    keys: Mutex<()>,
    logins: Mutex<Vec<login::Flow>>,
    uploads: Semaphore,
    catalog: Mutex<Option<(Instant, Vec<Value>)>>,
    client: reqwest::Client,
}
impl Speech {
    pub(super) fn new(dir: &std::path::Path) -> anyhow::Result<Self> {
        Ok(Self {
            path: dir.join("speech-credentials.json"),
            keys: Mutex::new(()),
            logins: Mutex::new(vec![]),
            uploads: Semaphore::new(2),
            catalog: Mutex::default(),
            local: local::Local::new(dir),
            synthesis: synthesis::Service::new(dir),
            client: net::client()?,
        })
    }
    async fn keys(&self) -> Result<Value, Response> {
        let _lock = self.keys.lock().await;
        settings::read(&self.path, json!({})).map_err(|_| internal())
    }
    async fn save(&self, name: &str, key: Value) -> Result<(), Response> {
        let _lock = self.keys.lock().await;
        let mut keys = settings::read(&self.path, json!({})).map_err(|_| internal())?;
        let values = keys.as_object_mut().ok_or_else(internal)?;
        if key.is_null() {
            values.remove(name);
        } else {
            values.insert(name.into(), key);
        }
        settings::save(&self.path, &keys).map_err(|_| internal())
    }
    async fn models(&self) -> Result<Vec<Value>, Response> {
        let mut cache = self.catalog.lock().await;
        if let Some((at, list)) = &*cache
            && at.elapsed() < Duration::from_secs(300)
        {
            return Ok(list.clone());
        }
        let unavailable = || cloud_error("openrouter", "unavailable");
        let response = net::json(
            self.client.get(
                "https://openrouter.ai/api/v1/models?output_modalities=transcription&zdr=true",
            ),
            4 * 1024 * 1024,
        )
        .await
        .map_err(|_| unavailable())?;
        let items = response["data"].as_array().ok_or_else(unavailable)?;
        let models: Vec<_> = items
            .iter()
            .filter_map(|entry| {
                let id = entry["id"].as_str().filter(|s| upload::valid_model(s))?;
                Some(json!({"id":id,"name":entry["name"].as_str().unwrap_or(id)}))
            })
            .collect();
        *cache = Some((Instant::now(), models.clone()));
        Ok(models)
    }
}

pub(super) fn routes() -> Router<App> {
    Router::new()
        .merge(local::routes())
        .merge(synthesis::routes())
        .route(
            "/api/voice/post-process",
            post(cleanup::process).layer(axum::extract::DefaultBodyLimit::max(2 * 1024 * 1024)),
        )
        .route("/api/voice/cloud/keys", get(keys))
        .route("/api/voice/cloud/{provider}/key", post(set_key))
        .route("/api/voice/cloud/{provider}/transcribe", post(transcribe))
        .route("/api/voice/cloud/openrouter/models", get(models))
        .route("/api/voice/cloud/openrouter/sign-in", post(login::start))
        .route(
            "/api/voice/cloud/openrouter/sign-in/code",
            post(login::finish),
        )
        .route(
            "/api/voice/cloud/openrouter/sign-in/status",
            post(login::status),
        )
        .route("/api/voice/cloud/openrouter/callback", get(login::callback))
}
fn internal() -> Response {
    (StatusCode::INTERNAL_SERVER_ERROR,Json(json!({"_tag":"EnvironmentInternalError","code":"internal_error","reason":"internal_error","traceId":Uuid::new_v4()}))).into_response()
}
fn invalid(reason: &str) -> Response {
    (StatusCode::BAD_REQUEST,Json(json!({"_tag":"EnvironmentRequestInvalidError","code":"invalid_request","reason":reason,"traceId":Uuid::new_v4()}))).into_response()
}
fn cloud_error(name: &str, reason: &str) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({"_tag":"CloudSpeechError","provider":name,"reason":reason})),
    )
        .into_response()
}
fn access(app: &App, headers: &HeaderMap, write: bool) -> Result<auth::Permissions, Response> {
    let (p, _, _) = app.auth.media(headers, None).ok_or_else(auth::invalid)?;
    if write && !p.settings_write {
        return Err(auth::scope_required(auth::SETTINGS_WRITE));
    }
    if !write && !p.editable {
        return Err(auth::scope_required("orchestration:operate"));
    }
    Ok(p)
}
fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 4096
        && !key.contains("://")
        && key.bytes().all(|c| c.is_ascii_graphic())
}
async fn keys(State(app): State<App>, headers: HeaderMap) -> Reply {
    access(&app, &headers, false)?;
    let keys = app.speech.keys().await?;
    let mut status = json!({});
    for provider in NAMES {
        status[provider] = json!(!keys[provider].is_null())
    }
    Ok(Json(status).into_response())
}
async fn set_key(
    State(app): State<App>,
    headers: HeaderMap,
    Path(provider): Path<String>,
    Json(data): Json<Value>,
) -> Reply {
    let permissions = access(&app, &headers, true)?;
    if !NAMES.contains(&provider.as_str()) {
        return Err(invalid("invalid_command"));
    }
    let value = match data.get("key") {
        Some(Value::Null) => Value::Null,
        Some(Value::String(v)) if valid_key(v.trim()) => json!(v.trim()),
        Some(v @ Value::Object(_)) => {
            if !permissions.providers_manage {
                return Err(auth::scope_required(auth::PROVIDERS_MANAGE));
            }
            settings::generators::reference(v).map_err(|_| invalid("invalid_command"))?;
            v.clone()
        }
        _ => return Err(invalid("invalid_command")),
    };
    app.speech.save(&provider, value).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}
async fn models(State(app): State<App>, headers: HeaderMap) -> Reply {
    access(&app, &headers, false)?;
    Ok(Json(json!({"models":app.speech.models().await?})).into_response())
}
#[derive(serde::Deserialize)]
struct Model {
    model: Option<String>,
}
async fn transcribe(
    State(app): State<App>,
    Path(provider): Path<String>,
    Query(q): Query<Model>,
    headers: HeaderMap,
    body: Body,
) -> Reply {
    let (permissions, expires, mut ended) =
        app.auth.media(&headers, None).ok_or_else(auth::invalid)?;
    if !permissions.editable {
        return Err(auth::scope_required("orchestration:operate"));
    }
    if !NAMES.contains(&provider.as_str()) {
        return Err(invalid("invalid_command"));
    }
    let speech = &app.speech;
    let failure = |reason| cloud_error(&provider, reason);
    let _slot = speech
        .uploads
        .try_acquire()
        .map_err(|_| failure("rate-limit"))?;
    let run = async {
        let source = speech.keys().await?[&provider].take();
        let bytes = axum::body::to_bytes(body, 64 * 1024 * 1024)
            .await
            .map_err(|_| invalid("invalid_audio"))?;
        let audio = upload::Recording::decode(bytes).ok_or_else(|| invalid("invalid_audio"))?;
        if source.is_null() {
            return Err(failure("missing-key"));
        }
        let model = q.model.as_deref().unwrap_or_default();
        if provider == "openrouter"
            && (!upload::valid_model(model)
                || !speech.models().await?.iter().any(|m| m["id"] == model))
        {
            return Err(failure("model-unavailable"));
        }
        let key = settings::generators::resolve(&app, &source)
            .await
            .map_err(|_| failure("unreadable-key"))?;
        if !valid_key(&key) {
            return Err(failure("unreadable-key"));
        }
        let (request, options) = audio.request(&speech.client, &provider, model, &key);
        if speech.keys().await?[&provider] != source {
            return Err(failure("key-changed"));
        }
        let response = request.send().await.map_err(|_| failure("unavailable"))?;
        match response.status().as_u16() {
            401..=403 => return Err(failure("rejected-key")),
            404 if provider == "openrouter" => return Err(failure("model-unavailable")),
            429 => return Err(failure("rate-limit")),
            _ => {}
        }
        let result = net::read(response, 4 * 1024 * 1024)
            .await
            .map_err(|_| failure("unavailable"))?;
        let transcript = result["text"]
            .as_str()
            .ok_or_else(|| failure("unavailable"))?;
        Ok(Json(json!({"text":options.clean(transcript)})).into_response())
    };
    tokio::select! {biased;
        _=ended.changed()=>Err(auth::invalid()),
        _=tokio::time::sleep((expires-chrono::Utc::now()).to_std().unwrap_or_default())=>Err(auth::invalid()),
        out=tokio::time::timeout(Duration::from_secs(120),run)=>out.unwrap_or_else(|_|Err(failure("unavailable"))),
    }
}
