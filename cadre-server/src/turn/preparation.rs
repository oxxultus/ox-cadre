use super::*;
use crate::App;

const CODE: &str = "workspace_preparation_failed";
const STEP: &str = "Preparing workspace";

fn save_run(db: &Connection, record: Value, events: &mut Vec<Event>) -> Result<()> {
    let id = required(&record, "id")?.to_owned();
    ensure!(
        db.execute(
            "UPDATE orchestration_v2_projection_runs SET status=?3,completed_at=?4,payload_json=?5,
        provider_thread_id=?6 WHERE thread_id=?1 AND run_id=?2",
            params![
                required(&record, "threadId")?,
                id,
                required(&record, "status")?,
                record["completedAt"].as_str(),
                record.to_string(),
                record["providerThreadId"].as_str()
            ]
        )? == 1,
        "Missing run"
    );
    events.push(Event::new("run.updated", record, Some(&id)));
    Ok(())
}

pub(crate) fn failed(app: &App, mut input: Value) -> Result<Value> {
    crate::provider::normalize_launch(&mut input)?;
    let id = required(&input, "threadId")?;
    let agent = required(&input["modelSelection"], "instanceId")?;
    let sequence=app.store.commit_thread(id,Some(&input),|db,now|{
        let mut local=input.clone();
        local["workspaceStrategy"]=json!({"type":"root"});
        let (mut events,job)=begin(db,&local,id,now,agent,None,|_|true)?;
        let run=job.context("Missing initial turn")?.run;
        let mut step=new_item(db,id,&run,now)?;
        step["type"]=json!("command_execution");
        step["input"]=json!(STEP);
        step["status"]=json!("failed");
        save_item(db,&step,true)?;
        events.push(Event::new("turn-item.updated",step,Some(&run)));
        let mut error=new_item(db,id,&run,now)?;
        error["type"]=json!("error");
        error["status"]=json!("failed");
        error["failure"]=json!({"class":"provider_error","code":CODE,"message":"Could not resolve the worktree base. Check the branch or remote and retry.","retryable":true});
        save_item(db,&error,true)?;
        events.push(Event::new("turn-item.updated",error,Some(&run)));
        let raw:String=db.query_row("SELECT payload_json FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2",[id,&run],|r|r.get(0))?;
        let mut record:Value=serde_json::from_str(&raw)?;
        record["workspacePreparation"]=input["workspaceStrategy"].clone();
        record["status"]=json!("failed");
        record["completedAt"]=json!(now);
        save_run(db,record,&mut events)?;
        db.execute("DELETE FROM cadre_acp_active WHERE thread_id=?1 AND run_id=?2",[id,&run])?;
        Ok(events)
    })?;
    let projection = app
        .store
        .projection(&detail::Request::full(id.to_owned()), false)?;
    Ok(json!({"sequence":sequence,"threadId":id,"projection":projection,"resumed":false}))
}

fn state(db: &Connection, input: &Value) -> Result<(Value, Value)> {
    command::allow_only(input, &["runId"])?;
    let id = required(input, "threadId")?;
    let key = required(input, "runId")?;
    let thread = detail::thread(db, id)?;
    ensure!(
        crate::peers::handoff::writable(&thread)
            && thread["worktreePath"].is_null()
            && thread["archivedAt"].is_null()
            && thread["guestShare"].is_null()
            && thread["delegatedFrom"].is_null(),
        "Cannot retry this thread"
    );
    command::ensure_idle(db, id)?;
    let raw:String=db.query_row("SELECT payload_json FROM orchestration_v2_projection_runs r
        WHERE thread_id=?1 AND run_id=?2 AND status IN ('failed','interrupted')
        AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs n WHERE n.thread_id=r.thread_id AND n.ordinal>r.ordinal AND n.status!='rolled_back')
        AND EXISTS(SELECT 1 FROM orchestration_v2_projection_turn_items i WHERE i.thread_id=r.thread_id AND i.run_id=r.run_id
            AND i.type='command_execution' AND json_extract(i.payload_json,'$.input')=?3 AND i.status IN ('failed','interrupted'))
        AND (status='interrupted' OR EXISTS(SELECT 1 FROM orchestration_v2_projection_turn_items e
            WHERE e.thread_id=r.thread_id AND e.run_id=r.run_id AND e.type='error' AND e.status='failed'
            AND json_extract(e.payload_json,'$.failure.code')=?4))",[id,key,STEP,CODE],|r|r.get(0))?;
    let run: Value = serde_json::from_str(&raw)?;
    ensure!(
        run["workspacePreparation"]["type"] == "worktree"
            && run["startedAt"].is_null()
            && thread["modelSelection"] == run["modelSelection"]
            && run["providerInstanceId"] == thread["providerInstanceId"],
        "Preparation already started, or model changed"
    );
    Ok((thread, run))
}

