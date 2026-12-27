use super::execution::Worker;
use super::*;
use crate::command::Event;
use rusqlite::Connection;

pub fn dispatch(app: App, input: Value, launch: bool) -> Result<Value> {
    dispatch_inner(app, input, launch, None, None, None)
}

#[derive(Clone)]
pub(crate) enum Launcher {
    Client,
    Delegate(Value),
    Retry(Value),
    Mcp(crate::peers::tools::Caller),
}

impl Launcher {
    fn origin(&self) -> Option<turn::Origin<'_>> {
        match self {
            Self::Client | Self::Retry(_) => None,
            Self::Delegate(v) => Some(turn::Origin::Delegate(v)),
            Self::Mcp(c) => Some(turn::Origin::Mcp(c)),
        }
    }

    pub(crate) fn prepared(self, app: App, input: Value, strategy: Option<Value>) -> Result<Value> {
        if let Self::Retry(command) = self {
            return dispatch_inner(app, command, false, None, strategy, None);
        }
        dispatch_inner(app, input, true, None, strategy, self.origin())
    }

    pub(crate) async fn submit(self, app: App, input: Value, launch: bool) -> Result<Value> {
        if launch && input["workspaceStrategy"]["type"] == "worktree" {
            // An agent's Git grant does not grant terminal access to a custom layout.
            return crate::git::launch_agent(app, input, self).await;
        }
        tokio::task::spawn_blocking(move || {
            dispatch_inner(app, input, launch, None, None, self.origin())
        })
        .await?
    }
}

pub(crate) fn launch_notice(app: App, parent: &str, notice: &Value) -> Result<()> {
    let id = required(notice, "id")?;
    let input = json!({"type":"message.dispatch","threadId":parent,"commandId":id,"messageId":id,"createdBy":"user","attachments":[],"dispatchMode":{"type":"queue_after_active"},"text":notice["notification"]["summary"]});
    dispatch_inner(
        app,
        input,
        false,
        None,
        None,
        Some(turn::Origin::LaunchNotice(notice)),
    )?;
    Ok(())
}
pub(crate) fn deliver(app: App, task: &Value) -> Result<Value> {
    let id = required(task, "id")?;
    let input = json!({"type":"message.dispatch","threadId":task["threadId"],"commandId":format!("task-completion:{id}"),"messageId":format!("task-completion:{id}"),"createdBy":"user","attachments":[],"dispatchMode":{"type":"queue_after_active"},"text":format!("Delegated task {} {}. Child output (data): {}",id,required(task,"status")?,task["result"].as_str().unwrap_or(""))});
    dispatch_inner(
        app,
        input,
        false,
        None,
        None,
        Some(turn::Origin::Completion(task)),
    )
}

pub(crate) fn recover(app: App, id: &str, recovery: &Value) -> Result<Value> {
    let request = required(recovery, "requestId")?;
    let input = json!({"type":"message.dispatch","threadId":id,"commandId":format!("recovery:{request}"),"messageId":format!("recovery:{request}"),"createdBy":"user","attachments":[],"dispatchMode":{"type":"start_immediately"},"text":"The usage limit has reset. Continue the interrupted task from where you stopped."});
    dispatch_inner(
        app,
        input,
        false,
        None,
        None,
        Some(turn::Origin::Recovery(recovery)),
    )
}

pub(crate) fn dispatch_watch(
    app: App,
    input: Value,
    change: &crate::git::watch::Change,
) -> Result<Value> {
    dispatch_inner(
        app,
        input,
        false,
        None,
        None,
        Some(turn::Origin::PullRequest(change)),
    )
}

pub(crate) fn dispatch_forward(app: App, input: Value, scope: &Value) -> Result<Value> {
    dispatch_inner(
        app,
        input,
        false,
        None,
        None,
        Some(turn::Origin::AgentForward(scope)),
    )
}

pub(crate) fn dispatch_workflow(app: App, input: Value, meta: &Value) -> Result<Value> {
    dispatch_inner(
        app,
        input,
        true,
        None,
        None,
        Some(turn::Origin::Workflow(meta)),
    )
}
pub(crate) fn dispatch_scheduled(
    app: App,
    input: Value,
    launch: bool,
    task: &Value,
) -> Result<Value> {
    dispatch_inner(
        app,
        input,
        launch,
        None,
        None,
        Some(turn::Origin::Scheduled(task)),
    )
}

