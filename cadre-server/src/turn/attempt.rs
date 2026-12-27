//! The clients use the running attempt to distinguish a live provider turn from a queued prompt.
use super::*;
use cadre_provider_core::Usage;

pub(super) fn start(db: &Connection, record: &mut Value, events: &mut Vec<Event>) -> Result<()> {
    let attempt = Uuid::new_v4().to_string();
    let turn = Uuid::new_v4().to_string();
    let root = Uuid::new_v4().to_string();
    record["activeAttemptId"] = json!(attempt);
    record["rootNodeId"] = json!(root);
    let id = required(record, "threadId")?;
    let run = required(record, "id")?;
    let provider = required(record, "providerInstanceId")?;
    let thread = required(record, "providerThreadId")?;
    let started = required(record, "startedAt")?;
    let row = json!({
        "id":attempt,"runId":run,"attemptOrdinal":1,"rootNodeId":root,
        "providerInstanceId":provider,"providerThreadId":thread,"providerTurnId":turn,
        "reason":"initial","status":"running","startedAt":started,"completedAt":null,
        "startedModes":modes(&detail::thread(db, id)?)
    });
    db.execute(
        "INSERT INTO orchestration_v2_projection_run_attempts
        (attempt_id,thread_id,run_id,attempt_ordinal,root_node_id,provider,provider_thread_id,
         provider_turn_id,status,payload_json,provider_instance_id)
        VALUES(?1,?2,?3,1,?4,?5,?6,?7,'running',?8,?5)",
        params![
            attempt,
            id,
            run,
            root,
            provider,
            thread,
            turn,
            row.to_string()
        ],
    )?;
    events.push(Event::new("run-attempt.created", row, Some(run)));
    let ordinal = record["ordinal"].as_i64().context("Missing run ordinal")?;
    let value = json!({
        "id":turn,"providerThreadId":thread,"nodeId":root,"runAttemptId":attempt,
        "nativeTurnRef":null,"ordinal":ordinal,"status":"running","startedAt":started,
        "completedAt":null
    });
    db.execute("INSERT INTO orchestration_v2_projection_provider_turns
        (provider_turn_id,thread_id,provider_thread_id,node_id,run_attempt_id,ordinal,
         status,started_at,completed_at,payload_json) VALUES(?1,?2,?3,?4,?5,?6,'running',?7,NULL,?8)",
        params![turn,id,thread,root,attempt,ordinal,started,value.to_string()])?;
    subagent::node(db, record, None, events)?;
    events.push(Event::new("provider-turn.updated", value, Some(run)));
    Ok(())
}

pub(super) fn finish(db: &Connection, record: &Value, events: &mut Vec<Event>) -> Result<()> {
    // Runs cancelled during startup and those recovered from older servers have no attempt.
    let Some(attempt) = record["activeAttemptId"].as_str() else {
        return Ok(());
    };
    let run = required(record, "id")?;
    let status = required(record, "status")?;
    let completed = required(record, "completedAt")?;
    let (raw, turn): (String, String) = db.query_row(
        "UPDATE orchestration_v2_projection_run_attempts
        SET status=?3,payload_json=json_set(payload_json,'$.status',?3,'$.completedAt',?4)
        WHERE attempt_id=?1 AND run_id=?2 RETURNING payload_json,provider_turn_id",
        [attempt, run, status, completed],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let value:String = db.query_row("UPDATE orchestration_v2_projection_provider_turns
        SET status=?3,completed_at=?4,payload_json=json_set(payload_json,'$.status',?3,'$.completedAt',?4)
        WHERE provider_turn_id=?1 AND run_attempt_id=?2 RETURNING payload_json",
        [turn.as_str(),attempt,status,completed],|r|r.get(0))?;
    events.push(Event::new(
        "provider-turn.updated",
        serde_json::from_str(&value)?,
        Some(run),
    ));
    events.push(Event::new(
        "run-attempt.updated",
        serde_json::from_str(&raw)?,
        Some(run),
    ));
    Ok(())
}

pub(crate) fn usage(db: &Connection, job: &Job, now: &str, usage: &Usage) -> Result<Vec<Event>> {
    let (key, raw): (String, String) = db.query_row(
        "SELECT t.provider_turn_id,t.payload_json FROM orchestration_v2_projection_provider_turns t
         JOIN orchestration_v2_projection_run_attempts a ON a.provider_turn_id=t.provider_turn_id
         WHERE a.thread_id=?1 AND a.run_id=?2 AND t.status='running'",
        [&job.thread, &job.run],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let mut turn: Value = serde_json::from_str(&raw)?;
    turn["tokenUsage"] = json!({"usedTokens":usage.used,"maxTokens":usage.window,
        "inputTokens":usage.input,"cachedInputTokens":usage.cached,"outputTokens":usage.output,
        "reasoningOutputTokens":usage.reasoning,"updatedAt":now});
    turn["model"] = json!(usage.model);
    turn["turnTokenUsage"] = db.query_row(
        "SELECT sum(input),sum(cached),sum(output),sum(reasoning),
            EXISTS(SELECT 1 FROM orchestration_v2_projection_subagents WHERE run_id=?1)
         FROM cadre_codex_usage WHERE run_id=?1",
        [&job.run],
        |r| {
            Ok(json!({
                "usageScope":"main_agent","usageStatus":"complete","inputTokens":r.get::<_,u64>(0)?,
                "cachedInputTokens":r.get::<_,u64>(1)?,"outputTokens":r.get::<_,u64>(2)?,
                "reasoningTokens":r.get::<_,u64>(3)?,"hasSubagents":r.get::<_,bool>(4)?
            }))
        },
    )?;
    db.execute(
        "UPDATE orchestration_v2_projection_provider_turns SET payload_json=?2
        WHERE provider_turn_id=?1",
        [key, turn.to_string()],
    )?;
    Ok(vec![Event::new(
        "provider-turn.updated",
        turn,
        Some(&job.run),
    )])
}
