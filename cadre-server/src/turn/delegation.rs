//! A child launch and its parent task share one SQLite commit and one command receipt.
use super::*;
pub(crate) mod remote;
use crate::{App, provider};
use sha2::{Digest, Sha256};

fn run(db: &Connection, id: &str, run: &str) -> Result<Value> {
    let raw:String=db.query_row("SELECT payload_json FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2",[id,run],|r|r.get(0))?;
    Ok(serde_json::from_str(&raw)?)
}
pub(crate) fn task(db: &Connection, id: &str, key: &str) -> Result<Value> {
    let raw:String=db.query_row("SELECT payload_json FROM orchestration_v2_projection_subagents WHERE thread_id=?1 AND subagent_id=?2 AND origin='app_owned'",[id,key],|r|r.get(0))?;
    Ok(serde_json::from_str(&raw)?)
}
pub(crate) fn active(db: &Connection, id: &str, rid: &str) -> Result<Value> {
    let record = run(db, id, rid)?;
    ensure!(
        record["status"] == "running"
            && db.query_row(
                "SELECT EXISTS(SELECT 1 FROM cadre_acp_active WHERE thread_id=?1 AND run_id=?2)",
                [id, rid],
                |r| r.get::<_, bool>(0)
            )?,
        "Inactive parent"
    );
    Ok(record)
}
pub(super) fn validate(db: &Connection, q: &Value) -> Result<Value> {
    let id = required(q, "parentThreadId")?;
    let rid = required(q, "parentRunId")?;
    let t = detail::thread(db, id)?;
    let r = active(db, id, rid)?;
    let root = required(q, "parentNodeId")?;
    ensure!(
        r["rootNodeId"] == root || (r["rootNodeId"].is_null() && root == format!("root:{rid}")),
        "Invalid parent node"
    );
    ensure!(
        crate::peers::handoff::writable(&t)
            && t["archivedAt"].is_null()
            && t["lineage"]["relationshipToParent"] != "subagent"
            && t["workflowRun"].is_null(),
        "Invalid parent"
    );
    let rank = |v: &Value| {
        [
            "approval-required",
            "auto-accept-edits",
            "auto",
            "full-access",
        ]
        .iter()
        .position(|m| v == *m)
        .context("Unknown runtime mode")
    };
    ensure!(
        rank(&q["runtimeMode"])? <= rank(&t["runtimeMode"])?
            && (t["interactionMode"] != "plan" || q["interactionMode"] == "plan"),
        "Cannot elevate a delegated run"
    );
    ensure!(
        matches!(
            q["completionWake"].as_str(),
            Some("always" | "settled_only")
        ) && matches!(
            (q["createdBy"].as_str(), q["creationSource"].as_str()),
            (Some("user"), Some("web" | "mobile")) | (Some("agent"), Some("mcp"))
        ),
        "Invalid task source"
    );
    Ok(t)
}

pub(crate) async fn launch(app: App, mut q: Value, git_write: bool) -> Result<Value> {
    command::allow_only(
        &q,
        &[
            "parentThreadId",
            "parentRunId",
            "parentNodeId",
            "task",
            "title",
            "modelSelection",
            "runtimeMode",
            "interactionMode",
            "workspaceStrategy",
            "completionWake",
            "createdAt",
            "createdBy",
            "creationSource",
        ],
    )?;
    let id = required(&q, "parentThreadId")?.to_owned();
    let key = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&(
            &id,
            required(&q, "parentRunId")?,
            required(&q, "commandId")?
        ))?)
    );
    let child = format!("thread:task:{key}");
    q["taskId"] = json!(format!("task:{key}"));
    if q.get("completionWake").is_none() {
        q["completionWake"] = json!("settled_only");
    }
    let t = detail::thread(&*app.store.connection()?, &id)?;
    if let Some(old)=app.store.connection()?.query_row("SELECT s.payload_json FROM orchestration_v2_projection_subagents s WHERE s.thread_id=?1 AND s.subagent_id=?2",
        [&id,required(&q,"taskId")?],|r|r.get::<_,String>(0)).optional()? {
        let old:Value=serde_json::from_str(&old)?;
        ensure!(old["prompt"]==q["task"] && old["title"]==q["title"] && old["modelSelection"]==q["modelSelection"] && old["runId"]==q["parentRunId"],"Conflicting task id");
    }
    let strategy = if let Some(strategy) = q.get("workspaceStrategy") {
        match required(strategy, "type")? {
            "worktree" => ensure!(git_write, "No worktree grant"),
            "root" | "existing_worktree" => ensure!(
                q["createdBy"] == "user",
                "Cannot change the parent's workspace"
            ),
            _ => anyhow::bail!("Unsupported workspace strategy"),
        }
        strategy.clone()
    } else {
        json!({"type":"root","branch":t["branch"]})
    };
    let task = required(&q, "task")?;
    let title = q["title"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            task.lines()
                .next()
                .unwrap_or(task)
                .chars()
                .take(80)
                .collect::<String>()
                .trim()
                .to_owned()
        });
    let input = json!({"commandId":q["commandId"],"threadId":child,"projectId":t["projectId"],"title":title,"workspaceStrategy":strategy,
        "modelSelection":q["modelSelection"],"interactionMode":q["interactionMode"],"runtimeMode":q["runtimeMode"],
        "initialMessage":{"messageId":format!("task-message:{key}"),"text":task,"attachments":[]}});
    let result = provider::Launcher::Delegate(q.clone())
        .submit(app, input, true)
        .await?;
    Ok(
        json!({"sequence":result["sequence"],"taskId":q["taskId"],"childThreadId":child,"runId":result["projection"]["runs"][0]["id"]}),
    )
}

