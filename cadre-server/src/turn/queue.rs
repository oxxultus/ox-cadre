// Only rows created by this backend may be dispatched. Imported runs remain history.
use super::*;

pub(crate) fn handles(kind: &str) -> bool {
    matches!(
        kind,
        "queued-run.cancel"
            | "queued-run.edit"
            | "queued-run.reorder"
            | "queued-run.start"
            | "queue.resume"
    )
}

pub(crate) fn pending(db: &Connection, id: &str) -> Result<Vec<Value>> {
    let mut stmt = db.prepare(
        "SELECT r.payload_json FROM cadre_acp_queue q JOIN orchestration_v2_projection_runs r
        ON q.thread_id=r.thread_id AND q.run_id=r.run_id WHERE q.thread_id=?1 AND r.status='queued'
        ORDER BY json_extract(r.payload_json,'$.queuePosition'),r.ordinal LIMIT 65",
    )?;
    let rows = stmt.query_map([id], |row| row.get::<_, String>(0))?;
    rows.map(|row| Ok(serde_json::from_str(&row?)?)).collect()
}

pub(super) fn position(db: &Connection, id: &str) -> Result<Option<(usize, bool)>> {
    let waiting = pending(db, id)?;
    ensure!(waiting.len() < 64, "Queue is full");
    let (active, checkpoint) = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM cadre_acp_active WHERE thread_id=?1),
                EXISTS(SELECT 1 FROM cadre_checkpoint_pending WHERE thread_id=?1)",
        [id],
        |r| Ok((r.get::<_, bool>(0)?, r.get::<_, bool>(1)?)),
    )?;
    if waiting.is_empty() && !active && !checkpoint {
        return Ok(None);
    }
    let interrupted = !active
        && checkpoint
        && db.query_row(
            "SELECT status != 'completed' FROM orchestration_v2_projection_runs
         WHERE thread_id=?1 AND status!='queued' ORDER BY ordinal DESC LIMIT 1",
            [id],
            |r| r.get::<_, bool>(0),
        )?;
    Ok(Some((
        waiting.len() + 1,
        interrupted || waiting.iter().any(|r| r["queueHeld"] == true),
    )))
}

fn update(db: &Connection, run: &Value, events: &mut Vec<Event>) -> Result<()> {
    let key = required(run, "id")?;
    ensure!(
        db.execute(
            "UPDATE orchestration_v2_projection_runs SET payload_json=?1,status=?2,completed_at=?3
        WHERE thread_id=?4 AND run_id=?5 AND status='queued'",
            params![
                run.to_string(),
                required(run, "status")?,
                run["completedAt"].as_str(),
                required(run, "threadId")?,
                key
            ]
        )? == 1,
        "Run already started"
    );
    events.push(Event::new("run.updated", run.clone(), Some(key)));
    Ok(())
}

pub(super) fn hold(db: &Connection, id: &str, events: &mut Vec<Event>) -> Result<()> {
    for mut run in pending(db, id)? {
        if run["queueHeld"] != true {
            run["queueHeld"] = json!(true);
            update(db, &run, events)?;
        }
    }
    Ok(())
}

pub(crate) fn hold_remaining(store: &Store, id: &str) -> Result<()> {
    let needed=store.connection()?.query_row("SELECT EXISTS(SELECT 1 FROM cadre_acp_queue q JOIN orchestration_v2_projection_runs r USING(run_id,thread_id)
        WHERE q.thread_id=?1 AND r.status='queued' AND json_extract(r.payload_json,'$.queueHeld') IS NOT 1)",[id],|r|r.get::<_,bool>(0))?;
    if needed {
        store.commit_thread(id, None, |db, _| {
            let mut events = vec![];
            ensure!(
                !db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM cadre_acp_active WHERE thread_id=?1)",
                    [id],
                    |r| r.get::<_, bool>(0)
                )?,
                "Queue already resumed"
            );
            hold(db, id, &mut events)?;
            Ok(events)
        })?;
    }
    Ok(())
}

