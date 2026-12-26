use super::*;
use anyhow::{Context, Result, bail, ensure};
use uuid::Uuid;

fn text<'a>(input: &'a Value, key: &str) -> Result<&'a str> {
    input[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .with_context(|| format!("Missing {key}"))
}

fn selection(app: &App, input: &Value) -> Result<Value> {
    let catalog = app.providers.snapshot();
    let providers = catalog.as_array().context("No providers")?;
    let provider = match input["provider"].as_str() {
        Some(id) => providers
            .iter()
            .find(|p| p["instanceId"] == id)
            .context("Unknown provider")?,
        None if providers.len() == 1 => &providers[0],
        _ => bail!("Select a provider with --provider"),
    };
    let models = provider["models"].as_array().context("Missing models")?;
    let id = text(provider, "instanceId")?;
    let model = match input["model"].as_str() {
        Some(name) => {
            ensure!(
                models.iter().any(|m| m["slug"] == name),
                "{name} is not advertised by provider {id}"
            );
            name
        }
        None => text(
            models
                .iter()
                .find(|m| m["isDefault"] == true)
                .or_else(|| models.first())
                .context("Missing model")?,
            "slug",
        )?,
    };
    Ok(json!({"instanceId":id,"model":model}))
}

async fn invoke(app: &App, method: &str, payload: Value) -> Result<Value> {
    methods::call(app, method, payload, auth::available(app))
        .await
        .map_err(|e| {
            anyhow::anyhow!(
                "{}",
                e["error"]["message"].as_str().unwrap_or("Command failed")
            )
        })
}

fn read_thread(app: &App, id: &str) -> Result<Value> {
    crate::shell::thread_rows(&*app.store.connection()?, false, Some(id))?
        .pop()
        .context("Unknown thread")
}

pub(crate) async fn local(app: &App, input: &Value) -> Result<Value> {
    let action = text(input, "action")?;
    if action.starts_with("workflow.") {
        let target = &input["target"];
        let (tag, payload) = match action {
            "workflow.list" => ("workflows.subscribe", json!({})),
            "workflow.start" => (
                "workflows.start",
                json!({"name":target,"requestId":Uuid::new_v4()}),
            ),
            "workflow.show" => ("workflows.get", json!({"runId":target})),
            "workflow.resume" => ("workflows.resume", json!({"runId":target})),
            "workflow.cancel" => ("workflows.cancel", json!({"runId":target})),
            _ => bail!("Unknown workflow action"),
        };
        return crate::rpc::agent_service(app, auth::available(app), Uuid::new_v4(), tag, payload)
            .await
            .map_err(|e| {
                anyhow::anyhow!(
                    "{}",
                    e["message"].as_str().unwrap_or("Workflow request failed")
                )
            });
    }
    let target = text(input, "target")?;
    let key = Uuid::new_v4().to_string();
    if action == "thread.show" {
        return read_thread(app, target);
    }
    ensure!(auth::available(app).editable, "Read-only workspace");
    let mut events = app
        .store
        .changes
        .as_ref()
        .context("No editable workspace")?
        .subscribe();
    let id = match action {
        "project.add" | "thread.start" => {
            let path = std::path::Path::new(target);
            if action == "project.add" || (path.is_absolute() && path.is_dir()) {
                add_workspace(app, path.into()).await?;
            }
            let projects = crate::shell::project_rows(&*app.store.connection()?, None)?;
            let project = projects
                .iter()
                .find(|p| p["id"] == target || p["workspaceRoot"] == target)
                .context("Project not found")?;
            if action == "project.add" {
                return Ok(project.clone());
            }
            let id = Uuid::new_v4().to_string();
            let body = text(input, "message")?;
            let default_title: String = body.chars().take(80).collect();
            let workspace = match input["worktree"].as_str() {
                Some(base) => {
                    json!({"type":"worktree","baseRef":base,"branch":format!("cadre/{id}")})
                }
                None => json!({"type":"root"}),
            };
            invoke(app,"orchestration.launchThread", json!({
                "threadId":id,"projectId":project["id"],"title":input["title"].as_str().unwrap_or(&default_title),
                "commandId":key,"generateTitle":false,"creationSource":"web",
                "modelSelection":selection(app,input)?,"runtimeMode":"approval-required","interactionMode":"default",
                "workspaceStrategy":workspace,
                "initialMessage":{"messageId":Uuid::new_v4().to_string(),"attachments":[],"text":body}
            })).await?;
            id
        }
        "thread.send" => {
            let mut payload = json!({"type":"message.dispatch","threadId":target,"commandId":key,
                "messageId":Uuid::new_v4().to_string(),"createdBy":"user","creationSource":"web",
                "text":text(input,"message")?,"attachments":[],"dispatchMode":{"type":"queue_after_active"}});
            if input["provider"].is_string() || input["model"].is_string() {
                payload["modelSelection"] = selection(app, input)?;
            }
            invoke(app, "orchestration.dispatchCommand", payload).await?;
            target.to_owned()
        }
        _ => bail!("Unsupported local command"),
    };
    if input["wait"] != true {
        return Ok(json!({"threadId":id}));
    }
    loop {
        let state = read_thread(app, &id)?;
        if !state["pendingRuntimeRequest"].is_null()
            || (state["activeRunId"].is_null() && state["latestRunId"].is_string())
        {
            return Ok(
                json!({"threadId":id,"status":state["status"],"runId":state["latestRunId"],"pendingRuntimeRequest":state["pendingRuntimeRequest"]}),
            );
        }
        if let Err(tokio::sync::broadcast::error::RecvError::Closed) = events.recv().await {
            bail!("Server closing")
        }
    }
}