fn parent_events(mut events: Vec<Event>, id: &str) -> Vec<Event> {
    for e in &mut events {
        e.stream = Some(id.to_owned());
    }
    events
}
pub(crate) fn register(
    db: &Connection,
    q: &Value,
    child: &str,
    driver: &str,
    now: &str,
) -> Result<Vec<Event>> {
    let id = required(q, "parentThreadId")?;
    let rid = required(q, "parentRunId")?;
    let mut parent = active(db, id, rid)?;
    let mut events = vec![];
    if parent["rootNodeId"].is_null() {
        parent["rootNodeId"] = q["parentNodeId"].clone();
        db.execute("UPDATE orchestration_v2_projection_runs SET payload_json=?3 WHERE thread_id=?1 AND run_id=?2",params![id,rid,parent.to_string()])?;
        events.push(Event::new("run.updated", parent.clone(), Some(rid)));
        subagent::node(db, &parent, None, &mut events)?;
    }
    let mut task = json!({"id":q["taskId"],"threadId":id,"runId":rid,"parentNodeId":parent["rootNodeId"],"origin":"app_owned","createdBy":q["createdBy"],
        "driver":driver,"providerInstanceId":q["modelSelection"]["instanceId"],"providerThreadId":null,"childThreadId":child,
        "nativeTaskRef":null,"prompt":q["task"],"title":q["title"],"model":q["modelSelection"]["model"],"modelSelection":q["modelSelection"],
        "completionWake":q["completionWake"],"status":"running","result":null,"startedAt":now});
    if let Some(remote) = q.get("remoteChild") {
        task["childThreadId"] = Value::Null;
        task["remoteChild"] = remote.clone();
    }
    subagent::persist(db, &parent, now, task, true, &mut events)?;
    Ok(parent_events(events, id))
}

pub(super) fn finished(
    db: &Connection,
    r: &Value,
    now: &str,
    events: &mut Vec<Event>,
) -> Result<()> {
    let Some(key) = r["delegatedTaskId"].as_str() else {
        return Ok(());
    };
    let id:String=db.query_row("SELECT thread_id FROM orchestration_v2_projection_subagents WHERE subagent_id=?1 AND child_thread_id=?2 AND origin='app_owned'",[key,required(r,"threadId")?],|row|row.get(0))?;
    let mut child = task(db, &id, key)?;
    let owner = run(db, &id, required(&child, "runId")?)?;
    let result:Option<String>=db.query_row("SELECT substr(json_extract(payload_json,'$.text'),1,12000) FROM orchestration_v2_projection_messages WHERE thread_id=?1 AND run_id=?2 AND role='assistant' ORDER BY created_at DESC LIMIT 1",[required(r,"threadId")?,required(r,"id")?],|row|row.get(0)).optional()?;
    child["result"] = json!(result);
    child["status"] = r["status"].clone();
    child["completionDelivery"] = json!({"state":if child["status"]=="interrupted" || matches!(owner["status"].as_str(),Some("interrupted"|"cancelled"|"failed")){"disposed"}else{"pending"},"observedByRunId":null});
    let mut parent = vec![];
    subagent::persist(db, &owner, now, child, false, &mut parent)?;
    events.extend(parent_events(parent, &id));
    Ok(())
}

