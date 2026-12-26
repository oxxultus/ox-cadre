mod background;
mod events;
mod http;
pub(crate) mod local;
mod methods;
mod socket;
mod subscription;

pub(crate) use http::{bounded, history, mutate_project, projects, shell, thread, transcript};

use axum::{
    Json,
    extract::{Query, State, WebSocketUpgrade},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};

use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::timeout;

use crate::{App, PROTOCOL, auth, detail};
use std::sync::Arc;

pub(crate) type ServiceReply = (Value, Option<tokio::sync::broadcast::Receiver<Arc<Value>>>);
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Params {
    orchestration_protocol: Option<String>,
    ws_ticket: Option<String>,
    dpop: Option<String>,
}

pub async fn upgrade(
    State(app): State<App>,
    headers: HeaderMap,
    Query(query): Query<Params>,
    upgrade: WebSocketUpgrade,
) -> Response {
    if query.orchestration_protocol.as_deref() != Some(PROTOCOL.to_string().as_str()) {
        return (StatusCode::UPGRADE_REQUIRED, Json(json!({
            "code": "orchestration_protocol_incompatible",
            "message": format!("Update this client to one that supports orchestration protocol {PROTOCOL}."),
            "orchestrationProtocolVersion": PROTOCOL
        }))).into_response();
    }
    let Ok(slot) = app.sockets.clone().try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let proof = match auth::dpop::socket(
        &app,
        &headers,
        query.dpop.as_deref(),
        query.ws_ticket.as_deref(),
    ) {
        Ok(p) => p,
        Err(e) => return auth::dpop::reject(e),
    };
    let Some((expires, access, current)) =
        app.auth
            .authorize_socket(&headers, query.ws_ticket.as_deref(), proof)
    else {
        return auth::invalid();
    };
    // JSON escaping may expand each UTF-8 byte of a 1 MiB text save to six bytes.
    let limit = if access.editable {
        14 * 1024 * 1024
    } else if access.file_write {
        7 * 1024 * 1024
    } else {
        256 * 1024
    };
    let removed = app.direct.removed(&headers);
    upgrade
        .max_frame_size(limit)
        .max_message_size(limit)
        .on_upgrade(move |socket| async move {
            let _slot = slot;
            let Some(mut revoked) = app.auth.connected(current) else {
                return;
            };
            tokio::select! {
                biased;
                _=revoked.changed()=>{},
                _=removed=>{},
                _=app.auth.wait_expired(current,expires)=>{},
                _=socket::serve(socket,app.clone(),access,current)=>{},
            }
            app.auth.disconnected(current);
        })
}

enum Read {
    Projects,
    Shell(bool),
    Detail(detail::Request, bool),
    Page(String, Option<String>, detail::wire::Options),
    Native(String),
    Item(String, String),
    Titles(Vec<String>, bool),
    Worktree(String),
}

enum ReadFailure {
    Missing,
    Unavailable,
}

async fn query(app: &App, read: Read) -> Result<Value, Value> {
    let thread_id = match &read {
        Read::Detail(req, _) => Some(req.thread_id.clone()),
        Read::Page(id, ..) => Some(id.clone()),
        Read::Native(id) => {
            let id = id.clone();
            return read_data(app,read).await.map_err(|_|json!({"_tag":"Fail","error":{"_tag":"OrchestrationV2GetNativeChildWorkError","threadId":id}}));
        }
        Read::Item(id, _) => Some(id.clone()),
        _ => None,
    };
    read_data(app,read).await.map_err(|failure| {
        if let Some(id)=thread_id {
            let message=match failure {
                ReadFailure::Missing=>"Thread not found",
                ReadFailure::Unavailable=>"Thread unavailable or unsupported in this preview",
            };
            json!({"_tag":"Fail","error":{"_tag":"OrchestrationV2GetThreadProjectionError",
                "threadId":id,"message":message}})
        } else {
            json!({"_tag":"Fail","error":{
                "_tag":"OrchestrationV2GetShellSnapshotError","message":"Could not read thread metadata"
            }})
        }
    })
}

async fn read_data(app: &App, read: Read) -> Result<Value, ReadFailure> {
    let snapshot = matches!(
        &read,
        Read::Shell(_) | Read::Detail(_, true) | Read::Page(_, None, _)
    );
    let permit = app
        .readers
        .clone()
        .try_acquire_owned()
        .map_err(|_| ReadFailure::Unavailable)?;
    let worker = app.clone();
    let query = tokio::task::spawn_blocking(move || {
        let app = worker;
        let _permit = permit;
        match read {
            Read::Page(id, cursor, options) => app.store.page(id, cursor.as_deref(), options),
            Read::Detail(request, snapshot) => app.store.projection(&request, snapshot),
            Read::Native(id) => crate::native::read(&app, &id),
            Read::Item(id, item) => app.store.item(&id, &item),
            Read::Titles(ids, include_project) => app.store.thread_info(&ids, include_project),
            Read::Shell(archived) => app.store.snapshot(archived),
            Read::Projects => app.store.projects(),
            Read::Worktree(path) => app.store.worktree_threads(&path),
        }
    });
    match timeout(Duration::from_secs(5), query).await {
        Ok(Ok(Ok(mut result))) => {
            crate::git::identity::projects(app, &mut result).await;
            if snapshot {
                result["eventLogId"] = json!(app.event_log_id);
            }
            Ok(result)
        }
        Ok(Ok(Err(e)))
            if matches!(
                e.downcast_ref::<rusqlite::Error>(),
                Some(rusqlite::Error::QueryReturnedNoRows)
            ) =>
        {
            Err(ReadFailure::Missing)
        }
        _ => Err(ReadFailure::Unavailable),
    }
}

pub(crate) async fn add_workspace(app: &App, path: std::path::PathBuf) -> anyhow::Result<()> {
    let root = path.canonicalize()?;
    anyhow::ensure!(root.is_dir(), "Expected a project directory");
    let title = root.file_name().unwrap_or_default().to_string_lossy();
    let shell = app.store.snapshot(false)?;
    if shell["projects"].as_array().is_some_and(|items| {
        items
            .iter()
            .any(|p| p["workspaceRoot"] == root.to_string_lossy().as_ref())
    }) {
        return Ok(());
    }
    let payload = json!({"type":"project.create","commandId":uuid::Uuid::new_v4().to_string(),
        "projectId":uuid::Uuid::new_v4().to_string(),"workspaceRoot":root,"title":title});
    http::write_project(app, payload, auth::available(app))
        .await
        .map_err(|_| anyhow::anyhow!("Could not register project"))?;
    Ok(())
}

pub(crate) async fn agent_service(
    app: &App,
    access: auth::Permissions,
    session: uuid::Uuid,
    tag: &str,
    payload: Value,
) -> Result<Value, Value> {
    if let Some(service) = background::Service::resolve(tag, &payload) {
        return service
            .run(app.clone(), access, session, tag.to_string(), payload)
            .await
            .1
            .map(|r| r.0);
    }
    if crate::git::handles(tag) {
        return crate::git::call(app, access, tag, payload)
            .await
            .map(|r| r.0);
    }
    methods::call(app, tag, payload, access).await
}
