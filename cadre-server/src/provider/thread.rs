//! Thread commands that do not need to start a provider turn.
use super::*;

// The worker acquires the pool before the database. Keep that order while detaching its old cwd.
pub(crate) fn with_workspace_change<T>(
    app: &App,
    id: &str,
    action: impl FnOnce(Option<(&Provider, &str)>) -> Result<T>,
) -> Result<T> {
    let Some(provider) = thread_provider(app, id)? else {
        return action(None);
    };
    let mut pool = provider.lock()?;
    ensure!(
        pool.idle.get(id).is_none_or(|idle| idle.supports_load),
        "Moving would discard the current ACP session"
    );
    let value = action(Some((&provider, &pool.setup.epoch)))?;
    pool.idle.remove(id);
    Ok(value)
}

pub enum Stop {
    Superseded,
    Stopped(Value),
}
pub fn force_stop(app: &App, input: &Value) -> Result<Stop> {
    let id = required(input, "threadId")?;
    let provider = thread_provider(app, id)?.context("Missing ACP agent")?;
    let mut pool = provider.lock()?;
    let (latest, active, owned) = {
        let db = app.store.connection()?;
        ensure!(
            detail::thread(&db, id)?["providerInstanceId"] == provider.instance,
            "Other provider"
        );
        let latest:Option<String>=db.query_row(
            "SELECT run_id FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND status!='queued'
             ORDER BY ordinal DESC LIMIT 1",[id],|row|row.get(0)).optional()?;
        let active: Option<String> = db
            .query_row(
                "SELECT run_id FROM cadre_acp_active WHERE thread_id=?1",
                [id],
                |row| row.get(0),
            )
            .optional()?;
        let owned: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM cadre_acp_sessions WHERE thread_id=?1)",
            [id],
            |row| row.get(0),
        )?;
        (latest, active, owned)
    };
    // Dispatch, completion and teardown all hold this instance lock while selecting their run.
    let target = active.as_ref().or(latest.as_ref());
    if input.get("runId").is_some() && Some(required(input, "runId")?) != target.map(String::as_str)
    {
        return Ok(Stop::Superseded);
    }
    let run = target.context("No target run")?;
    ensure!(
        owned || pool.workers.contains_key(run),
        "No local ACP session"
    );
    if active.is_some() {
        ensure!(pool.running.contains_key(run), "No active worker");
        app.store.commit_thread(id, None, |db, now| {
            turn::advance(db, id, run, now, Progress::Interrupted)
        })?;
    }
    let mut pending = false;
    if let Some(worker) = pool.workers.get(run)
        && !worker.is_finished()
    {
        worker.abort();
        pending = true;
    }
    pool.steering.remove(run);
    pool.approvals.remove(run);
    pool.running.remove(run);
    pool.idle.remove(id);
    Ok(Stop::Stopped(
        json!({"outcome":if pending{"releasing"}else{"released"},"sharedWithThreadIds":[]}),
    ))
}

pub(super) fn apply(app: &App, input: &Value, kind: &str) -> Result<Value> {
    if kind.starts_with("delegated_task.") || kind == "thread.created.record" {
        return turn::delegation::command(app, input);
    }
    if kind == "thread.metadata.update"
        && (input.get("worktreePath").is_some() || input.get("continuation").is_some())
    {
        let id = required(input, "threadId")?;
        let action = || workspace_metadata(app, id, input);
        return if let Some(manager) = &app.terminals {
            manager.with_closed_thread(id, action)
        } else {
            action()
        };
    }
    if kind == "thread.metadata.update" && input["regenerateTitle"] == true {
        let id = required(input, "threadId")?;
        let request = required(input, "commandId")?;
        let (sequence, changed) = app.store.dispatch_once(input)?;
        if changed {
            title::start(app, id, request, false);
        }
        return Ok(json!({"sequence":sequence}));
    }
    if kind == "queued-message.promote-to-steer" {
        return promote(app, input);
    }
    if kind == "thread.pull-request.watch" {
        ensure!(
            input["watching"] == false || crate::git::watch::enabled(app),
            "GitHub unavailable"
        );
        let sequence = app.store.dispatch(input)?;
        app.pr_refreshes.check_watches.notify_one();
        return Ok(json!({"sequence":sequence}));
    }
    if kind == "checkpoint.rollback" {
        return rollback(app, input);
    }
    if kind == "provider-session.detach" {
        return detach(app, input);
    }
    if kind == "subagent.stop" {
        if let Some(result) = turn::delegation::stop(
            app,
            required(input, "threadId")?,
            required(input, "subagentId")?,
            Some(required(input, "runId")?),
            required(input, "commandId")?,
        )? {
            return Ok(result);
        }
        return claude::stop_subagent(app, input);
    }
    if matches!(
        kind,
        "thread.archive" | "thread.settle" | "thread.auto-settle"
    ) && let Some(manager) = &app.terminals
    {
        let id = required(input, "threadId")?;
        return Ok(json!({"sequence":manager.settle(&app.store,input,id)?}));
    }
    if kind == "thread.delete" {
        let id = required(input, "threadId")?;
        let sequence = if let Some(manager) = &app.terminals {
            manager.delete_thread(&app.store, input, id)?
        } else {
            app.store.dispatch(input)?
        };
        if app.store.connection()?.query_row("SELECT deleted_at IS NOT NULL FROM orchestration_v2_projection_threads WHERE thread_id=?1",[id],|r|r.get::<_,bool>(0))? {
        forget_thread(app,id);
    }
        return Ok(json!({"sequence":sequence}));
    }
    let sequence = app.store.dispatch(input)?;
    if kind == "thread.pull-request.link"
        || kind == "thread.metadata.update"
            && (input.get("branch").is_some() || input.get("linkedPullRequest").is_some())
    {
        app.pr_refreshes.sync_links.notify_one();
    }
    Ok(json!({"sequence":sequence}))
}
fn promote(app: &App, input: &Value) -> Result<Value> {
    let id = required(input, "threadId")?;
    let target = required(input, "targetRunId")?;
    let provider = thread_provider(app, id)?.context("Unknown provider")?;
    let pool = provider.lock()?;
    let mut deliver = None;
    let sequence = app.store.commit_thread(id, Some(input), |db, now| {
        let sender = pool
            .steering
            .get(target)
            .context("Provider does not accept steering now")?;
        let (events, content) = turn::queue::promote(db, id, input, now)?;
        if let Some(content) = content {
            ensure!(
                !pool.approvals.contains_key(target),
                "Answer the pending request first"
            );
            let permit = sender.clone().try_reserve_owned()?;
            deliver = Some((permit, required(input, "queuedRunId")?.to_owned(), content));
        }
        Ok(events)
    })?;
    if let Some((permit, queued, content)) = deliver {
        permit.send((queued, content));
    }
    Ok(json!({"sequence":sequence}))
}