pub(crate) fn claim(db: &Connection, expected: &Value, now: &str) -> Result<Vec<Event>> {
    let id = required(expected, "threadId")?;
    let mut current = task(db, id, required(expected, "id")?)?;
    ensure!(
        current == *expected && current["completionDelivery"]["state"] == "pending",
        "Stale task delivery"
    );
    let owner = run(db, id, required(&current, "runId")?)?;
    ensure!(owner["status"]=="completed" && detail::thread(db,id)?["settledOverride"]!="settled" && !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM cadre_acp_queue WHERE thread_id=?1) OR EXISTS(SELECT 1 FROM cadre_checkpoint_pending WHERE thread_id=?1) OR EXISTS(SELECT 1 FROM cadre_acp_active WHERE thread_id=?1)",[id],|r|r.get::<_,bool>(0))?,"Parent not ready");
    current["completionDelivery"]["state"] = json!("claimed");
    let mut events = vec![];
    subagent::persist(db, &owner, now, current, false, &mut events)?;
    Ok(events)
}

pub(super) fn accept(
    db: &Connection,
    record: &Value,
    now: &str,
    events: &mut Vec<Event>,
) -> Result<()> {
    let Some(key) = record["userMessageId"]
        .as_str()
        .and_then(|s| s.strip_prefix("task-completion:"))
    else {
        return Ok(());
    };
    let id = required(record, "threadId")?;
    let is_notice=db.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_messages
        WHERE thread_id=?1 AND run_id=?2 AND message_id=?3 AND json_extract(payload_json,'$.delegatedCompletion.taskIds[0]')=?4)",
        [id,required(record,"id")?,required(record,"userMessageId")?,key],|r|r.get::<_,bool>(0))?;
    if !is_notice {
        return Ok(());
    }
    let mut t = task(db, id, key)?;
    if t["completionDelivery"]["state"] != "claimed" {
        return Ok(());
    }
    let parent = run(db, id, required(&t, "runId")?)?;
    t["completionDelivery"]["state"] = json!(if record["startedAt"].is_null() {
        "disposed"
    } else {
        "delivered"
    });
    subagent::persist(db, &parent, now, t, false, events)
}