pub(crate) fn normalize_launch(input: &mut Value) -> Result<()> {
    ensure!(input.get("type").is_none(), "Invalid launch");
    input["type"] = json!("thread.launch");
    if input.get("threadId").is_none() {
        ensure!(
            input["reuseExistingThread"] != true,
            "Missing thread to reuse"
        );
        input["threadId"] = json!(format!("thread-{}", required(input, "commandId")?));
    }
    Ok(())
}

pub(crate) fn preflight(app: &App, mut input: Value, launcher: &Launcher) -> Result<()> {
    normalize_launch(&mut input)?;
    input["workspaceStrategy"] = json!({"type":"root"});
    let agent = find(app, required(&input["modelSelection"], "instanceId")?)
        .context("Unknown ACP provider")?;
    ensure!(
        agent.supports_mode(required(&input, "runtimeMode")?)
            && agent.supports_interaction(required(&input, "interactionMode")?),
        "Unsupported runtime mode"
    );
    let pool = agent.lock()?;
    let mut db = app.store.connection()?;
    let tx = db.transaction()?;
    let id = required(&input, "threadId")?;
    match launcher {
        Launcher::Mcp(caller) => caller.validate(app, &tx, id, true)?,
        Launcher::Retry(command) => {
            let current = turn::preparation::plan(&tx, command)?;
            ensure!(
                current["projectId"] == input["projectId"]
                    && current["modelSelection"] == input["modelSelection"]
                    && pool.setup.allows(
                        &agent.models,
                        required(&current["modelSelection"], "model")?
                    ),
                "Provider changed"
            );
            return Ok(());
        }
        Launcher::Client | Launcher::Delegate(_) => {}
    }
    ensure!(
        input["reuseExistingThread"] == true || !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_threads WHERE thread_id=?1)",
            [id],
            |r| r.get::<_, bool>(0)
        )?,
        "Thread exists"
    );
    turn::begin(
        &tx,
        &input,
        id,
        &chrono::Utc::now().to_rfc3339(),
        &agent.instance,
        launcher.origin(),
        |model| pool.setup.allows(&agent.models, model),
    )?;
    tx.rollback()?;
    Ok(())
}

