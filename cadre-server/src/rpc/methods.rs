use super::http::write_project;
use super::*;
use chrono::Utc;

pub(super) async fn call(
    app: &App,
    method: &str,
    payload: Value,
    access: auth::Permissions,
) -> Result<Value, Value> {
    let invalid = || json!({"_tag":"Die","defect":"Unsupported RPC method or invalid payload"});
    if !payload.is_object() {
        return Err(invalid());
    }
    let read = match method {
        "subscribeServerLifecycle" => {
            return Ok(json!({"version":1,"type":"welcome","sequence":1,
            "payload":{"cwd":app.config["cwd"],"projectName":"Cadre","bootstrapStatus":"complete",
            "environment":app.config["environment"]}}));
        }
        "tools.list" => {
            let app = app.clone();
            let error = || json!({"_tag":"Fail","error":{"_tag":"AgentToolsListError","message":"Could not list agent tools."}});
            return tokio::task::spawn_blocking(move || crate::provider::mcp::list(&app, &payload))
                .await
                .map_err(|_| error())?
                .map_err(|_| error());
        }
        "orchestration.dispatchCommand"
        | "orchestration.launchThread"
        | "projects.mutate"
        | "orchestration.forceStopThread" => {
            if !access.editable {
                return Err(
                    json!({"_tag":"Fail","error":{"_tag":"EnvironmentAuthorizationError",
                    "message":"The session is read-only","requiredScope":"orchestration:operate"}}),
                );
            }
            if payload["type"] == "runtime-request.respond"
                && payload["decision"] == "acceptAlways"
                && !access.settings_write
            {
                return Err(
                    json!({"_tag":"Fail","error":{"_tag":"EnvironmentAuthorizationError",
                    "message":"Remembering an approval requires settings access","requiredScope":"settings:write"}}),
                );
            }
            if method == "orchestration.forceStopThread" {
                let thread = crate::command::required(&payload, "threadId")
                    .map_err(|_| invalid())?
                    .to_owned();
                let app = app.clone();
                let mut error =
                    json!({"_tag":"OrchestrationV2ForceStopThreadError","threadId":thread});
                match tokio::task::spawn_blocking(move || {
                    crate::provider::force_stop(&app, &payload)
                })
                .await
                {
                    Ok(Ok(crate::provider::Stop::Stopped(result))) => return Ok(result),
                    Ok(Ok(crate::provider::Stop::Superseded)) => {
                        error["reason"] = json!("superseded")
                    }
                    _ => {}
                }
                return Err(json!({"_tag":"Fail","error":error}));
            }
            let id = crate::command::required(&payload, "commandId")
                .map_err(|_| invalid())?
                .to_string();
            if method == "projects.mutate" {
                return write_project(app,payload,access).await.map_err(|_|json!({"_tag":"Fail","error":{
                    "_tag":"ProjectMutationError","commandId":id,"message":"Unsupported project mutation, conflicting id, or invalid directory"
                }}));
            }
            let launch = method == "orchestration.launchThread";
            let failure = if launch {
                json!({"_tag":"OrchestrationV2ThreadLaunchError","commandId":id,
                    "projectId":crate::command::required(&payload,"projectId").map_err(|_|invalid())?,
                    "message":"Could not launch this local thread with the configured provider."})
            } else {
                json!({"_tag":"OrchestrationV2DispatchCommandError","commandId":id,
                    "commandType":crate::command::required(&payload,"type").map_err(|_|invalid())?,
                    "message":"Unsupported command, conflicting id, unavailable provider, or invalid thread state."})
            };
            if !launch && payload["type"] == "delegated_task.request" {
                if payload["createdBy"] != "user" {
                    return Err(json!({"_tag":"Fail","error":failure}));
                }
                return crate::turn::delegation::launch(app.clone(), payload, access.git_write)
                    .await
                    .map(|v| json!({"sequence":v["sequence"]}))
                    .map_err(|_| json!({"_tag":"Fail","error":failure}));
            }
            if !launch && payload["type"] == "thread.auto-settle" {
                return Err(json!({"_tag":"Fail","error":failure}));
            }
            if !launch && payload["type"] == "prepared-run.retry" {
                return crate::git::retry(app.clone(), payload, access)
                    .await
                    .map_err(|_| json!({"_tag":"Fail","error":failure}));
            }
            if payload["type"] == "checkpoint.rollback"
                && payload["restoreFiles"] != false
                && !access.git_write
            {
                return Err(json!({"_tag":"Fail","error":failure}));
            }
            let owner = app.clone();
            let deleted =
                (payload["type"] == "thread.delete" && access.git_write && access.settings_write)
                    .then(|| payload["threadId"].as_str().map(str::to_owned))
                    .flatten();
            return match tokio::task::spawn_blocking(move || {
                crate::provider::dispatch(owner, payload, launch)
            })
            .await
            {
                Ok(Ok(value)) => {
                    if let Some(id) = deleted
                        && app.settings.cleanup_deleted()
                    {
                        crate::diagnostics::after_delete(app.clone(), access, id);
                    }
                    Ok(value)
                }
                _ => Err(json!({"_tag":"Fail","error":failure})),
            };
        }
        "orchestration.getThreadProjection" | "orchestration.subscribeThread" => {
            let id = crate::command::required(&payload, "threadId")
                .map_err(|_| invalid())?
                .to_string();
            if method == "orchestration.subscribeThread" {
                let options = detail::wire::Options {
                    bodies: payload["acceptCompactItemBodies"] == true,
                    visible: payload["acceptCompactTurnItems"] == true,
                    ids: payload["acceptCompactIds"] == true,
                };
                let mut snapshot = query(app, Read::Page(id, None, options)).await?;
                snapshot["kind"] = json!("snapshot");
                return Ok(snapshot);
            }
            Read::Detail(
                serde_json::from_value(payload).map_err(|_| invalid())?,
                false,
            )
        }
        "orchestration.getNativeChildWork" => Read::Native(
            crate::command::required(&payload, "threadId")
                .map_err(|_| invalid())?
                .to_owned(),
        ),
        "orchestration.getTurnItem" => Read::Item(
            crate::command::required(&payload, "threadId")
                .map_err(|_| invalid())?
                .to_string(),
            crate::command::required(&payload, "itemId")
                .map_err(|_| invalid())?
                .to_string(),
        ),
        "orchestration.getArchivedShellSnapshot" => Read::Shell(true),
        "orchestration.subscribeShell" => {
            let snapshot = query(app, Read::Shell(false)).await?;
            return Ok(json!({"kind":"snapshot","snapshot":snapshot}));
        }
        "pullRequests.subscribeLinkedThreadRefreshes" => return Ok(json!(0)),
        "pullRequests.invalidate" => {
            app.pr_refreshes.invalidate(app.git.as_ref()).await;
            app.pr_refreshes.check_watches.notify_one();
            return Ok(Value::Null);
        }
        "server.probe" => return Ok(json!({"serverTime":Utc::now()})),
        "server.getConfig" => return Ok(app.configuration()),
        "orchestration.getThreadTitles" | "orchestration.getThreadLinkMetadata" => {
            let ids: Vec<String> =
                serde_json::from_value(payload["threadIds"].clone()).map_err(|_| invalid())?;
            if ids.len() > 4096 || ids.iter().any(|s| s.trim().is_empty() || s.trim() != s) {
                return Err(invalid());
            }
            Read::Titles(ids, method == "orchestration.getThreadLinkMetadata")
        }
        "orchestration.getWorktreeThreadIds" => {
            let Some(path) = payload["worktreePath"]
                .as_str()
                .filter(|p| !p.trim().is_empty() && p.trim() == *p)
            else {
                return Err(invalid());
            };
            Read::Worktree(path.to_owned())
        }
        _ => return Err(invalid()),
    };
    query(app, read).await
}