pub(crate) fn deliver_pending(app: &App) -> Result<()> {
    let pending = {
        let db = app.store.connection()?;
        let mut stmt=db.prepare("SELECT s.payload_json FROM orchestration_v2_projection_subagents s JOIN orchestration_v2_projection_runs r USING(thread_id,run_id)
            JOIN orchestration_v2_projection_threads t USING(thread_id)
            WHERE s.origin='app_owned' AND s.completion_delivery_state='pending' AND r.status='completed'
            AND t.deleted_at IS NULL AND t.archived_at IS NULL AND json_extract(t.payload_json,'$.settledOverride') IS NOT 'settled'
            AND NOT EXISTS(SELECT 1 FROM cadre_acp_active a WHERE a.thread_id=s.thread_id)
            AND (json_extract(s.payload_json,'$.completionWake')='always' OR NOT EXISTS(
                SELECT 1 FROM orchestration_v2_projection_subagents j WHERE j.thread_id=s.thread_id AND j.run_id=s.run_id AND j.status IN ('pending','running','waiting')))
            ORDER BY s.completed_at LIMIT 64")?;
        stmt.query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for raw in pending {
        let t: Value = serde_json::from_str(&raw)?;
        let _ = provider::deliver(app.clone(), &t);
    }
    Ok(())
}

pub(crate) fn command(app: &App, input: &Value) -> Result<Value> {
    let id = required(input, "parentThreadId")?;
    let seq=app.store.commit_thread(id,Some(input),|db,now|{
        let t=detail::thread(db,id)?;
        ensure!(crate::peers::handoff::writable(&t) && t["archivedAt"].is_null(),"Read-only thread");
        if input["type"]=="thread.created.record"{
            let rid=required(input,"parentRunId")?;
            let parent=active(db,id,rid)?;
            ensure!(required(&parent,"rootNodeId")?==required(input,"parentNodeId")?,"Invalid root node");
            let target=required(input,"targetThreadId")?;
            let thread=detail::thread(db,target)?;
            ensure!(target!=id,"Invalid target");
            if let Some(run_id)=input["targetRunId"].as_str(){run(db,target,run_id)?;}
            let mut item=new_item(db,id,rid,now)?;
            item["nodeId"]=parent["rootNodeId"].clone();
            item["type"]=json!("thread_created");
            item["status"]=json!("completed");
            item["targetThreadId"]=json!(target);
            item["targetRunId"]=input["targetRunId"].clone();
            item["targetProviderInstanceId"]=thread["providerInstanceId"].clone();
            item["targetModel"]=thread["modelSelection"]["model"].clone();
            item["title"]=thread["title"].clone();
            save_item(db,&item,true)?;
            return Ok(vec![Event::new("turn-item.updated",item,Some(rid))])
        }
        let mut child=task(db,id,required(input,"taskId")?)?;
        let owner=run(db,id,required(&child,"runId")?)?;
        match required(input,"type")?{
            "delegated_task.wake-policy"=>{
                ensure!(matches!(input["completionWake"].as_str(),Some("always"|"settled_only")),"Bad wake policy");
                child["completionWake"]=input["completionWake"].clone();
            }
            "delegated_task.completion-delivery.acknowledge" | "delegated_task.completion-delivery.dispose"=>{
                ensure!(matches!(child["completionDelivery"]["state"].as_str(),Some("pending"|"claimed"|"delivered"|"acknowledged")),"No outstanding task");
                let ack=input["type"]=="delegated_task.completion-delivery.acknowledge";
                if ack && !input["observedByRunId"].is_null(){run(db,id,required(input,"observedByRunId")?)?;}
                child["completionDelivery"]=json!({"state":if ack{"acknowledged"}else{"disposed"},"observedByRunId":if ack{input["observedByRunId"].clone()}else{Value::Null}});
            }
            _=>bail!("Invalid task command")
        }
        let mut events=vec![];
        subagent::persist(db,&owner,now,child,false,&mut events)?;
        Ok(events)
    })?;
    Ok(json!({"sequence":seq}))
}

pub(crate) fn stop(
    app: &App,
    id: &str,
    key: &str,
    rid: Option<&str>,
    command: &str,
) -> Result<Option<Value>> {
    let child = {
        let db = app.store.connection()?;
        if !db.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_subagents WHERE thread_id=?1 AND subagent_id=?2 AND origin='app_owned')",[id,key],|r|r.get::<_,bool>(0))?{return Ok(None);}
        let t = task(&db, id, key)?;
        ensure!(
            rid.is_none_or(|r| t["runId"] == r)
                && crate::peers::handoff::writable(&detail::thread(&db, id)?),
            "Wrong task owner"
        );
        if t["remoteChild"].is_object() {
            db.execute(
                "UPDATE cadre_remote_tasks SET stop_requested=1 WHERE task_id=?1 AND thread_id=?2",
                [key, id],
            )?;
            drop(db);
            remote::stop(app, id, key);
            return Ok(Some(
                json!({"sequence":app.store.connection()?.query_row("SELECT coalesce(max(sequence),0) FROM orchestration_events",[],|r|r.get::<_,u64>(0))?}),
            ));
        }
        let target = required(&t, "childThreadId")?;
        let current:Option<String>=db.query_row("SELECT r.run_id FROM orchestration_v2_projection_runs r JOIN cadre_acp_active a USING(thread_id,run_id) WHERE r.thread_id=?1 AND json_extract(r.payload_json,'$.delegatedTaskId')=?2",[target,key],|r|r.get(0)).optional()?;
        current.map(|run| (target.to_owned(), run))
    };
    if let Some((thread, run)) = child {
        Ok(Some(provider::dispatch(
            app.clone(),
            json!({"type":"run.interrupt","threadId":thread,"commandId":command,"runId":run}),
            false,
        )?))
    } else {
        let sequence: u64 = app.store.connection()?.query_row(
            "SELECT coalesce(max(sequence),0) FROM orchestration_events",
            [],
            |r| r.get(0),
        )?;
        Ok(Some(json!({"sequence":sequence})))
    }
}

pub(crate) fn accept_message(
    db: &Connection,
    id: &str,
    input: &Value,
    now: &str,
) -> Result<Vec<Event>> {
    command::allow_only(input, &["messageId"])?;
    let thread = detail::thread(db, id)?;
    ensure!(
        crate::peers::handoff::writable(&thread),
        "Read-only moved thread"
    );
    let raw:Option<String>=db.query_row("SELECT r.payload_json FROM orchestration_v2_projection_messages m
        JOIN orchestration_v2_projection_runs r USING(thread_id,run_id)
        WHERE m.thread_id=?1 AND m.message_id=?2 AND json_type(m.payload_json,'$.notification')='object'
        AND json_extract(r.payload_json,'$.startedAt') IS NOT NULL AND r.status IN ('running','completed')
        AND EXISTS (SELECT 1 FROM orchestration_v2_projection_turn_items i WHERE i.thread_id=m.thread_id AND i.run_id=m.run_id AND i.type='notification' AND i.status='completed')",
        [id,required(input,"messageId")?],|r|r.get(0)).optional()?;
    let mut events = vec![];
    if let Some(raw) = raw {
        accept(db, &serde_json::from_str(&raw)?, now, &mut events)?;
    }
    Ok(events)
}