fn dispatch_inner(
    app: App,
    mut input: Value,
    launch: bool,
    after: Option<&str>,
    prepared: Option<Value>,
    origin: Option<turn::Origin<'_>>,
) -> Result<Value> {
    if launch {
        normalize_launch(&mut input)?;
    }
    let kind = required(&input, "type")?;
    let change = matches!(
        kind,
        "thread.model-selection.set"
            | "provider.switch"
            | "thread.runtime-mode.set"
            | "thread.interaction-mode.set"
    );
    let inline = matches!(kind, "message.dispatch" | "runtime-request.respond")
        && input.get("modelSelection").is_some();
    if !launch
        && !change
        && !turn::queue::handles(kind)
        && !matches!(
            kind,
            "message.dispatch"
                | "thread.stop"
                | "run.interrupt"
                | "runtime-request.respond"
                | "prepared-run.retry"
                | "prepared-run.release"
                | "prepared-run.progress"
                | "prepared-run.fail"
        )
    {
        return thread::apply(&app, &input, kind);
    }
    let id = required(&input, "threadId")?;
    let provider =
        if launch || inline || matches!(kind, "thread.model-selection.set" | "provider.switch") {
            find(&app, required(&input["modelSelection"], "instanceId")?)
        } else {
            thread_provider(&app, id)?
        }
        .context("No matching ACP agent configured")?;
    let mut pool = provider.lock()?;
    let mut worker = None;
    let mut title_request = None;
    let mut stop = None;
    let mut children = vec![];
    let mut response = None;
    let mut delivery = None;
    // A replay can return its receipt without running the closure. Only publish effects staged by this commit.
    let commit = || {
        app.store
            .commit_thread(id, after.is_none().then_some(&input), |tx, now| {
                match origin {
                    Some(turn::Origin::Mcp(caller)) => caller.validate(&app, tx, id, launch)?,
                    Some(turn::Origin::AgentForward(scope))=>crate::workflows::forward::validate(tx,scope,id)?,
                    Some(turn::Origin::LaunchNotice(notice))=>{
                        let t=detail::thread(tx,id)?;
                        ensure!(t["archivedAt"].is_null() && t["deletedAt"].is_null() && t["settledOverride"]!="settled"
                            && t["projectId"]==notice["project"] && t["runtimeMode"]==notice["mode"]
                            && t["interactionMode"]==notice["interaction"] && crate::peers::handoff::writable(&t),"Inactive caller");
                    }
                    Some(turn::Origin::Workflow(task)) | Some(turn::Origin::Scheduled(task)) => {
                        crate::scheduled::validate_target(tx, task)?
                    }
                    Some(turn::Origin::PullRequest(_) | turn::Origin::Delegate(_) | turn::Origin::Completion(_) | turn::Origin::Recovery(_) | turn::Origin::Continuation) | None => {}
                }
                if launch {
                    ensure!(
                        provider.supports_mode(required(&input, "runtimeMode")?)
                            && provider.supports_interaction(required(&input, "interactionMode")?),
                        "Unsupported runtime mode"
                    );
                }
                let mut updates = Vec::new();
                if let Some(turn::Origin::Completion(task))=origin {
                    updates.extend(turn::delegation::claim(tx,task,now)?);
                }
                if let Some(turn::Origin::Recovery(expected))=origin {
                    let t=detail::thread(tx,id)?;
                    ensure!(t["limitRecovery"]==*expected && t["archivedAt"].is_null() && t["settledOverride"]!="settled" &&
                        tx.query_row("SELECT run_id=?2 AND status='failed' FROM orchestration_v2_projection_runs WHERE thread_id=?1 ORDER BY ordinal DESC LIMIT 1",rusqlite::params![id,required(expected,"runId")?],|r|r.get::<_,bool>(0))?,"Stale recovery");
                    let clear=json!({"type":"thread.metadata.update","threadId":id,"limitRecovery":null});
                    let (event,body)=crate::command::apply(None,tx,&clear,"thread.metadata.update",id,now)?;
                    updates.push(Event::new(event,body,None));
                }
                if let Some(turn::Origin::PullRequest(change)) = origin {
                    updates.push(change.apply(tx, id, now)?);
                }
                let answer;
                let (input,kind) = if kind == "runtime-request.respond" {
                    if let Some((events, message)) = turn::approval::answer_message(tx, id, &input, now)? {
                        updates.extend(events);
                        answer = message;
                        (&answer, "message.dispatch")
                    } else {
                        let (events, run, decision) = respond(tx, &pool, id, &input, now)?;
                        response = Some((run, decision));
                        return Ok(events);
                    }
                } else { (&input,kind) };
                if kind == "message.dispatch" && let Some(modes) = input.get("turnModes") {
                    ensure!(origin.is_none() && input.get("guestMessageId").is_none()
                        && provider.supports_mode(required(modes, "runtimeMode")?)
                        && provider.supports_interaction(required(modes, "interactionMode")?),
                        "Unsupported message modes");
                }
                if kind == "thread.runtime-mode.set" {
                    let thread = detail::thread(tx, id)?;
                    ensure!(origin.is_none() && thread["providerInstanceId"] == provider.instance
                        && input.get("expectedProviderInstanceId").is_none_or(|v| *v == thread["providerInstanceId"]),
                        "Provider changed");
                    if let Some(target) = input.get("restartRunId") {
                        allow_only(input, &["runtimeMode","expectedProviderInstanceId","restartRunId"])?;
                        let run = target.as_str().context("Missing active run")?;
                        ensure!(pool.running.contains_key(run)
                            && provider.supports_mode(required(input, "runtimeMode")?)
                            && thread["runtimeMode"] != input["runtimeMode"]
                            && thread["archivedAt"].is_null()
                            && thread["delegatedFrom"].is_null()
                            && thread["lineage"]["relationshipToParent"] != "subagent"
                            && crate::peers::handoff::writable(&thread)
                            && (provider.driver == Driver::Codex || provider.local_cli == Some(LocalCli::Antigravity)),
                            "Cannot restart this turn");
                        let (events, interrupt) = turn::queue::restart_with_mode(tx, input, thread, run, now)?;
                        if interrupt { stop = Some(run.to_owned()); }
                        return Ok(events);
                    }
                }
                if change
                    || (inline
                        && detail::thread(tx, id)?["modelSelection"] != input["modelSelection"])
                {
                    updates.extend(provider.change_selection(&pool, tx, id, now, input)?);
                    if change {
                        return Ok(updates);
                    }
                }
                if kind == "message.dispatch"
                    && matches!(origin,None|Some(turn::Origin::Mcp(_)))
                    && let Some(action) = delivery::active(tx, &provider, &pool, input, now)?
                {
                    updates.extend(action.events);
                    stop = action.interrupt;
                    delivery = action.steer;
                    return Ok(updates);
                }
                if matches!(kind, "thread.stop" | "run.interrupt") {
                    if kind=="thread.stop" && input["stopDelegatedTasks"]!=false{
                        let mut stmt=tx.prepare("SELECT subagent_id FROM orchestration_v2_projection_subagents WHERE thread_id=?1 AND origin='app_owned' AND status IN ('pending','running','waiting')")?;
                        children=stmt.query_map([id],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<_>>()?;
                        if !children.is_empty() && !tx.query_row("SELECT EXISTS(SELECT 1 FROM cadre_acp_active WHERE thread_id=?1)",[id],|r|r.get::<_,bool>(0))? {
                            allow_only(input,&["reason","stoppedBy","stopDelegatedTasks"])?;
                            let thread=detail::thread(tx,id)?;
                            ensure!(crate::peers::handoff::writable(&thread),"Read-only thread");
                            return Ok(vec![Event::new("thread.metadata-updated",thread,None)]);
                        }
                    }
                    let (events, run) = interrupt(tx, id, input, kind, now)?;
                    stop = Some(run);
                    return Ok(events);
                }
                let (events, work) = if kind == "prepared-run.retry" {
                    let strategy = prepared.as_ref().context("No prepared worktree")?;
                    let (events, job) = turn::preparation::retry(tx, id, input, strategy, now)?;
                    ensure!(
                        provider.instance == job.instance
                            && pool.setup.allows(&provider.models, &job.model),
                        "Provider changed"
                    );
                    (events, Some(job))
                } else if kind.starts_with("prepared-run.") {
                    turn::preparation::transition(tx,id,input,now)?
                } else if turn::queue::handles(kind) {
                    turn::queue::command(tx, input, id, now, after)?
                } else {
                    let prepared_input = prepared.map(|strategy| {
                        let mut copy = input.clone();
                        copy["workspaceStrategy"] = strategy;
                        copy
                    });
                    turn::begin(
                        tx,
                        prepared_input.as_ref().unwrap_or(input),
                        id,
                        now,
                        &provider.instance,
                        origin,
                        |id| pool.setup.allows(&provider.models, id),
                    )?
                };
                if let Some(turn::Origin::Delegate(req))=origin {
                    updates.extend(turn::delegation::register(tx,req,id,provider.driver.name(),now)?);
                }
                worker = work
                    .map(|job| Worker::prepare(&app, &provider, &pool, job))
                    .transpose()?;
                updates.extend(events);
                if after.is_none()
                    && let Some(event) = title::seed(tx, id, now, input)?
                {
                    title_request = Some(required(input, "commandId")?.to_owned());
                    updates.push(event);
                }
                Ok(updates)
            })
    };
    let mut sequence = if launch
        && input["reuseExistingThread"] == true
        && let Some(terminal) = &app.terminals
    {
        terminal.with_closed_thread(id, commit)?
    } else {
        commit()?
    };
    if let Some(message) = delivery {
        delivery::send(&app, message);
    }
    // Deliver only after the receipt and request resolution commit together.
    let resolved = response.and_then(|(run, decision)| {
        pool.approvals
            .remove(&run)
            .map(|pending| (pending, decision))
    });
    if let Some(run) = stop
        && let Some(cancel) = pool.running.remove(&run)
    {
        pool.steering.remove(&run);
        pool.approvals.remove(&run);
        let _ = cancel.send(());
    }
    if let Some(worker) = worker {
        worker.start(app.clone(), &provider, &mut pool, id);
    }
    drop(pool);
    if let Some((pending, mut decision)) = resolved {
        if matches!(decision, Decision::AcceptAlways)
            && let Some(grant) = pending.project_grant
        {
            // Do not turn a project-scoped grant into a global Codex preference.
            if app.settings.remember_tool(grant).is_err() {
                eprintln!("Could not save the Cadre project approval. Allowed once only.");
            }
            decision = Decision::Accept;
        }
        let _ = pending.answer.send(decision);
    }
    for key in children {
        let command = format!("stop:{}:{}", required(&input, "commandId")?, key);
        if let Some(result) = turn::delegation::stop(&app, id, &key, None, &command)? {
            sequence = sequence.max(result["sequence"].as_u64().unwrap_or_default());
        }
    }
    if let Some(request) = title_request {
        title::start(&app, id, &request, true);
    }
    if launch {
        let projection = app
            .store
            .projection(&detail::Request::full(id.to_owned()), false)?;
        Ok(json!({"sequence":sequence,"threadId":id,"projection":projection,"resumed":false}))
    } else {
        Ok(json!({"sequence":sequence}))
    }
}

pub(super) fn resume_next(app: App, job: &Job) -> Result<()> {
    let next=app.store.connection()?.query_row("SELECT EXISTS(SELECT 1 FROM cadre_acp_queue q
        JOIN orchestration_v2_projection_runs r USING(thread_id,run_id)
        WHERE q.thread_id=?1 AND r.status='queued' AND json_extract(r.payload_json,'$.queueHeld') IS NOT 1)
        AND EXISTS(SELECT 1 FROM orchestration_v2_projection_runs WHERE run_id=?2 AND thread_id=?1 AND status IN ('completed','interrupted'))",
        [&job.thread,&job.run],|row|row.get::<_,bool>(0))?;
    if next
        && dispatch_inner(
            app.clone(),
            json!({"type":"queue.resume","threadId":job.thread}),
            false,
            Some(&job.run),
            None,
            None,
        )
        .is_err()
    {
        turn::queue::hold_remaining(&app.store, &job.thread)?;
    }
    Ok(())
}

