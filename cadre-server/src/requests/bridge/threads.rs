use super::*;
use crate::peers::tools;

fn segment(id: &str) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(id.len());
    for b in id.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_') {
            out.push(b as char);
        } else {
            write!(&mut out, "%{b:02X}").unwrap();
        }
    }
    out
}

pub(super) fn linked(name: &str, env: &str, mut reply: Value) -> Value {
    if name.starts_with("t3_thread_") || name == "create_threads" {
        let attach = |row: &mut Value| {
            if let Some(id) = row["threadId"].as_str() {
                row["link"] = json!(format!(
                    "<cadre://threads/{}/{}>",
                    segment(env),
                    segment(id)
                ));
            }
        };
        attach(&mut reply);
        if let Some(t) = reply.get_mut("thread") {
            attach(t);
        }
        if name == "t3_thread_list"
            && let Some(threads) = reply.get_mut("threads").and_then(Value::as_array_mut)
        {
            threads.iter_mut().for_each(attach);
        }
    }
    reply
}

fn background(s: &Scope<'_>, p: &Value) -> Result<Value> {
    let ids = items(&p["taskIds"]);
    ensure!(!ids.is_empty() && ids.len() <= 100, "Invalid task count");
    let waiting = p["waiting"] != false;
    let user = waiting && p["needsUserAction"] == true;
    let mut changed = Vec::new();
    s.app.store.commit_thread(&s.run.thread,None,|db,now|{
        let r=turn::delegation::active(db,&s.run.thread,&s.run.id)?;
        let provider=required(&r,"providerThreadId")?;
        let raw:String=db.query_row("SELECT payload_json FROM orchestration_v2_projection_provider_threads WHERE thread_id=?1 AND provider_thread_id=?2",params![s.run.thread,provider],|r|r.get(0))?;
        let mut row:Value=serde_json::from_str(&raw)?;
        let mut tasks=items(&row["pendingBackgroundTasks"]).to_vec();
        for key in ids{
            ensure!(key.as_str().is_some_and(|v|!v.trim().is_empty()&&v.len()<=512),"Invalid task id");
            if !tasks.iter().any(|t|t["taskId"]==*key)&&waiting{tasks.push(json!({"taskId":key,"kind":"command","runId":s.run.id}));}
            if let Some(t)=tasks.iter_mut().find(|t|t["taskId"]==*key&&t["kind"]!="subagent"){
                let map=t.as_object_mut().context("Task")?;
                for k in ["awaited","needsUserAction","needsUserActionAt"]{map.remove(k);}
                if waiting{t["awaited"]=json!(true);}
                if user{t["needsUserAction"]=json!(true);t["needsUserActionAt"]=json!(now);}
                changed.push(key);
            }
        }
        if !waiting {
            tasks.retain(|t| !(t["kind"]=="command" && ids.contains(&t["taskId"]) &&
                t.as_object().is_some_and(|m| m.len()==3 && m.contains_key("runId"))));
        }
        ensure!(tasks.len()<=256,"Task limit");
        row["pendingBackgroundTasks"]=json!(tasks);
        row["updatedAt"]=json!(now);
        db.execute("UPDATE orchestration_v2_projection_provider_threads SET payload_json=?1,updated_at=?2 WHERE provider_thread_id=?3",params![row.to_string(),now,provider])?;
        Ok(vec![Event::new("provider-thread.updated",row,Some(&s.run.id))])
    })?;
    Ok(json!({"taskIds":changed,"waiting":waiting,"needsUserAction":user}))
}

