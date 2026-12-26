use super::*;
use axum::extract::Path;

fn check_headers(app: &App, headers: &HeaderMap) -> Result<(), Response> {
    if !app.auth.is_authenticated(headers) {
        return Err(auth::invalid());
    }
    if headers
        .get("x-t3-orchestration-protocol")
        .and_then(|v| v.to_str().ok())
        != Some(PROTOCOL.to_string().as_str())
    {
        return Err(StatusCode::UPGRADE_REQUIRED.into_response());
    }
    Ok(())
}

pub async fn thread(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, Response> {
    check_headers(&app, &headers)?;
    serve_projection(&app, Read::Detail(detail::Request::full(id), true)).await
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageQuery {
    compact_item_bodies: Option<String>,
    compact_turn_items: Option<String>,
    compact_ids: Option<String>,
}

impl PageQuery {
    fn options(self) -> detail::wire::Options {
        detail::wire::Options {
            bodies: self.compact_item_bodies.as_deref() == Some("1"),
            visible: self.compact_turn_items.as_deref() == Some("1"),
            ids: self.compact_ids.as_deref() == Some("1"),
        }
    }
}
pub async fn bounded(
    Query(page): Query<PageQuery>,
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, Response> {
    check_headers(&app, &headers)?;
    serve_projection(&app, Read::Page(id, None, page.options())).await
}
#[derive(Deserialize)]
pub struct Cursor {
    cursor: String,
}
pub async fn history(
    Query(page): Query<PageQuery>,
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(params): Query<Cursor>,
) -> Result<Json<Value>, Response> {
    check_headers(&app, &headers)?;
    serve_projection(&app, Read::Page(id, Some(params.cursor), page.options())).await
}
async fn serve_projection(app: &App, read: Read) -> Result<Json<Value>, Response> {
    match read_data(app,read).await {
        Ok(value)=>Ok(Json(value)),
        Err(ReadFailure::Missing)=>Err((StatusCode::NOT_FOUND,Json(json!({
            "_tag":"EnvironmentResourceNotFoundError","code":"not_found","reason":"thread_not_found",
            "traceId":uuid::Uuid::new_v4().to_string()
        }))).into_response()),
        Err(_)=>Err((StatusCode::INTERNAL_SERVER_ERROR,Json(json!({
            "_tag":"EnvironmentInternalError","code":"internal_error","reason":"orchestration_thread_snapshot_failed",
            "traceId":uuid::Uuid::new_v4().to_string(),"detail":"Could not read this thread snapshot"
        }))).into_response()),
    }
}
pub async fn transcript(
    app: State<App>,
    headers: HeaderMap,
    path: Path<String>,
) -> Result<Json<Value>, Response> {
    let Json(mut snapshot) = thread(app, headers, path).await?;
    let p = &mut snapshot["projection"];
    Ok(Json(
        json!({"threadId":p["thread"]["id"],"title":p["thread"]["title"],
        "updatedAt":p["updatedAt"],"items":p["visibleTurnItems"].take()}),
    ))
}
pub async fn shell(State(app): State<App>, headers: HeaderMap) -> Response {
    if let Err(e) = check_headers(&app, &headers) {
        return e;
    }
    match read_data(&app, Read::Shell(false)).await {
        Ok(value) => Json(value).into_response(),
        Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({
            "_tag":"EnvironmentInternalError", "code":"internal_error",
            "reason":"orchestration_snapshot_failed", "traceId":uuid::Uuid::new_v4().to_string().to_string(),
            "detail":"This preview cannot represent the requested shell snapshot."
        }))).into_response(),
    }
}

pub(super) async fn write_project(
    app: &App,
    input: Value,
    access: auth::Permissions,
) -> Result<Value, ()> {
    if !access.git_write && input["autoPull"] == true {
        return Err(());
    }
    if !access.terminal_operate
        && input.get("scripts").is_some()
        && !(input["type"] == "project.create"
            && input["scripts"].as_array().is_some_and(Vec::is_empty))
    {
        return Err(());
    }
    let owner = app.clone();
    let permit = app.readers.clone().try_acquire_owned().map_err(|_| ())?;
    let mut row = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        if input["type"] != "project.delete" {
            let project = owner.store.mutate_checked(&input, access.file_write, |_| {
                anyhow::bail!("Unexpected removal")
            })?;
            owner.settings.sync_project(&input, &project)?;
            return Ok(project);
        }
        let mut removed = Vec::new();
        let project = if let Some(manager) = &owner.terminals {
            manager.delete_project(&owner.store, &input, &mut removed)?
        } else {
            owner.store.mutate_checked(&input, false, |id| {
                removed.push(id.to_owned());
                Ok(())
            })?
        };
        for thread in removed {
            crate::provider::forget_thread(&owner, &thread);
        }
        owner.settings.sync_project(&input, &project)?;
        Ok::<_, anyhow::Error>(project)
    })
    .await
    .map_err(|_| ())?
    .map_err(|_| ())?;
    crate::git::identity::project(app, &mut row).await;
    Ok(row)
}

fn project_error(reason: &str) -> Response {
    (StatusCode::INTERNAL_SERVER_ERROR,Json(json!({
        "_tag":"EnvironmentInternalError","code":"internal_error","reason":reason,
        "traceId":uuid::Uuid::new_v4().to_string(),"detail":"Project operation failed in the preview workspace"
    }))).into_response()
}

pub async fn projects(State(app): State<App>, headers: HeaderMap) -> Response {
    if !app.auth.is_authenticated(&headers) {
        return auth::invalid();
    }
    match read_data(&app, Read::Projects).await {
        Ok(data) => Json(data).into_response(),
        Err(_) => project_error("project_snapshot_failed"),
    }
}

pub async fn mutate_project(
    State(app): State<App>,
    headers: HeaderMap,
    Json(input): Json<Value>,
) -> Response {
    let Some((access, _, _)) = app.auth.media(&headers, None) else {
        return auth::invalid();
    };
    if !access.editable {
        return (
            StatusCode::FORBIDDEN,
            Json(
                json!({"_tag":"EnvironmentScopeRequiredError","code":"insufficient_scope",
            "requiredScope":"orchestration:operate","traceId":uuid::Uuid::new_v4().to_string()}),
            ),
        )
            .into_response();
    }
    match write_project(&app, input, access).await {
        Ok(project) => Json(project).into_response(),
        Err(()) => project_error("project_mutation_failed"),
    }
}