pub(crate) fn inputs(db: &Connection, id: &str, run: &Value) -> Result<(Value, Value)> {
    let (msg, item): (String, String) = db.query_row(
        "SELECT m.payload_json,i.payload_json FROM orchestration_v2_projection_messages m
         JOIN orchestration_v2_projection_turn_items i USING(thread_id,run_id)
         WHERE m.thread_id=?1 AND m.run_id=?2 AND m.message_id=?3 AND m.role='user'
           AND ((i.type='user_message' AND json_extract(i.payload_json,'$.messageId')=m.message_id)
             OR (i.type='notification' AND json_type(m.payload_json,'$.notification')='object'))",
        params![id, required(run, "id")?, required(run, "userMessageId")?],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok((serde_json::from_str(&msg)?, serde_json::from_str(&item)?))
}

fn index(queue: &[Value], id: &str) -> Result<usize> {
    queue
        .iter()
        .position(|r| r["id"] == id)
        .context("Unknown queued run")
}

pub(crate) fn command(
    db: &Connection,
    input: &Value,
    id: &str,
    now: &str,
    after: Option<&str>,
) -> Result<(Vec<Event>, Option<Job>)> {
    let kind = required(input, "type")?;
    let mut queue = pending(db, id)?;
    ensure!(!queue.is_empty(), "No queued work");
    let mut thread = detail::thread(db, id)?;
    let mut events = vec![];
    let mut job = None;
    let resume = kind == "queue.resume";
    // Both clients release held messages immediately after dispatching the continuation.
    // Only its worker may start the next run, after the continuation has finished.
    if resume && after.is_none() && db.query_row(
        "SELECT EXISTS(SELECT 1 FROM cadre_acp_active JOIN orchestration_v2_projection_runs r USING(thread_id,run_id)
         WHERE thread_id=?1 AND json_type(r.payload_json,'$.manualContinuationOfRunId')='text')",
        [id], |row| row.get::<_,bool>(0))? {
        command::allow_only(input, &[])?;
        for mut queued in queue {
            if queued["queueHeld"] == true {
                queued["queueHeld"] = json!(false);
                update(db, &queued, &mut events)?;
            }
        }
        return Ok((events,None));
    }
    let start = resume || kind == "queued-run.start";
    let pos = if resume {
        0
    } else {
        index(&queue, required(input, "runId")?)?
    };
    let mut run = queue.remove(pos);
    ensure!(run["steerWhenReadyRunId"].is_null(), "Steering in progress");
    let key = required(&run, "id")?.to_owned();
    if kind == "queued-run.reorder" {
        command::allow_only(input, &["runId", "beforeRunId"])?;
        let before = match input.get("beforeRunId") {
            Some(Value::Null) => queue.len(),
            Some(Value::String(s)) if s == &key => pos,
            Some(Value::String(s)) => index(&queue, s)?,
            _ => bail!("Missing position"),
        };
        if before == pos {
            events.push(Event::new("run.updated", run.clone(), Some(&key)));
        }
        queue.insert(before, run);
    } else {
        let (mut msg, mut item) = inputs(db, id, &run)?;
        if kind == "queued-run.edit" {
            ensure!(
                item["type"] == "user_message",
                "Cannot edit an automatic notification"
            );
            command::allow_only(
                input,
                &["runId", "text", "attachments", "modelSelection", "context"],
            )?;
            ensure!(
                input
                    .get("modelSelection")
                    .is_none_or(|v| *v == run["modelSelection"]),
                "Changing models is unavailable"
            );
            if let Some(files) = input.get("attachments") {
                msg["attachments"] = json!(crate::assets::claim(db, files)?);
                item["attachments"] = msg["attachments"].clone();
            }
            ensure!(
                input["text"].as_str().is_some_and(|s| s.len() <= 64 * 1024
                    && (!s.trim().is_empty()
                        || msg["attachments"].as_array().is_some_and(|f| !f.is_empty()))),
                "Invalid prompt"
            );
            context::bind(input, &mut msg, &mut item)?;
            item["text"] = input["text"].clone();
            msg["text"] = input["text"].clone();
        } else {
            if start {
                if resume {
                    command::allow_only(input, &[])?;
                } else {
                    command::allow_only(input, &["runId"])?;
                }
                if let Some(previous) = after {
                    ensure!(run["queueHeld"]!=true && db.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2 AND status IN ('completed','interrupted'))",
                        [id,previous],|r|r.get::<_,bool>(0))?,"Queue paused");
                }
                ensure!(
                    thread["archivedAt"].is_null()
                        && cadre_provider_core::RuntimeMode::parse(required(
                            &thread,
                            "runtimeMode"
                        )?)
                        .is_ok()
                        && matches!(thread["interactionMode"].as_str(), Some("default" | "plan"))
                        && run["providerInstanceId"] == thread["providerInstanceId"]
                        && run["modelSelection"] == thread["modelSelection"],
                    "Thread settings changed"
                );
                ensure!(!db.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs
                        WHERE thread_id=?1 AND status NOT IN ('queued','completed','failed','cancelled','interrupted','rolled_back'))
                        OR EXISTS(SELECT 1 FROM cadre_checkpoint_pending WHERE thread_id=?1)
                        OR EXISTS(SELECT 1 FROM orchestration_v2_projection_runtime_requests WHERE thread_id=?1 AND status='pending'
        AND json_extract(payload_json,'$.responseCapability.type') IS NOT 'message')",
                        [id], |r|r.get::<_,bool>(0))?,"Thread is busy");
                if let Some(requested) = run.as_object_mut().unwrap().remove("queuedModes") {
                    apply_modes(db, &mut thread, &requested, now, &mut events)?;
                }
                job = Some(prepare_job(
                    db,
                    &thread,
                    &msg,
                    key.clone(),
                    false,
                    run["freshContext"] == true,
                )?);
                activate(db, id, &key)?;
                run["status"] = json!("starting");
                if item["type"] == "user_message" {
                    item["inputIntent"] = json!("turn_start");
                }
                item["status"] = json!("completed");
            } else {
                ensure!(kind == "queued-run.cancel", "Invalid queue action");
                command::allow_only(input, &["runId"])?;
                run["status"] = json!("cancelled");
                run["completedAt"] = json!(now);
                item["status"] = json!("cancelled");
            }
            run["queueHeld"] = json!(false);
            run["queuePosition"] = Value::Null;
            item["completedAt"] = json!(now);
            db.execute(
                "DELETE FROM cadre_acp_queue WHERE thread_id=?1 AND run_id=?2",
                [id, &key],
            )?;
            update(db, &run, &mut events)?;
        }
        item["updatedAt"] = json!(now);
        msg["updatedAt"] = json!(now);
        save_message(db, msg, item, false, None, &mut events)?;
        if kind == "queued-run.edit" {
            touch(db, id, now)?;
            return Ok((events, None));
        }
    }
    let resume = resume && after.is_none();
    for (i, mut queued) in queue.into_iter().enumerate() {
        if queued["queuePosition"] != i + 1 || (resume && queued["queueHeld"] == true) {
            queued["queuePosition"] = json!(i + 1);
            if resume {
                queued["queueHeld"] = json!(false);
            }
            update(db, &queued, &mut events)?;
        }
    }
    if !events.is_empty() {
        touch(db, id, now)?;
    }
    Ok((events, job))
}