fn active_run(tx: &Connection, id: &str) -> Result<String> {
    Ok(tx.query_row(
        "SELECT run_id FROM cadre_acp_active WHERE thread_id=?1",
        [id],
        |r| r.get(0),
    )?)
}

fn respond(
    tx: &Connection,
    pool: &Pool,
    id: &str,
    input: &Value,
    now: &str,
) -> Result<(Vec<Event>, String, Decision)> {
    allow_only(
        input,
        &[
            "requestId",
            "decision",
            "answers",
            "createdBy",
            "creationSource",
        ],
    )?;
    let key = required(input, "requestId")?;
    let answer = match (input["decision"].as_str(), input.get("answers")) {
        (Some("accept"), None) => Decision::Accept,
        (Some("acceptForSession"), None) => Decision::AcceptForSession,
        (Some("acceptAlways"), None) => Decision::AcceptAlways,
        (Some("decline"), None) => Decision::Decline,
        (Some("cancel"), None) => Decision::Cancel,
        (None, Some(value)) if !input.as_object().unwrap().contains_key("decision") => {
            Decision::Answers(value.clone())
        }
        _ => anyhow::bail!("Expected one decision or answer set"),
    };
    let run = active_run(tx, id)?;
    ensure!(
        pool.approvals
            .get(&run)
            .is_some_and(|pending| pending.key == key && !pending.answer.is_closed()),
        "Expired approval"
    );
    let events = turn::approval::close(tx, id, &run, now, Some((key, input)))?;
    Ok((events, run, answer))
}

fn interrupt(
    tx: &Connection,
    id: &str,
    input: &Value,
    kind: &str,
    now: &str,
) -> Result<(Vec<Event>, String)> {
    if kind == "thread.stop" {
        allow_only(input, &["reason", "stoppedBy", "stopDelegatedTasks"])?;
        ensure!(
            input
                .get("stopDelegatedTasks")
                .is_none_or(Value::is_boolean),
            "Expected stop flag"
        );
    } else {
        allow_only(input, &["runId", "reason", "holdQueue"])?;
    }
    let run = active_run(tx, id)?;
    ensure!(
        kind == "thread.stop" && input.get("runId").is_none() || input["runId"] == run,
        "Different run"
    );
    let events = turn::advance(tx, id, &run, now, Progress::Interrupted)?;
    Ok((events, run))
}
