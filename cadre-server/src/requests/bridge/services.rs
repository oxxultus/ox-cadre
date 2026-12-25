use super::*;

const PREFS: &[&str] = &[
    "environmentName",
    "defaultThreadEnvMode",
    "newWorktreesStartFromOrigin",
    "enableProviderUpdateChecks",
    "backgroundActivity",
    "sourceControlWritingStyle",
];

fn summary(task: &Value) -> Value {
    let mut result = pick(
        task,
        &[
            "id",
            "title",
            "prompt",
            "enabled",
            "schedule",
            "projectId",
            "threadId",
            "threadMode",
            "sendMode",
            "modelSelection",
            "runtimeMode",
            "createdAt",
            "updatedAt",
            "nextRunAt",
            "lastRunAt",
            "lastRunStatus",
            "runCount",
        ],
    );
    if result["schedule"]["type"] == "webhook" {
        result["schedule"] = json!({"type":"webhook"});
    }
    result
}
async fn schedule(s: &Scope<'_>, name: &str, p: &Value) -> Result<Value> {
    s.admin()?;
    let mut access = auth::available(&s.app);
    access.terminal_operate = false;
    let invoke = |tag: &str, input: Value| {
        crate::scheduled::invoke(
            s.app.clone(),
            access,
            tag.into(),
            input,
            Some((s.run.thread.clone(), s.run.id.clone())),
        )
    };
    let (data, _) = invoke("scheduledTasks.subscribe", json!({}))
        .await
        .map_err(|_| anyhow::anyhow!("Cannot list scheduled tasks"))?;
    let key = p.get("scheduledTaskId").or_else(|| p.get("taskId"));
    let tasks = items(&data["tasks"]);
    let current = key
        .map(|key| {
            tasks
                .iter()
                .find(|task| task["id"] == *key)
                .context("Unknown task")
        })
        .transpose()?;
    if name == "list_scheduled_tasks" {
        let rows: Vec<_> = tasks
            .iter()
            .filter(|task| {
                key.is_none_or(|v| v == &task["id"])
                    && p.get("projectId").is_none_or(|v| v == &task["projectId"])
            })
            .map(summary)
            .collect();
        return Ok(json!({"tasks":rows}));
    }
    let (tag, args) = match name {
        "delete_scheduled_task" => ("scheduledTasks.delete", json!({"id":key})),
        "run_scheduled_task_now" => ("scheduledTasks.runNow", json!({"id":key})),
        "schedule_task" => {
            let mut args = json!({"enabled":true,"workspaceStrategy":{"type":"root"},"projectId":s.project(),"modelSelection":s.thread["modelSelection"],"runtimeMode":s.thread["runtimeMode"],"interactionMode":"default"});
            if let Some(old) = current {
                let fields = pick(
                    old,
                    &[
                        "id",
                        "title",
                        "prompt",
                        "enabled",
                        "schedule",
                        "projectId",
                        "modelSelection",
                        "runtimeMode",
                        "threadMode",
                        "sendMode",
                        "threadId",
                    ],
                );
                args.as_object_mut()
                    .unwrap()
                    .extend(fields.as_object().unwrap().clone());
                args["requireExisting"] = json!(true);
            }
            for k in [
                "title",
                "projectId",
                "prompt",
                "schedule",
                "enabled",
                "sendMode",
            ] {
                if let Some(v) = p.get(k) {
                    args[k] = v.clone();
                }
            }
            if args["title"].is_null() {
                args["title"] = json!(
                    required(&args, "prompt")?
                        .chars()
                        .take(80)
                        .collect::<String>()
                )
            }
            if let Some(key) = p["clientRequestId"].as_str() {
                args["commandId"] = json!(format!("agent-schedule:{}:{key}", s.run.thread))
            }
            if p["bindToCurrentThread"] == true || p["freshSession"] == true {
                ensure!(
                    args["projectId"] == s.project() && p["bindToCurrentThread"] != false,
                    "Invalid binding"
                );
                args["threadId"] = json!(s.run.thread);
                args["threadMode"] = json!(if p["freshSession"] == true {
                    "fresh_session"
                } else {
                    "continue"
                });
            } else if p["bindToCurrentThread"] == false {
                args["threadId"] = Value::Null;
                args["threadMode"] = json!("new_thread");
                args["unbindThread"] = json!(true);
            }
            ("scheduledTasks.upsert", args)
        }
        _ => anyhow::bail!("Unknown task operation"),
    };
    let (result, _) = invoke(tag, args)
        .await
        .map_err(|_| anyhow::anyhow!("Task rejected"))?;
    Ok(if let Some(task) = result.get("task") {
        json!({"scheduledTaskId":task["id"],"task":summary(task)})
    } else {
        result
    })
}
pub(super) async fn call(s: &Scope<'_>, name: &str, p: &Value) -> Result<Value> {
    if name == "t3_theme_read" {
        return s.app.settings.theme(p, false);
    }
    s.admin()?;
    match name {
        "device_open" | "device_close" | "device_list" | "device_screenshot" => {
            let mut args = p.clone();
            args["threadId"] = json!(s.run.thread);
            s.app
                .devices
                .agent(&s.app, &name.replace('_', "."), &args)
                .await
        }
        "t3_widget_list" => s.rpc("homeWidgets.subscribe", json!({})).await,
        "t3_widget_delete" => s.rpc("homeWidgets.delete", p.clone()).await,
        "t3_widget_set" => crate::widgets::set(&s.app, &s.run.thread, &s.run.id, p),
        "t3_theme_set" => s.app.settings.theme(p, true),
        "t3_environment_preferences_update" => {
            let patch = pick(p, PREFS);
            ensure!(!patch.as_object().unwrap().is_empty(), "No preferences");
            s.rpc("server.updateSettings", json!({"patch":patch}))
                .await?;
            Ok(pick(&s.rpc("server.getSettings", json!({})).await?, PREFS))
        }
        "t3_environment_read" => {
            let preferences = pick(&s.rpc("server.getSettings", json!({})).await?, PREFS);
            let machine = s.rpc("server.getHostResources", json!({})).await?;
            let mut result = pick(
                &s.app.config["environment"],
                &["environmentId", "label", "platform", "arch"],
            );
            result["machine"] = machine;
            result["preferences"] = preferences;
            Ok(result)
        }
        "t3_mcp_server_update" | "t3_mcp_servers_read" => {
            if let Some(project) = p["projectId"].as_str() {
                s.project_data(project)?;
            }
            crate::provider::mcp::configure(
                &s.app,
                p,
                name == "t3_mcp_server_update",
                s.project(),
                &s.run.secret_refs,
            )
        }
        "t3_attachment_prepare_upload" => {
            crate::assets::prepare_turn(&s.app, s.run.session, &p["upload"])
        }
        "t3_attachment_discard" => {
            crate::assets::discard_turn(&s.app, s.run.session, required(p, "attachmentId")?)
        }
        _ => schedule(s, name, p).await,
    }
}