pub(crate) fn can_steer(thread: &Value, requested: Option<&Value>) -> bool {
    requested.is_none_or(|modes| {
        modes["interactionMode"] == thread["interactionMode"]
            && (modes["runtimeMode"] == thread["runtimeMode"]
                || thread["runtimeMode"] == "approval-required"
                || modes["runtimeMode"] == "full-access")
    })
}

pub(crate) struct Steer {
    pub text: String,
    pub attachments: Vec<Value>,
}

pub(crate) fn promote(
    db: &Connection,
    id: &str,
    input: &Value,
    now: &str,
) -> Result<(Vec<Event>, Option<Steer>)> {
    command::allow_only(input, &["queuedRunId", "targetRunId", "unattended"])?;
    let target = required(input, "targetRunId")?;
    let queued = required(input, "queuedRunId")?;
    let thread = detail::thread(db, id)?;
    ensure!(
        crate::peers::handoff::writable(&thread) && thread["archivedAt"].is_null(),
        "Inactive thread"
    );
    let active:String=db.query_row("SELECT r.payload_json FROM cadre_acp_active a JOIN orchestration_v2_projection_runs r USING(thread_id,run_id)
        WHERE a.thread_id=?1 AND a.run_id=?2 AND r.status IN ('starting','running')",[id,target],|r|r.get(0))?;
    let active: Value = serde_json::from_str(&active)?;
    let mut queue = pending(db, id)?;
    ensure!(
        queue.iter().all(|r| r["steerWhenReadyRunId"].is_null()),
        "Another steer is in progress"
    );
    let pos = index(&queue, queued)?;
    let mut run = queue.remove(pos);
    ensure!(
        can_steer(&detail::thread(db, id)?, run.get("queuedModes")),
        "Permission change requires a new turn"
    );
    let (message, _) = inputs(db, id, &run)?;
    let attachments = message["attachments"]
        .as_array()
        .context("Missing attachments")?;
    ensure!(
        run["freshContext"] != true
            && run["outputSchema"].is_null()
            && run["modelSelection"] == active["modelSelection"]
            && run["providerInstanceId"] == active["providerInstanceId"]
            && message["createdBy"] == "user"
            && attachments.iter().all(|v| v["type"] == "image"),
        "Cannot steer this message"
    );
    let text = message["text"].as_str().context("Missing text")?;
    if text.trim_start().starts_with(['/', '$']) {
        ensure!(
            input["unattended"] != true && pos > 0,
            "Command must run next"
        );
        let reorder =
            json!({"type":"queued-run.reorder","runId":queued,"beforeRunId":queue[0]["id"]});
        return Ok((command(db, &reorder, id, now, None)?.0, None));
    }
    let content = context::expand(text, &message["context"])?;
    let mut events = vec![];
    run["steerWhenReadyRunId"] = json!(target);
    update(db, &run, &mut events)?;
    Ok((
        events,
        Some(Steer {
            text: content,
            attachments: attachments.clone(),
        }),
    ))
}

// If the process exits between delivery and acknowledgement, leave the input visible
// and held. Automatically replaying it could repeat a tool call.
pub(super) fn clear_steering(
    db: &Connection,
    id: &str,
    target: &str,
    events: &mut Vec<Event>,
) -> Result<()> {
    for mut queued in pending(db, id)? {
        if queued["steerWhenReadyRunId"] == target {
            queued
                .as_object_mut()
                .unwrap()
                .remove("steerWhenReadyRunId");
            queued["queueHeld"] = json!(true);
            update(db, &queued, events)?;
        }
    }
    Ok(())
}

pub(crate) fn steered(
    db: &Connection,
    id: &str,
    target: &str,
    queued: &str,
    now: &str,
    accepted: bool,
) -> Result<Vec<Event>> {
    let mut queue = pending(db, id)?;
    let pos = index(&queue, queued)?;
    let mut run = queue.remove(pos);
    ensure!(
        run["steerWhenReadyRunId"] == target,
        "Steering target changed"
    );
    let mut events = vec![];
    run.as_object_mut().unwrap().remove("steerWhenReadyRunId");
    if !accepted {
        run["queueHeld"] = json!(true);
        update(db, &run, &mut events)?;
        return Ok(events);
    }
    let (mut msg, mut item) = inputs(db, id, &run)?;
    db.execute(
        "DELETE FROM cadre_acp_queue WHERE thread_id=?1 AND run_id=?2",
        [id, queued],
    )?;
    run["status"] = json!("cancelled");
    run["completedAt"] = json!(now);
    run["queueHeld"] = json!(false);
    run["queuePosition"] = Value::Null;
    update(db, &run, &mut events)?;
    for (i, mut rest) in queue.into_iter().enumerate().skip(pos) {
        rest["queuePosition"] = json!(i + 1);
        update(db, &rest, &mut events)?;
    }
    let ordinal = new_item(db, id, target, now)?["ordinal"].clone();
    let key = required(&msg, "id")?;
    ensure!(db.execute("UPDATE orchestration_v2_projection_messages SET run_id=?1 WHERE thread_id=?2 AND run_id=?3 AND message_id=?4",
        [target,id,queued,key])?==1,"Missing queued message");
    ensure!(db.execute("UPDATE orchestration_v2_projection_turn_items SET run_id=?1,ordinal=?5 WHERE thread_id=?2 AND run_id=?3 AND turn_item_id=?4",
        params![target,id,queued,required(&item,"id")?,ordinal.as_u64()])?==1,"Missing queued item");
    for run in [target, queued] {
        db.execute("INSERT OR REPLACE INTO orchestration_v2_projection_turn_item_counts(thread_id,run_key,item_count)
            SELECT ?1,?2,count(*) FROM orchestration_v2_projection_turn_items WHERE thread_id=?1 AND run_id=?2",[id,run])?;
    }
    msg["runId"] = json!(target);
    msg["updatedAt"] = json!(now);
    item["runId"] = json!(target);
    item["ordinal"] = ordinal;
    item["inputIntent"] = json!("steer");
    item["status"] = json!("completed");
    item["completedAt"] = json!(now);
    item["updatedAt"] = json!(now);
    save_message(db, msg, item, false, None, &mut events)?;
    touch(db, id, now)?;
    Ok(events)
}

// A queued message must not undo a later permission downgrade. Older queue
// records have no snapshot, so retain the permissions they had before this pick.
pub(crate) fn limit_permissions(
    db: &Connection,
    thread: &Value,
    selected: &Value,
    events: &mut Vec<Event>,
) -> Result<()> {
    for mut run in pending(db, required(thread, "id")?)? {
        let before = run["queuedModes"].clone();
        if before.is_null() {
            run["queuedModes"] = modes(thread);
        }
        let old = &run["queuedModes"]["runtimeMode"];
        if old != selected && old != "approval-required" && selected != "full-access" {
            run["queuedModes"]["runtimeMode"] = if old == "full-access" {
                selected.clone()
            } else {
                json!("approval-required")
            };
        }
        if before != run["queuedModes"] {
            update(db, &run, events)?;
        }
    }
    Ok(())
}

pub(crate) fn restart_with_mode(
    db: &Connection,
    input: &Value,
    mut thread: Value,
    previous: &str,
    now: &str,
) -> Result<(Vec<Event>, bool)> {
    let id = required(input, "threadId")?;
    let instance = required(&thread, "providerInstanceId")?.to_owned();
    let running: bool = db
        .query_row(
            "SELECT r.status='running' FROM cadre_acp_active a
         JOIN orchestration_v2_projection_runs r USING(thread_id,run_id)
         WHERE a.thread_id=?1 AND a.run_id=?2 AND r.status IN ('starting','running')
          AND json_type(r.payload_json,'$.outputSchema') IS NULL
          AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_runtime_requests
          WHERE thread_id=?1 AND kind='user_input' AND status='pending' AND json_extract(payload_json,'$.responseCapability.type') IS NOT 'message')",
            [id, previous],
            |r| r.get(0),
        )
        .context("Active turn changed")?;
    let requested =
        json!({"runtimeMode":input["runtimeMode"],"interactionMode":thread["interactionMode"]});
    let mut events = Vec::new();
    limit_permissions(db, &thread, &requested["runtimeMode"], &mut events)?;
    if !running {
        // The worker checks the committed mode before it can send the original prompt.
        apply_modes(db, &mut thread, &requested, now, &mut events)?;
        return Ok((events, false));
    }
    let message = format!("mode-change:{}", required(input, "commandId")?);
    // Reuse the restart queue so the previous process and checkpoint finish before
    // the new session opens. Never replay the original user command or grant an old request.
    let continuation = json!({"type":"message.dispatch","threadId":id,"messageId":message,
        "createdBy":"user","text":"Continue where you left off.","attachments":[],
        "dispatchMode":{"type":"queue_after_active"},"turnModes":requested});
    let (created, job) = begin(
        db,
        &continuation,
        id,
        now,
        &instance,
        Some(Origin::Continuation),
        |_| true,
    )?;
    ensure!(job.is_none(), "No active turn");
    let key:String = db.query_row("SELECT run_id FROM orchestration_v2_projection_messages WHERE thread_id=?1 AND message_id=?2",
        [id,&message],|r|r.get(0))?;
    events.extend(created);
    events.extend(restart(db, id, previous, &key, now)?);
    thread = detail::thread(db, id)?;
    apply_modes(db, &mut thread, &requested, now, &mut events)?;
    Ok((events, true))
}

pub(crate) fn restart(
    db: &Connection,
    id: &str,
    previous: &str,
    key: &str,
    now: &str,
) -> Result<Vec<Event>> {
    let mut events = advance(db, id, previous, now, Progress::Interrupted)?;
    let mut queue = pending(db, id)?;
    let pos = index(&queue, key)?;
    let mut next = queue.remove(pos);
    next["queueHeld"] = json!(false);
    next["queuePosition"] = json!(1);
    update(db, &next, &mut events)?;
    for (i, mut other) in queue.into_iter().enumerate() {
        if other["queuePosition"] != i + 2 {
            other["queuePosition"] = json!(i + 2);
            update(db, &other, &mut events)?;
        }
    }
    Ok(events)
}