fn rollback(app: &App, input: &Value) -> Result<Value> {
    let id = required(input, "threadId")?;
    let agent = thread_provider(app, id)?;
    let mut pool = agent.as_ref().map(|p| p.lock()).transpose()?;
    let (sequence, changed) = crate::git::checkpoint::rollback(app, id, input)?;
    if changed && let Some(pool) = pool.as_mut() {
        pool.idle.remove(id);
    }
    Ok(json!({"sequence":sequence}))
}

fn detach(app: &App, input: &Value) -> Result<Value> {
    let id = required(input, "threadId")?;
    let agent = thread_provider(app, id)?;
    let mut pool = agent.as_ref().map(|p| p.lock()).transpose()?;
    let mut unload = false;
    let sequence = app.store.commit_thread(id, Some(input), |db, now| {
        let (events, current) = turn::provider_session::detach(db, id, input, now)?;
        if current
            && pool
                .as_ref()
                .and_then(|p| p.idle.get(id))
                .is_some_and(|c| !c.supports_load)
        {
            db.execute("DELETE FROM cadre_acp_sessions WHERE thread_id=?1", [id])?;
            db.execute(
                "INSERT OR IGNORE INTO cadre_portable_threads(thread_id) VALUES(?1)",
                [id],
            )?;
        }
        unload = current;
        Ok(events)
    })?;
    if unload && let Some(pool) = pool.as_mut() {
        pool.idle.remove(id);
    }
    Ok(json!({"sequence":sequence}))
}
pub(crate) fn forget_thread(app: &App, id: &str) {
    for agent in app.providers.iter() {
        if let Ok(mut pool) = agent.lock() {
            pool.idle.remove(id);
        }
    }
    let owner = app.clone();
    let thread = id.to_owned();
    tokio::spawn(async move {
        owner.devices.forget(&thread).await;
    });
}

fn workspace_metadata(app: &App, id: &str, input: &Value) -> Result<Value> {
    let provider = thread_provider(app, id)?;
    let mut pool = provider.as_ref().map(|p| p.lock()).transpose()?;
    let mut worker = None;
    let mut moved = false;
    let mut regenerate = false;
    let sequence=app.store.commit_thread(id,Some(input),|tx,now|{
        let previous=detail::thread(tx,id)?;
        moved=input.get("worktreePath").is_some_and(|v|*v!=previous["worktreePath"]);
        if moved {
            ensure!(pool.as_ref().and_then(|p|p.idle.get(id)).is_none_or(|s|s.supports_load),"Moving would discard the session");
        }
        let agent=provider.as_deref().zip(pool.as_ref().map(|p|p.setup.epoch.as_str()));
        let (kind,thread)=crate::command::apply(agent,tx,input,"thread.metadata.update",id,now)?;
        let mut events=vec![crate::command::Event::new(kind,thread,None)];
        regenerate=input["regenerateTitle"]==true;
        if let Some(follow)=input.get("continuation") {
            let (provider,_)=agent.context("Missing provider")?;
            let pool=pool.as_ref().context("Missing provider pool")?;
            let text=if follow.get("resumeRunId").is_some(){
                ensure!(follow.get("text").is_none() && tx.query_row("SELECT run_id=?2 FROM orchestration_v2_projection_runs WHERE thread_id=?1 ORDER BY ordinal DESC LIMIT 1",rusqlite::params![id,required(follow,"resumeRunId")?],|r|r.get::<_,bool>(0))?,"Invalid continuation");
                "The workspace has moved. Continue remaining work in the new checkout, or confirm the move if finished."
            }else{required(follow,"text")?};
            let next=json!({"type":"message.dispatch","threadId":id,"messageId":required(follow,"messageId")?,"createdBy":"user","text":text,"attachments":[],"dispatchMode":{"type":"queue_after_active"}});
            let (more,job)=turn::begin(tx,&next,id,now,&provider.instance,Some(turn::Origin::Continuation),|m|pool.setup.allows(&provider.models,m))?;
            events.extend(more);
            worker=job.map(|j|execution::Worker::prepare(app,provider,pool,j)).transpose()?;
        }
        Ok(events)
    })?;
    if let (Some(provider), Some(pool)) = (provider.as_ref(), pool.as_mut()) {
        if moved {
            pool.idle.remove(id);
        }
        if let Some(w) = worker {
            w.start(app.clone(), provider, pool, id);
        }
    }
    drop(pool);
    if moved {
        app.pr_refreshes.sync_links.notify_one();
    }
    if regenerate {
        title::start(app, id, required(input, "commandId")?, false);
    }
    Ok(json!({"sequence":sequence}))
}