pub(crate) fn plan(db: &Connection, input: &Value) -> Result<Value> {
    let (thread, run) = state(db, input)?;
    Ok(
        json!({"threadId":thread["id"],"projectId":thread["projectId"],"commandId":input["commandId"],
        "modelSelection":thread["modelSelection"],"runtimeMode":thread["runtimeMode"],
        "interactionMode":thread["interactionMode"],"workspaceStrategy":run["workspacePreparation"]}),
    )
}

pub(crate) fn retry(
    db: &Connection,
    id: &str,
    input: &Value,
    strategy: &Value,
    now: &str,
) -> Result<(Vec<Event>, Job)> {
    let (mut thread, mut record) = state(db, input)?;
    let run = required(input, "runId")?;
    ensure!(
        strategy["type"] == "existing_worktree",
        "Expected a prepared checkout"
    );
    thread["worktreePath"] = json!(required(strategy, "worktreePath")?);
    thread["branch"] = json!(required(strategy, "branch")?);
    thread["updatedAt"] = json!(now);
    let raw:String=db.query_row("SELECT payload_json FROM orchestration_v2_projection_messages WHERE thread_id=?1 AND run_id=?2
        AND role='user' AND message_id=?3",[id,run,required(&record,"userMessageId")?],|r|r.get(0))?;
    let message: Value = serde_json::from_str(&raw)?;
    let mut events = vec![Event::new("thread.metadata-updated", thread.clone(), None)];
    db.execute("UPDATE orchestration_v2_projection_threads SET updated_at=?2,payload_json=?3 WHERE thread_id=?1",params![id,now,thread.to_string()])?;
    let mut items = db.prepare(
        "SELECT payload_json FROM orchestration_v2_projection_turn_items
        WHERE thread_id=?1 AND run_id=?2 AND status IN ('failed','interrupted') AND
        ((type='command_execution' AND json_extract(payload_json,'$.input')=?3) OR
        (type='error' AND json_extract(payload_json,'$.failure.code')=?4))",
    )?;
    let items = items
        .query_map([id, run, STEP, CODE], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for raw in items {
        let mut item: Value = serde_json::from_str(&raw)?;
        item["updatedAt"] = json!(now);
        item["completedAt"] = json!(now);
        item["status"] = json!(if item["type"] == "error" {
            "cancelled"
        } else {
            "completed"
        });
        save_item(db, &item, false)?;
        events.push(Event::new("turn-item.updated", item, Some(run)));
    }
    record["status"] = json!("starting");
    record["completedAt"] = Value::Null;
    record["activeAttemptId"] = Value::Null;
    record["providerThreadId"] = Value::Null;
    record
        .as_object_mut()
        .unwrap()
        .remove("workspacePreparation");
    let fresh = record["freshContext"] == true;
    save_run(db, record, &mut events)?;
    activate(db, id, run)?;
    let job = prepare_job(db, &thread, &message, run.to_owned(), false, fresh)?;
    Ok((events, job))
}

pub(super) fn begin_step(
    db: &Connection,
    id: &str,
    run: &str,
    now: &str,
    events: &mut Vec<Event>,
) -> Result<()> {
    let mut step = new_item(db, id, run, now)?;
    step["type"] = json!("command_execution");
    step["input"] = json!(STEP);
    step["title"] = json!(STEP);
    step["status"] = json!("running");
    step["completedAt"] = Value::Null;
    save_item(db, &step, true)?;
    events.push(Event::new("turn-item.updated", step, Some(run)));
    Ok(())
}

pub(crate) fn transition(
    db: &Connection,
    id: &str,
    input: &Value,
    now: &str,
) -> Result<(Vec<Event>, Option<Job>)> {
    let thread = detail::thread(db, id)?;
    ensure!(
        crate::peers::handoff::writable(&thread) && thread["archivedAt"].is_null(),
        "Inactive thread"
    );
    let key = required(input, "runId")?;
    let (record, step): (String, String) = db.query_row(
        "SELECT r.payload_json,i.payload_json FROM orchestration_v2_projection_runs r
         JOIN cadre_acp_active a USING(thread_id,run_id)
         JOIN orchestration_v2_projection_turn_items i USING(thread_id,run_id)
         WHERE r.thread_id=?1 AND r.run_id=?2 AND r.status='preparing' AND i.status='running'
         AND i.type='command_execution' AND json_extract(i.payload_json,'$.input')=?3",
        [id, key, STEP],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let mut record: Value = serde_json::from_str(&record)?;
    let mut step: Value = serde_json::from_str(&step)?;
    let mut events = vec![];
    let mut work = None;
    match required(input, "type")? {
        "prepared-run.progress" => {
            command::allow_only(input, &["runId", "phase"])?;
            step["title"] = json!(match required(input, "phase")? {
                "worktree" => "Preparing worktree",
                "setup" => "Starting setup script",
                _ => bail!("Invalid preparation phase"),
            });
        }
        "prepared-run.release" => {
            command::allow_only(input, &["runId"])?;
            ensure!(
                record["modelSelection"] == thread["modelSelection"]
                    && record["providerInstanceId"] == thread["providerInstanceId"],
                "Provider changed"
            );
            if matches!(
                record["workspacePreparation"]["type"].as_str(),
                Some("worktree" | "existing_worktree")
            ) {
                required(&thread, "worktreePath")?;
            }
            let (msg, _) = queue::inputs(db, id, &record)?;
            work = Some(prepare_job(
                db,
                &thread,
                &msg,
                key.into(),
                false,
                record["freshContext"] == true,
            )?);
            step["status"] = json!("completed");
            step["title"] = json!("Workspace ready");
            step["output"] = json!("Workspace preparation completed.");
            step["exitCode"] = json!(0);
            record["status"] = json!("starting");
        }
        "prepared-run.fail" => {
            command::allow_only(input, &["runId", "failure"])?;
            let failure = &input["failure"];
            let reason = required(failure, "message")?;
            ensure!(reason.len() <= 16384, "Failure detail too long");
            let mut error = new_item(db, id, key, now)?;
            error["type"] = json!("error");
            error["status"] = json!("failed");
            error["failure"] = json!({"class":"provider_error","code":CODE,"message":reason,"retryable":record["workspacePreparation"]["type"]=="worktree"});
            save_item(db, &error, true)?;
            events.push(Event::new("turn-item.updated", error, Some(key)));
            step["status"] = json!("failed");
            step["output"] = json!(reason);
            record["status"] = json!("failed");
            record["completedAt"] = json!(now);
            db.execute(
                "DELETE FROM cadre_acp_active WHERE thread_id=?1 AND run_id=?2",
                [id, key],
            )?;
            queue::hold(db, id, &mut events)?;
        }
        _ => bail!("Invalid preparation action"),
    }
    step["updatedAt"] = json!(now);
    let done = step["status"] != "running";
    if done {
        step["completedAt"] = json!(now);
    }
    save_item(db, &step, false)?;
    events.push(Event::new("turn-item.updated", step, Some(key)));
    if done {
        save_run(db, record, &mut events)?;
    }
    Ok((events, work))
}
