use super::*;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use std::sync::Weak;
use subtle::ConstantTimeEq;
use tokio::sync::watch;

pub(crate) struct Session(watch::Sender<Option<Arc<Run>>>);
struct Route {
    server: Weak<crate::Server>,
    host: String,
    key: String,
    active: watch::Receiver<Option<Arc<Run>>>,
}
impl Session {
    pub async fn listen(
        app: &App,
        servers: &mut Vec<Value>,
        structured: bool,
    ) -> Result<Option<Self>> {
        if app.requests.is_none() && !structured {
            return Ok(None);
        }
        ensure!(
            servers.iter().all(|v| v["name"] != "cadre"),
            "Reserved MCP server name"
        );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let host = listener.local_addr()?.to_string();
        let key = format!("Bearer {}", auth::random_token());
        let (tx, mut done) = watch::channel(None);
        servers.push(json!({"type":"http","name":"cadre","url":format!("http://{host}/mcp"),"headers":[{"name":"Authorization","value":key}]}));
        let route = Arc::new(Route {
            server: Arc::downgrade(app),
            host,
            key,
            active: tx.subscribe(),
        });
        let router = Router::new()
            .route("/mcp", post(handle))
            .layer(DefaultBodyLimit::max(8 * 1024 * 1024))
            .with_state(route);
        tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async move { while done.changed().await.is_ok() {} })
                .await;
        });
        Ok(Some(Self(tx)))
    }
    pub fn begin(&self, job: &turn::Job) {
        self.0.send_replace(Some(Arc::new(Run {
            session: uuid::Uuid::new_v4(),
            lease: Arc::new(()),
            thread: job.thread.clone(),
            id: job.run.clone(),
            files: Default::default(),
            secret_refs: Default::default(),
        })));
    }
    pub fn end(&self) {
        self.0.send_replace(None);
    }
}
pub(super) fn tools(app: &App) -> Value {
    catalog(
        app.requests.is_some(),
        app.settings.feedback_enabled(),
        app.preview.available(),
    )
}
pub(crate) fn catalog(enabled: bool, feedback: bool, preview: bool) -> Value {
    let text = json!({"type":"string"});
    let mut items = vec![
        json!({"name":"request_secret","description":"Ask for a private value in a card. Omit delivery for a one-use secretRef for a project MCP setting in this turn. Use delivery file for a private temporary file. Never print secrets.",
            "inputSchema":{"type":"object","properties":{"label":text,"reason":text,"delivery":{"type":"string","enum":["file"]},"fields":{"type":"array","items":{"type":"object","properties":{"name":text,"label":text,"secret":{"type":"boolean"},"optional":{"type":"boolean"}},"required":["name","label"]}}},"required":["label","reason"]}}),
        json!({"name":"t3_environment_link","description":"Ask the user to link another environment in a card. Never ask for a code in chat.",
            "inputSchema":{"type":"object","properties":{"hint":text,"reason":text},"required":["reason"]}}),
    ];
    if feedback {
        items.push(json!({"name":"t3_feedback","description":"Request approval to save a local Cadre feedback report without conversation text. Omit private data.",
            "inputSchema":{"type":"object","properties":{"kind":{"type":"string","enum":["bug","confusing","missing_capability","wrong_docs","other"]},"subject":text,"expected":text,"actual":text,"workaround":text},"required":["kind","subject","expected","actual"]}}))
    }
    if enabled {
        tasks::schemas(&mut items);
        bridge::schemas(&mut items);
        #[cfg(any(unix, windows))]
        crate::preview::automation::schemas(preview, &mut items);
    }
    if !enabled {
        items.clear()
    }
    items.push(json!({"name":"t3_submit_output","inputSchema":{"type":"object","properties":{"json":{"type":"string","maxLength":200000}},"required":["json"]}}));
    json!({"tools":items})
}
fn spec(app: &App, params: &Value) -> Result<Value> {
    let args = &params["arguments"];
    let string = |v: &Value, k: &str| -> Result<String> {
        let s = required(v, k)?;
        ensure!(
            s.len() <= 1024 && !s.chars().any(char::is_control),
            "Invalid card text"
        );
        Ok(s.into())
    };
    match required(params, "name")? {
        "request_secret" => {
            ensure!(
                args.get("delivery").is_none_or(|d| d == "file") && args.get("value").is_none(),
                "Invalid delivery"
            );
            let mut item = json!({"type":"secret_request","delivery":"file","label":string(args,"label")?,"reason":string(args,"reason")?});
            if args.get("delivery").is_none() {
                item.as_object_mut().unwrap().remove("delivery");
            }
            if let Some(value) = args.get("fields") {
                let mut fields = vec![];
                let mut names = std::collections::HashSet::new();
                for field in value.as_array().context("Invalid fields")? {
                    let name = string(field, "name")?;
                    ensure!(
                        name.len() <= 64
                            && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
                            && names.insert(name.clone()),
                        "Invalid field name"
                    );
                    fields.push(json!({"name":name,"label":string(field,"label")?,"secret":field["secret"]!=false,"optional":field["optional"]==true}));
                }
                ensure!((1..=8).contains(&fields.len()), "Invalid field count");
                item["fields"] = json!(fields)
            }
            Ok(item)
        }
        "t3_environment_link" => {
            let mut item = json!({"type":"link_request","reason":string(args,"reason")?});
            if args.get("hint").is_some() {
                item["hint"] = json!(string(args, "hint")?)
            }
            Ok(item)
        }
        "t3_feedback" => {
            ensure!(
                app.settings.feedback_enabled()
                    && matches!(
                        args["kind"].as_str(),
                        Some("bug" | "confusing" | "missing_capability" | "wrong_docs" | "other")
                    ),
                "Feedback unavailable"
            );
            let workaround = if args.get("workaround").is_some() {
                string(args, "workaround")?
            } else {
                String::new()
            };
            Ok(
                json!({"type":"feedback_request","preview":{"kind":args["kind"],"subject":string(args,"subject")?,
                "actual":string(args,"actual")?,"expected":string(args,"expected")?,"workaround":workaround,"trace":null}}),
            )
        }
        _ => anyhow::bail!("Unknown tool"),
    }
}
async fn ask(app: App, route: &Route, params: &Value) -> Result<Value> {
    let mut current = route.active.clone();
    let run = current.borrow_and_update().clone().context("Turn ended")?;
    if params["name"] == "t3_submit_output" {
        let input = params["arguments"].clone();
        return tokio::task::spawn_blocking(move || {
            output::submit(&app.store, &run.thread, &run.id, &input)
        })
        .await?;
    }
    #[cfg(any(unix, windows))]
    if app.requests.is_some()
        && let Some(name) = params["name"].as_str().filter(|n| {
            n.starts_with("preview_")
                || matches!(
                    *n,
                    "t3_preview_close" | "t3_preview_list" | "html_preview" | "html_render"
                )
        })
    {
        return tokio::select! {biased;
            _=current.changed()=>anyhow::bail!("Turn ended"),
            result=crate::preview::automation::call(&app,&run.thread,&run.id,name,&params["arguments"])=>result
        };
    }
    ensure!(
        app.requests.is_some()
            && (params["name"] == "t3_thread_import" || params.to_string().len() <= 512 * 1024),
        "Unavailable"
    );
    let name = required(params, "name")?;
    if bridge::contains(name) {
        return tokio::select! {biased;
            _=current.changed()=>anyhow::bail!("Turn ended"),
            result=bridge::call(app,&run,name,&params["arguments"])=>result
        };
    }
    if matches!(
        name,
        "orchestrator_capabilities" | "delegate_task" | "task_status" | "task_cancel"
    ) {
        return tokio::select! {biased;
            _=current.changed()=>anyhow::bail!("Turn ended"),
            result=tasks::call(app,&run,name,&params["arguments"])=>result
        };
    }
    let input = spec(&app, params)?;
    let (_card, answer) = tokio::task::spawn_blocking(move || register(app, run, input)).await??;
    tokio::select! {
        biased;
        _=current.changed()=>anyhow::bail!("Turn ended"),
        result=answer=>Ok(result?)
    }
}
async fn handle(
    State(route): State<Arc<Route>>,
    headers: HeaderMap,
    Json(v): Json<Value>,
) -> Response {
    if headers.contains_key("origin")
        || headers.get("host").is_none_or(|v| v != route.host.as_str())
        || headers
            .get("authorization")
            .is_none_or(|v| !bool::from(v.as_bytes().ct_eq(route.key.as_bytes())))
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Some(app) = route.server.upgrade() else {
        return StatusCode::GONE.into_response();
    };
    let Some(id) = v.get("id") else {
        return StatusCode::ACCEPTED.into_response();
    };
    let result = match v["method"].as_str() {
        Some("initialize") => {
            json!({"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"cadre","version":env!("CARGO_PKG_VERSION")}})
        }
        Some("ping") => json!({}),
        Some("tools/list") => tools(&app),
        Some("tools/call") => match ask(app, &route, &v["params"]).await {
            Ok(reply) => {
                let mut reply = match reply {
                    Value::Object(_) => reply,
                    Value::Null => json!({"ok":true}),
                    _ => json!({"result":reply}),
                };
                let image = reply
                    .as_object_mut()
                    .and_then(|o| o.remove("_cadrePng"))
                    .and_then(|v| v.as_str().map(str::to_owned));
                let mut content = vec![json!({"type":"text","text":reply.to_string()})];
                if let Some(data) = image {
                    content.push(json!({"type":"image","mimeType":"image/png","data":data}));
                }
                json!({"structuredContent":reply,"content":content})
            }
            Err(error)
                if error.is::<output::InvalidOutput>() || error.is::<bridge::ToolError>() =>
            {
                json!({"isError":true,"content":[{"type":"text","text":error.to_string()}]})
            }
            Err(_) => {
                json!({"isError":true,"content":[{"type":"text","text":"The operation failed. Check the target, permissions and active turn."}]})
            }
        },
        _ => {
            return Json(
                json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Unknown method"}}),
            )
            .into_response();
        }
    };
    Json(json!({"jsonrpc":"2.0","id":id,"result":result})).into_response()
}