async fn queue(s: &Scope<'_>, p: &Value) -> Result<Value> {
    let tid = s.target(p);
    s.read(tid)?;
    let action = required(p, "action")?;
    if matches!(action, "list" | "read") {
        let db = s.app.store.connection()?;
        let queue = turn::queue::pending(&db, tid)?;
        let offset = p["cursor"].as_u64().unwrap_or(0) as usize;
        let limit = p["limit"].as_u64().unwrap_or(20).clamp(1, 100) as usize;
        let mut rows = Vec::new();
        for (pos, r) in queue.iter().enumerate() {
            if action == "read" {
                if r["id"] != p["queuedRunId"] {
                    continue;
                }
            } else if pos < offset || rows.len() == limit {
                continue;
            }
            let (msg, _) = turn::queue::inputs(&db, tid, r)?;
            let entry = json!({"queuedRunId":r["id"],"position":pos,"text":msg["text"],"attachments":msg["attachments"],"modelSelection":r["modelSelection"],"held":r["queueHeld"]});
            if action == "read" {
                return Ok(entry);
            }
            rows.push(entry);
        }
        ensure!(action == "list", "Missing queued run");
        return Ok(
            json!({"threadId":tid,"items":rows,"nextCursor":(offset.saturating_add(limit)<queue.len()).then(||offset+limit)}),
        );
    }
    if action == "promote_to_steer" {
        return s
            .command(
                "queued-message.promote-to-steer",
                tid,
                pick(p, &["queuedRunId", "targetRunId"]),
            )
            .await;
    }
    ensure!(
        matches!(action, "edit" | "cancel" | "reorder"),
        "Invalid queue operation"
    );
    let mut data = pick(p, &["text", "beforeRunId"]);
    data["runId"] = p["queuedRunId"].clone();
    s.command(&format!("queued-run.{action}"), tid, data).await
}
async fn pending(s: &Scope<'_>, p: &Value) -> Result<Value> {
    let tid = s.target(p);
    let projection = s.projection(tid)?;
    let questions: Vec<_> = items(&projection["turnItems"])
        .iter()
        .filter(|i| i["type"] == "user_input_request" && i["status"] == "waiting")
        .collect();
    if p["action"] == "list" {
        return Ok(json!({"requests":questions}));
    }
    let question = questions
        .into_iter()
        .find(|i| i["requestId"] == p["requestId"])
        .context("Unknown question")?;
    if p["action"] == "read" {
        return Ok(question.clone());
    }
    ensure!(
        p["action"] == "respond" && p["answers"].is_object() && tid != s.run.thread,
        "Only another thread's questions can be answered"
    );
    s.command("runtime-request.respond",tid,json!({"requestId":p["requestId"],"answers":p["answers"],"createdBy":"agent","creationSource":"mcp"})).await
}
pub(super) fn notify(s: &Scope<'_>, reply: &Value, environment: Option<String>) {
    let (Some(thread), Some(run)) = (reply["threadId"].as_str(), reply["runId"].as_str()) else {
        return;
    };
    let source = s.run.thread.clone();
    let mut target = json!({"threadId":thread});
    if let Some(env) = &environment {
        target["environmentId"] = json!(env);
    }
    let request =
        json!({"threadId":thread,"runId":run,"timeoutMs":45000,"untilDelegatedWorkSettled":true});
    let mut notice = json!({"project":s.project(),"mode":s.thread["runtimeMode"],"interaction":s.thread["interactionMode"],
        "id":format!("launch-notice:{}:{thread}:{run}",environment.as_deref().unwrap_or("here")),
        "notification":{"source":{"kind":"system","launchedThreadId":thread},"threads":[target]}});
    let owner = Arc::downgrade(&s.app);
    tokio::spawn(async move {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(86400), async {
            while let Some(app) = owner.upgrade() {
                let result = if let Some(env) = &environment {
                    let mut peer = app.peers.linked_peer(env).await?;
                    peer.call(&app, "t3_thread_wait", request.clone()).await?
                } else {
                    tools::wait(&app, &request).await?
                };
                if result["timedOut"] == true {
                    if app.store.changes.is_none() {
                        return Ok::<(), anyhow::Error>(());
                    }
                    continue;
                }
                let status = result["resultRun"]["status"]
                    .as_str()
                    .or_else(|| result["status"].as_str())
                    .context("Missing result")?;
                let outcome = match status {
                    "completed" | "failed" => status,
                    _ => "cancelled",
                };
                notice["notification"]["outcome"] = json!(outcome);
                notice["notification"]["summary"] = json!(format!(
                    "Launched thread {} {outcome}.",
                    required(&request, "threadId")?
                ));
                return tokio::task::spawn_blocking(move || {
                    crate::provider::launch_notice(app, &source, &notice)
                })
                .await?;
            }
            Ok(())
        })
        .await;
    });
}

