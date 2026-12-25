//! Streamable HTTP sessions are scoped to the incoming MCP bearer.
use super::*;
use axum::body::{Body, to_bytes};
use reqwest::header::{ACCEPT, CONTENT_TYPE};
const VERSION: &str = "2025-06-18";
#[derive(Debug)]
pub(in crate::peers) struct Refused;
impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Peer refused the request")
    }
}
impl std::error::Error for Refused {}
const SESSION: &str = "mcp-session-id";
const PROTOCOL: &str = "mcp-protocol-version";

fn session_id(id: Uuid) -> String {
    format!("cadre-{id}")
}
pub(crate) fn list(app: &App, args: &Value) -> Result<Value> {
    let data = app.store.projects()?;
    let offset = args["cursor"].as_u64().unwrap_or(0) as usize;
    let limit = args["limit"].as_u64().unwrap_or(100).clamp(1, 100) as usize;
    let mut projects: Vec<_> = data["projects"]
        .as_array()
        .context("No projects")?
        .iter()
        .filter(|p| p["archivedAt"].is_null() && p["deletedAt"].is_null())
        .skip(offset)
        .take(limit + 1)
        .cloned()
        .collect();
    let next = (projects.len() > limit).then_some(offset.saturating_add(limit));
    projects.truncate(limit);
    Ok(json!({"projects":projects,"nextCursor":next}))
}
fn invoke(app: App, headers: HeaderMap, session: Uuid, params: Value) -> Result<Value> {
    let (access, _, _, id, peer) = auth::peer::admit_mcp(&app, &headers).context("Revoked link")?;
    ensure!(session == id, "Session changed");
    let args = &params["arguments"];
    let name = required(&params, "name")?;
    ensure!(
        args.get("environmentId")
            .is_none_or(|env| env == &app.config["environment"]["environmentId"]),
        "Cannot forward"
    );
    if name == "t3_project_read" {
        let id = required(args, "projectId")?;
        return app.store.projects()?["projects"]
            .as_array()
            .and_then(|items| {
                items
                    .iter()
                    .find(|p| p["id"] == id && p["deletedAt"].is_null())
            })
            .cloned()
            .context("Unknown project");
    }
    if name == "t3_thread_list" {
        return tools::list(&app, session, args);
    }
    if name == "t3_thread_read" {
        return tools::read(&app, args);
    }
    if name == "t3_project_list" {
        return list(&app, args);
    }
    let _guard = app.peers.imports.lock().unwrap_or_else(|e| e.into_inner());
    ensure!(app.auth.active(session), "Revoked MCP session");
    match name {
        "t3_attachment_prepare_upload" => {
            ensure!(
                app.auth.peer_git(session) && app.git.as_ref().is_some_and(|g| g.write),
                "Git access required"
            );
            app.assets.peer_upload(session, &args["upload"])
        }
        "t3_attachment_discard" if peer => {
            app.assets
                .discard_peer(&app, session, required(args, "attachmentId")?)?;
            Ok(json!({}))
        }
        "t3_thread_import" if peer => {
            ensure!(access != "read-only", "Read-only link");
            let mut request: Import = serde_json::from_value(args.clone())?;
            let mut ceiling = "approval-required";
            if let Some(limit) = headers.get("t3-mode-limit") {
                let (mode, interaction) =
                    limit.to_str()?.split_once('/').context("Invalid mode")?;
                ensure!(
                    matches!(
                        mode,
                        "approval-required" | "auto-accept-edits" | "auto" | "full-access"
                    ) && matches!(interaction, "default" | "plan"),
                    "Invalid mode"
                );
                ceiling = mode;
                if interaction == "plan" {
                    request.interaction_mode = Some("plan".into());
                }
            }
            let modes = [
                "approval-required",
                "auto-accept-edits",
                "auto",
                "full-access",
            ];
            let requested = request
                .runtime_mode
                .as_deref()
                .unwrap_or("approval-required");
            let rank = |mode: &str| {
                modes
                    .iter()
                    .position(|v| *v == mode)
                    .context("Invalid mode")
            };
            let granted = modes[rank(&access)?.min(rank(ceiling)?).min(rank(requested)?)];
            receive::receive(&app, request, session, granted, "T3 Code", None)
        }
        _ => anyhow::bail!("Unknown tool"),
    }
}
pub async fn handle(State(app): State<App>, headers: HeaderMap, body: Body) -> Response {
    let Some((mode, mut revoked, ttl, session, peer)) = auth::peer::admit_mcp(&app, &headers)
    else {
        let issuer = auth::oauth::issuer(&app);
        return (
            StatusCode::UNAUTHORIZED,
            [(
                axum::http::header::WWW_AUTHENTICATE,
                format!(
                    "Bearer resource_metadata=\"{issuer}/.well-known/oauth-protected-resource/mcp\""
                ),
            )],
        )
            .into_response();
    };
    let Ok(_slot) = app.readers.clone().try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let Ok(bytes) = to_bytes(body, 6 * 1024 * 1024).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let Ok(mut data) = serde_json::from_slice::<Value>(&bytes) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if !data.is_object() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let id = data["id"].take();
    let sid = session_id(session);
    if data["jsonrpc"] != "2.0" {
        return StatusCode::BAD_REQUEST.into_response();
    }
    if data["method"] == "initialize" {
        return ([(SESSION,sid)],Json(json!({"jsonrpc":"2.0","id":id,"result":{"protocolVersion":VERSION,
            "serverInfo":{"name":"cadre","version":env!("CARGO_PKG_VERSION")},"capabilities":{"tools":{}}}}))).into_response();
    }
    if headers.get(SESSION).and_then(|s| s.to_str().ok()) != Some(&sid) {
        return StatusCode::NOT_FOUND.into_response();
    }
    if headers.get(PROTOCOL).is_some_and(|v| v != VERSION) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let result=match data["method"].as_str(){
        Some("notifications/initialized")=>return StatusCode::ACCEPTED.into_response(),
        Some("ping")=>json!({}),
        Some("tools/list")=>{
            let mut tools=vec![json!({"name":"t3_project_list","inputSchema":{"type":"object","properties":{"limit":{"type":"integer"},"cursor":{"type":"integer"}}}})];
            tools::schemas(&mut tools,&mode);
            if peer && mode!="read-only"{tools.push(json!({"name":"t3_thread_import","inputSchema":{"type":"object","required":["source","title","modelSelection","messages"],"oneOf":[{"required":["projectId"]},{"required":["scratch"]}]}}));}
            if app.auth.peer_git(session)&&app.git.as_ref().is_some_and(|g|g.write){
                for (name,key) in [("t3_attachment_prepare_upload","upload"),("t3_attachment_discard","attachmentId")]{
                    tools.push(json!({"name":name,"inputSchema":{"type":"object","required":[key]}}));
                }
            }
            json!({"tools":tools})
        }
        Some("tools/call")=>{
            let params=data["params"].take();
            let invoke=async move {
                let owner=app.clone();
                let name=required(&params,"name")?;
                let single=matches!(name,"t3_project_create"|"t3_project_read");
                let many=name=="t3_project_list";
                let mut result=
                if name=="t3_thread_wait" {
                    tools::wait(&app,&params["arguments"]).await
                }else if matches!(name,"t3_thread_launch"|"t3_thread_send"|"t3_thread_interrupt"|"t3_project_create"){
                    let caller=tools::Caller::new(&headers,session,peer,&mode)?;
                    tools::write(app,caller,name,&params["arguments"]).await
                }else{
                    spawn_blocking(move||invoke(app,headers,session,params)).await?
                }?;
                if single{crate::git::identity::project(&owner,&mut result).await;}
                if many{crate::git::identity::projects(&owner,&mut result).await;}
                Ok::<_,anyhow::Error>(result)
            };
            let value=tokio::select!{
                biased;
                _=revoked.changed()=>return auth::invalid(),
                _=tokio::time::sleep(ttl)=>return auth::invalid(),
                v=invoke=>v,
            };
            match value{
                Ok(value)=>json!({"content":[{"type":"text","text":value.to_string()}]}),
                _=>json!({"isError":true,"content":[{"type":"text","text":"Peer operation unavailable or refused."}]})
            }
        }
        _=>return Json(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Unsupported request"}})).into_response()
    };
    Json(json!({"jsonrpc":"2.0","id":id,"result":result})).into_response()
}

async fn response(mut r: reqwest::Response, id: i64) -> Result<Value> {
    ensure!(r.status().is_success(), "Peer HTTP error");
    let stream = r
        .headers()
        .get(CONTENT_TYPE)
        .is_some_and(|s| s.as_bytes().starts_with(b"text/event-stream"));
    let mut buf = Vec::new();
    let mut received = 0;
    while let Some(chunk) = r.chunk().await? {
        ensure!(
            received + chunk.len() <= 1024 * 1024,
            "Peer reply too large"
        );
        received += chunk.len();
        buf.extend_from_slice(&chunk);
        if stream {
            while let Some(n) = buf.iter().position(|&c| c == b'\n') {
                let line: Vec<_> = buf.drain(..=n).collect();
                if let Some(data) = line.strip_prefix(b"data:")
                    && let Ok(v) = serde_json::from_slice::<Value>(data)
                    && v["id"] == id
                {
                    return Ok(v);
                }
            }
        }
    }
    let v: Value = serde_json::from_slice(&buf)?;
    ensure!(v["id"] == id, "Mismatched peer response");
    Ok(v)
}

pub(super) async fn call(
    peers: &Peers,
    record: &Record,
    base: &str,
    name: &str,
    args: Value,
) -> Result<Value> {
    request(peers, record, base, name, args, "approval-required/default").await
}
pub(in crate::peers) async fn request(
    peers: &Peers,
    record: &Record,
    base: &str,
    name: &str,
    args: Value,
    limit: &str,
) -> Result<Value> {
    let post = || {
        peers
            .http
            .post(format!("{base}/mcp"))
            .bearer_auth(&record.token)
            .header(ACCEPT, "application/json, text/event-stream")
            .header("t3-mode-limit", limit)
            .timeout(Duration::from_secs(if name == "t3_thread_wait" {
                55
            } else {
                25
            }))
    };
    let hello=post().json(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion":VERSION,"capabilities":{},"clientInfo":{"name":"cadre","version":env!("CARGO_PKG_VERSION")}}})).send().await?;
    let session = hello
        .headers()
        .get(SESSION)
        .context("Missing MCP session")?
        .clone();
    ensure!(
        response(hello, 1).await?["result"]["protocolVersion"] == VERSION,
        "Incompatible peer"
    );
    let rpc = || {
        post()
            .header(SESSION, session.clone())
            .header(PROTOCOL, VERSION)
    };
    let result=async{
        rpc().json(&json!({"jsonrpc":"2.0","method":"notifications/initialized"})).send().await?.error_for_status()?;
        let msg=json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":name,"arguments":args}});
        let v=response(rpc().json(&msg).send().await?,2).await?;
        let r=&v["result"];
        if r["isError"]==true{return Err(Refused.into())}
        let mut text=String::new();
        for item in r["content"].as_array().context("Empty tool response")?{
            if let Some(s)=item["text"].as_str(){text.push_str(s)}
        }
        Ok(serde_json::from_str(&text)?)
    }.await;
    let _ = peers
        .http
        .delete(format!("{base}/mcp"))
        .header(SESSION, session)
        .header(PROTOCOL, VERSION)
        .bearer_auth(&record.token)
        .timeout(Duration::from_secs(3))
        .send()
        .await;
    result
}
