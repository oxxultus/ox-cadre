use super::*;
use crate::{detail, turn::delegation};
use uuid::Uuid;

pub(super) fn schemas(items: &mut Vec<Value>) {
    items.push(json!({"name":"orchestrator_capabilities","description":"List local providers, available models, runtime modes and permitted linked environments before delegating a task.","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}));
    let text = json!({"type":"string"});
    let task_id = json!({"type":"object","properties":{"taskId":text},"required":["taskId"],"additionalProperties":false});
    items.push(json!({"name":"delegate_task","description":"Start an independent child agent with only the supplied task. Keep taskId for task_status or task_cancel. Never send secrets.","inputSchema":{
        "type":"object","required":["task"],"additionalProperties":false,"properties":{
        "task":text,"title":text,"clientRequestId":text,"mode":{"enum":["async","wait"]},"timeoutMs":{"type":"integer","minimum":1,"maximum":45000},
        "isolation":{"enum":["shared","worktree"]},"runtimeMode":{"enum":["inherit","approval-required","auto-accept-edits","auto","full-access"]},
        "interactionMode":{"enum":["inherit","default","plan"]},"target":{"type":"object","properties":{"environmentId":text,"projectId":text,"providerInstanceId":text,"model":text,"options":{"type":"object"}},"additionalProperties":false}
        }}}));
    items.push(json!({"name":"task_status","description":"Read the status and result of one child of this thread.","inputSchema":task_id}));
    items.push(json!({"name":"task_cancel","description":"Stop a running child task in this thread.","inputSchema":task_id}));
}

fn status(app: &App, run: &Run, key: &str) -> Result<Value> {
    let db = app.store.connection()?;
    delegation::active(&db, &run.thread, &run.id)?;
    let t = delegation::task(&db, &run.thread, key)?;
    Ok(
        json!({"remoteChild":t["remoteChild"],"taskId":t["id"],"childThreadId":t["childThreadId"],"status":t["status"],"result":t["result"]}),
    )
}

pub(super) async fn call(app: App, run: &Run, name: &str, args: &Value) -> Result<Value> {
    let (parent, r) = {
        let db = app.store.connection()?;
        (
            detail::thread(&db, &run.thread)?,
            delegation::active(&db, &run.thread, &run.id)?,
        )
    };
    if name == "orchestrator_capabilities" {
        let mut info = crate::provider::capabilities(&app);
        if delegation::remote::allowed(&parent) {
            info["linkedEnvironments"] = app.peers.delegation_targets();
        }
        return Ok(info);
    }
    let wait = args["mode"] == "wait";
    let key = if name == "delegate_task" {
        let inherit = |k: &str| {
            args.get(k)
                .filter(|v| *v != "inherit")
                .unwrap_or(&parent[k])
                .clone()
        };
        let target = &args["target"];
        ensure!(
            target.is_null()
                || target
                    .as_object()
                    .is_some_and(|m| m.keys().all(|k| matches!(
                        k.as_str(),
                        "providerInstanceId" | "model" | "options" | "environmentId" | "projectId"
                    ))),
            "Unknown child target"
        );
        let mut model = parent["modelSelection"].clone();
        if let Some(instance) = target.get("providerInstanceId")
            && model["instanceId"] != *instance
        {
            model = json!({"instanceId":instance,"model":"default"});
        }
        if let Some(m) = target.get("model") {
            if *m != model["model"] {
                model.as_object_mut().unwrap().remove("options");
            }
            model["model"] = m.clone();
        }
        if let Some(options) = target.get("options") {
            model["options"] = options.clone();
        }
        let root = r["rootNodeId"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| format!("root:{}", run.id));
        let nonce = args["clientRequestId"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        let mut command = json!({"type":"delegated_task.request","commandId":format!("delegate:{}:{nonce}",run.id),"parentThreadId":run.thread,"parentRunId":run.id,"parentNodeId":root,
            "task":required(args,"task")?,"createdBy":"agent","creationSource":"mcp","title":args["title"],"modelSelection":model,"runtimeMode":inherit("runtimeMode"),
            "interactionMode":inherit("interactionMode"),"completionWake":if wait{"settled_only"}else{"always"}});
        ensure!(
            args.get("isolation")
                .is_none_or(|v| matches!(v.as_str(), Some("shared" | "worktree"))),
            "Unsupported isolation"
        );
        if args["isolation"] == "worktree" {
            command["workspaceStrategy"] = json!({"type":"worktree"});
        }
        let result = if target.get("environmentId").is_some()
            && target["environmentId"] != app.config["environment"]["environmentId"]
        {
            let owner = app.clone();
            let target = target.clone();
            tokio::spawn(async move { delegation::remote::launch(owner, command, target).await })
                .await??
        } else {
            ensure!(
                target
                    .get("projectId")
                    .is_none_or(|p| p == &parent["projectId"]),
                "Invalid local project"
            );
            delegation::launch(app.clone(), command, parent["interactionMode"] != "plan").await?
        };
        required(&result, "taskId")?.to_owned()
    } else {
        required(args, "taskId")?.to_owned()
    };
    if name == "task_cancel" {
        delegation::stop(&app, &run.thread, &key, None, &Uuid::new_v4().to_string())?
            .context("Unknown child")?;
    }
    let mut changes = app
        .store
        .changes
        .as_ref()
        .context("No subscriptions")?
        .subscribe();
    let deadline = tokio::time::Instant::now()
        + std::time::Duration::from_millis(
            args["timeoutMs"].as_u64().unwrap_or(30000).clamp(1, 45000),
        );
    loop {
        let mut result = status(&app, run, &key)?;
        if matches!(result["status"].as_str(), Some("completed" | "failed")) {
            let _ = delegation::command(
                &app,
                &json!({"type":"delegated_task.completion-delivery.acknowledge","commandId":format!("ack:{}:{key}",run.id),"parentThreadId":run.thread,"taskId":key,"observedByRunId":run.id}),
            );
            return Ok(result);
        }
        if !wait || result["status"] != "running" {
            return Ok(result);
        }
        if tokio::time::timeout_at(deadline, changes.recv())
            .await
            .is_err()
        {
            result["next"] = json!("Completion will be delivered to this thread.");
            return Ok(result);
        }
    }
}