async fn write(s: &Scope<'_>, name: &str, mut args: Value) -> Result<Value> {
    s.check()?;
    let launch = name == "t3_thread_launch";
    ensure!(s.orchestrator, "Thread restricted");
    if !s.full {
        ensure!(
            s.project_id(&args) == s.project()
                && args["scratch"] != true
                && args
                    .get("workspaceStrategy")
                    .is_none_or(|v| v["type"] == "root"),
            "Project restricted"
        );
        if !launch {
            s.read(s.target(&args))?;
        }
    }
    if launch {
        if args["scratch"] == true {
            ensure!(args.get("projectId").is_none(), "Select project or scratch");
            args["projectId"] =
                crate::project::managed::ensure_scratch(&s.app)?["projectId"].clone();
        }
        args.as_object_mut().unwrap().remove("scratch");
        for k in [
            "projectId",
            "modelSelection",
            "runtimeMode",
            "interactionMode",
        ] {
            if args[k].is_null() || args[k] == "inherit" {
                args[k] = s.thread[k].clone();
            }
        }
    } else {
        let tid = s.target(&args).to_owned();
        ensure!(
            tid != s.run.thread || name == "t3_thread_send_attachments",
            "Use send_to_user for this turn"
        );
        args["threadId"] = json!(tid);
        if name == "t3_thread_send_attachments" {
            args["mode"] = json!("queue");
        }
    }
    let caller = tools::Caller::for_turn(s.run.session, &s.thread, &s.run.id)?;
    let tool = if name == "t3_thread_send_attachments" {
        "t3_thread_send"
    } else {
        name
    };
    let result = tools::write(s.app.clone(), caller, tool, &args).await?;
    if launch && args["notifyOnCompletion"] == true {
        notify(s, &result, None);
    }
    Ok(result)
}
async fn batch(s: &Scope<'_>, p: &Value) -> Result<Value> {
    ensure!(s.orchestrator, "Thread restricted");
    let requests = items(&p["threads"]);
    ensure!((1..=20).contains(&requests.len()), "Invalid batch");
    let mut results = Vec::new();
    for (index, row) in requests.iter().enumerate() {
        let target = &row["target"];
        let mut args = pick(
            row,
            &[
                "runtimeMode",
                "interactionMode",
                "workspaceStrategy",
                "title",
            ],
        );
        let mut model = s.thread["modelSelection"].clone();
        if let Some(instance) = target
            .get("providerInstanceId")
            .or_else(|| target.get("driverKind"))
            && *instance != model["instanceId"]
        {
            model = json!({"instanceId":instance,"model":"default"});
        }
        if let Some(m) = target.get("model")
            && *m != model["model"]
        {
            model.as_object_mut().unwrap().remove("options");
            model["model"] = m.clone();
        }
        if let Some(o) = target.get("options") {
            model["options"] = o.clone();
        }
        args["modelSelection"] = model;
        if let Some(prompt) = row.get("prompt") {
            args["message"] = prompt.clone()
        }
        if args["title"].is_null() {
            args["title"] = json!(
                row["prompt"]
                    .as_str()
                    .unwrap_or("New thread")
                    .chars()
                    .take(80)
                    .collect::<String>()
            )
        }
        if let Some(project) = target.get("projectId") {
            args["projectId"] = project.clone()
        }
        if let Some(key) = p["clientRequestId"].as_str() {
            args["clientRequestId"] = json!(format!("{key}-{index}"))
        }
        let result = if let Some(env) = target["environmentId"].as_str()
            && s.app.config["environment"]["environmentId"] != env
        {
            s.admin()?;
            match s.app.peers.linked_peer(env).await {
                Ok(mut peer) => peer
                    .call(&s.app, "t3_thread_launch", args)
                    .await
                    .map(|v| linked("t3_thread_launch", env, v)),
                Err(e) => Err(e),
            }
        } else {
            write(s, "t3_thread_launch", args).await.map(|v| {
                linked(
                    "t3_thread_launch",
                    s.app.config["environment"]["environmentId"]
                        .as_str()
                        .unwrap_or("local"),
                    v,
                )
            })
        };
        results.push(
            result.unwrap_or_else(|_| json!({"index":index,"error":"Thread launch refused"})),
        );
    }
    Ok(json!({"threads":results}))
}
pub(super) async fn call(s: &Scope<'_>, name: &str, p: &Value) -> Result<Value> {
    let tid = s.target(p);
    let session = s.run.session;
    match name {
        "t3_thread_list" => {
            ensure!(
                s.orchestrator
                    && (s.full || (p["allProjects"] != true && s.project_id(p) == s.project())),
                "Project restricted"
            );
            let mut query = p.clone();
            if query["allProjects"] != true {
                query["projectId"] = json!(s.project_id(p))
            }
            let mut result = tools::list(&s.app, session, &query)?;
            result["currentThreadId"] = json!(s.run.thread);
            Ok(result)
        }
        "t3_thread_read" => {
            s.read(tid)?;
            let mut result = tools::read(&s.app, p)?;
            if p["view"] == "activity" {
                let db = s.app.store.connection()?;
                let mut query=db.prepare("SELECT payload_json FROM orchestration_v2_projection_subagents WHERE thread_id=?1 ORDER BY started_at DESC LIMIT 100")?;
                let mut rows = query.query([tid])?;
                let mut agents = Vec::new();
                while let Some(row) = rows.next()? {
                    let t: Value = serde_json::from_str(row.get_ref(0)?.as_str()?)?;
                    let mut row = pick(
                        &t,
                        &[
                            "runId",
                            "origin",
                            "driver",
                            "title",
                            "status",
                            "childThreadId",
                        ],
                    );
                    row["subagentId"] = t["id"].clone();
                    row["workflow"] = json!(t["workflow"].is_object());
                    agents.push(row);
                }
                result["subagents"] = json!(agents);
            }
            Ok(result)
        }
        "t3_thread_wait" => {
            s.read(tid)?;
            ensure!(tid != s.run.thread, "Cannot wait on self");
            tools::wait(&s.app, p).await
        }
        "t3_thread_send"
        | "t3_thread_send_attachments"
        | "t3_thread_launch"
        | "t3_thread_interrupt" => write(s, name, p.clone()).await,
        "t3_thread_import" => {
            s.admin()?;
            let app = s.app.clone();
            let args = p.clone();
            tokio::task::spawn_blocking(move || {
                peers::handoff::import_chat(&app, args, session, "full-access".into())
            })
            .await?
        }
        "create_threads" => batch(s, p).await,
        "t3_thread_search" => {
            s.admin()?;
            let mut input = json!({"query":required(p,"query")?,"limit":p["limit"].as_u64().unwrap_or(20).clamp(1,50)});
            if let Some(project) = p.get("projectId") {
                input["projectIds"] = json!([project]);
            }
            s.rpc("orchestration.searchThreads", input).await
        }
        "t3_queue" => queue(s, p).await,
        "t3_pending_request" => pending(s, p).await,
        "t3_background_wait" => background(s, p),
        "t3_thread_transfer" => {
            if p["action"] == "status" {
                return Ok(json!({"contextTransfers":s.projection(tid)?["contextTransfers"]}));
            }
            let fork = p["action"] == "fork";
            let thread = s.read(tid)?;
            let target = if fork {
                id()
            } else {
                p["targetThreadId"]
                    .as_str()
                    .or_else(|| thread["lineage"]["parentThreadId"].as_str())
                    .context("Missing target")?
                    .to_owned()
            };
            if !fork {
                ensure!(
                    peers::handoff::writable(&s.read(&target)?),
                    "Read-only target"
                );
            }
            let mut point = p
                .get("sourcePoint")
                .cloned()
                .unwrap_or(json!({"type":"latest_stable"}));
            if point["type"] == "latest_stable" {
                let last:String=s.app.store.connection()?.query_row("SELECT run_id FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND status='completed' ORDER BY ordinal DESC LIMIT 1",[tid],|r|r.get(0))?;
                point = json!({"type":"run","runId":last});
            }
            let mut input = json!({"sourceThreadId":tid,"targetThreadId":target,"sourcePoint":point,"createdBy":"agent","creationSource":"mcp"});
            if fork {
                input["title"] = p.get("title").unwrap_or(&thread["title"]).clone();
            }
            s.command(
                if fork {
                    "thread.fork"
                } else {
                    "thread.merge_back"
                },
                tid,
                input,
            )
            .await?;
            Ok(json!({"sourceThreadId":tid,"targetThreadId":target}))
        }
        "t3_thread_force_stop" | "t3_workflow_stop" => {
            s.admin()?;
            ensure!(
                tid != s.run.thread || name == "t3_workflow_stop",
                "Cannot stop self"
            );
            s.rpc(
                if name == "t3_workflow_stop" {
                    "orchestration.stopWorkflow"
                } else {
                    "orchestration.forceStopThread"
                },
                pick(p, &["threadId", "runId", "subagentId"]),
            )
            .await
        }
        "t3_thread_group" => {
            let t = s.read(tid)?;
            let group = if p["action"] == "group" {
                p.get("group").context("Missing group")?
            } else {
                &Value::Null
            };
            s.command(
                "thread.group.set",
                tid,
                json!({"expectedGroup":t["group"],"group":group}),
            )
            .await
        }
        "t3_thread_update" => {
            let update = if p["action"] == "rename" {
                json!({"title":required(p,"title")?})
            } else {
                json!({"regenerateTitle":true})
            };
            s.command("thread.metadata.update", tid, update).await
        }
        "t3_thread_configure" => {
            let t = s.read(tid)?;
            if let Some(model) = p.get("modelSelection") {
                let kind = if model["instanceId"] == t["providerInstanceId"] {
                    "thread.model-selection.set"
                } else {
                    "provider.switch"
                };
                s.command(kind, tid, json!({"modelSelection":model}))
                    .await?;
            }
            Ok(pick(
                &s.read(tid)?,
                &[
                    "id",
                    "projectId",
                    "modelSelection",
                    "runtimeMode",
                    "interactionMode",
                ],
            ))
        }
        "t3_thread_organize" => {
            let action = required(p, "action")?;
            if action == "settle" && tid == s.run.thread {
                return defer(s, Deferred::Settle);
            }
            let data = match action {
                "snooze" => {
                    json!({"snoozedUntil":p["snoozedUntil"].as_str().unwrap_or("9999-12-31T23:59:59.000Z")})
                }
                "unsnooze" | "unsettle" => json!({"reason":"user"}),
                _ => json!({}),
            };
            if action == "unsettle" && tid == s.run.thread {
                s.admin()?;
                s.app
                    .requests
                    .as_ref()
                    .unwrap()
                    .1
                    .lock()
                    .unwrap()
                    .remove(&s.run.id);
            }
            s.command(&format!("thread.{}", action.replace('_', "-")), tid, data)
                .await
        }
        _ => anyhow::bail!("Unknown thread tool"),
    }
}
