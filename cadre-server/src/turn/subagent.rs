//! Provider-native children are observations, not independently writable Cadre sessions.
use super::*;
use cadre_provider_core::{Subagent, SubagentEntry};

mod native;

pub(super) fn node(
    db: &Connection,
    parent: &Value,
    child: Option<&Value>,
    events: &mut Vec<Event>,
) -> Result<()> {
    let run = parent["id"].as_str();
    let source = child.unwrap_or(parent);
    let root = required(parent, "rootNodeId")?;
    let id = if child.is_some() {
        required(source, "id")?
    } else {
        root
    };
    let kind = if child.is_some() {
        "subagent"
    } else {
        "root_turn"
    };
    let value = json!({"id":id,"threadId":parent["threadId"],"runId":run,"rootNodeId":root,
        "parentNodeId":child.map(|_|root),"kind":kind,"status":source["status"],
        "countsForRun":child.is_none() && run.is_some(),"providerThreadId":null,"providerTurnId":null,
        "nativeItemRef":source["nativeTaskRef"],"runtimeRequestId":null,"checkpointScopeId":null,
        "startedAt":source["startedAt"],"completedAt":source["completedAt"]});
    db.execute("INSERT INTO orchestration_v2_projection_nodes
        (node_id,thread_id,run_id,parent_node_id,root_node_id,kind,status,started_at,completed_at,payload_json)
        VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
        ON CONFLICT(node_id) DO UPDATE SET status=excluded.status,completed_at=excluded.completed_at,payload_json=excluded.payload_json
        WHERE thread_id=excluded.thread_id AND run_id IS excluded.run_id",
        params![id,required(parent,"threadId")?,run,child.map(|_|root),root,kind,required(source,"status")?,
            source["startedAt"].as_str(),source["completedAt"].as_str(),value.to_string()])?;
    events.push(Event::new("node.updated", value, run));
    Ok(())
}

pub(super) fn persist(
    db: &Connection,
    parent: &Value,
    now: &str,
    mut child: Value,
    insert: bool,
    events: &mut Vec<Event>,
) -> Result<()> {
    let id = required(&child, "id")?.to_owned();
    let thread = required(parent, "threadId")?;
    let run = required(parent, "id")?;
    let status = required(&child, "status")?.to_owned();
    let done = matches!(
        status.as_str(),
        "completed" | "failed" | "interrupted" | "cancelled"
    );
    child["updatedAt"] = json!(now);
    if !done || child["completedAt"].is_null() {
        child["completedAt"] = if done { json!(now) } else { Value::Null };
    }
    if child["origin"] == "provider_native"
        && child["driver"] == "codex"
        && let Some(id) = child["childThreadId"].as_str()
    {
        native::status(db, id, &child, events)?;
    }
    node(db, parent, Some(&child), events)?;
    db.execute("INSERT INTO orchestration_v2_projection_subagents
        (subagent_id,thread_id,run_id,parent_node_id,provider,origin,status,started_at,completed_at,
        updated_at,payload_json,driver,provider_instance_id,child_thread_id,completion_delivery_state)
        VALUES (?1,?2,?3,?4,?11,?12,?5,?6,?7,?8,?9,?11,?10,?13,?14)
        ON CONFLICT(subagent_id) DO UPDATE SET status=excluded.status,completed_at=excluded.completed_at,
        updated_at=excluded.updated_at,payload_json=excluded.payload_json,completion_delivery_state=excluded.completion_delivery_state
        WHERE thread_id=excluded.thread_id AND run_id=excluded.run_id",
        params![id,thread,run,required(parent,"rootNodeId")?,status,child["startedAt"].as_str(),
        child["completedAt"].as_str(),now,child.to_string(),required(&child,"providerInstanceId")?,required(&child,"driver")?,required(&child,"origin")?,child["childThreadId"].as_str(),child["completionDelivery"]["state"].as_str()])?;
    let mut item = if insert {
        let mut new = new_item(db, thread, run, now)?;
        new["type"] = json!("subagent");
        new["id"] = json!(id);
        new["subagentId"] = json!(id);
        new["nodeId"] = json!(id);
        new["nativeItemRef"] = child["nativeTaskRef"].clone();
        new
    } else {
        let raw: String = db.query_row(
            "SELECT payload_json FROM orchestration_v2_projection_turn_items
            WHERE thread_id=?1 AND run_id=?2 AND type='subagent' AND turn_item_id=?3",
            [thread, run, &id],
            |row| row.get(0),
        )?;
        serde_json::from_str(&raw)?
    };
    for key in [
        "title",
        "driver",
        "providerInstanceId",
        "childThreadId",
        "origin",
        "prompt",
        "result",
        "status",
        "completedAt",
        "updatedAt",
    ] {
        item[key] = child[key].clone();
    }
    if let Some(remote) = child.get("remoteChild") {
        item["remoteChild"] = remote.clone();
    }
    save_item(db, &item, insert)?;
    events.push(Event::new("subagent.updated", child, Some(run)));
    events.push(Event::new("turn-item.updated", item, Some(run)));
    Ok(())
}

pub(crate) fn save(
    db: &Connection,
    job: &Job,
    now: &str,
    update: Subagent,
    claude: bool,
) -> Result<Vec<Event>> {
    let run = &job.run;
    let thread = &job.thread;
    let raw:String=db.query_row("SELECT r.payload_json FROM orchestration_v2_projection_runs r
        JOIN cadre_acp_active a USING(thread_id,run_id) WHERE r.thread_id=?1 AND r.run_id=?2 AND r.status='running'",
        [thread,run],|row|row.get(0))?;
    let mut parent: Value = serde_json::from_str(&raw)?;
    let mut events = vec![];
    if parent["rootNodeId"].is_null() {
        parent["rootNodeId"] = json!(Uuid::new_v4().to_string());
        db.execute("UPDATE orchestration_v2_projection_runs SET payload_json=?3 WHERE thread_id=?1 AND run_id=?2",
            params![thread,run,parent.to_string()])?;
        events.push(Event::new("run.updated", parent.clone(), Some(run)));
        node(db, &parent, None, &mut events)?;
    }
    let previous:Option<String>=db.query_row("SELECT payload_json FROM orchestration_v2_projection_subagents
        WHERE thread_id=?1 AND run_id=?2 AND origin='provider_native' AND json_extract(payload_json,'$.nativeTaskRef.nativeId')=?3",
        [thread,run,&update.native_id],|row|row.get(0)).optional()?;
    let driver = if claude { "claudeAgent" } else { "codex" };
    let mut child: Value = if let Some(raw) = &previous {
        serde_json::from_str(raw)?
    } else {
        json!({"id":Uuid::new_v4().to_string(),"threadId":thread,"runId":run,"parentNodeId":parent["rootNodeId"],
            "origin":"provider_native","createdBy":"agent","driver":driver,"providerInstanceId":job.instance,
            "providerThreadId":parent["providerThreadId"],"childThreadId":null,"nativeTaskRef":{"driver":driver,"nativeId":update.native_id,"strength":"strong"},
            "prompt":"","title":null,"model":null,"result":null,"startedAt":now})
    };
    if claude && update.workflow && previous.is_none() {
        child["workflow"] = json!({"phases":[],"agents":[]});
        if let Some(name) = update
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            child["workflow"]["name"] = json!(name);
        }
    }
    child["status"] = json!(update.status);
    for (field, value) in [
        ("prompt", update.prompt),
        ("title", update.title),
        ("model", update.model),
        ("result", update.result),
    ] {
        if let Some(value) = value {
            child[field] = json!(value);
        }
    }
    if !claude {
        native::observe(
            db,
            &mut child,
            previous.is_none(),
            update.transcript,
            now,
            &mut events,
        )?;
    }
    persist(db, &parent, now, child, previous.is_none(), &mut events)?;
    Ok(events)
}

pub(super) fn finish(
    db: &Connection,
    parent: &Value,
    now: &str,
    events: &mut Vec<Event>,
) -> Result<()> {
    if parent["rootNodeId"].is_null() {
        return Ok(());
    }
    let mut stmt = db.prepare(
        "SELECT payload_json FROM orchestration_v2_projection_subagents
        WHERE thread_id=?1 AND run_id=?2 AND (
            (origin='provider_native' AND status IN ('running','pending','waiting')) OR
            (?3 AND origin='app_owned' AND completion_delivery_state='pending'))",
    )?;
    let open = stmt
        .query_map(
            params![
                required(parent, "threadId")?,
                required(parent, "id")?,
                parent["status"] != "completed"
            ],
            |r| r.get::<_, String>(0),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for raw in open {
        let mut child: Value = serde_json::from_str(&raw)?;
        if child["origin"] == "app_owned" {
            child["completionDelivery"]["state"] = json!("disposed");
            persist(db, parent, now, child, false, events)?;
            continue;
        }
        // A completed parent is not proof of child success.
        child["status"] = json!(if parent["status"] == "completed" {
            "idle"
        } else {
            "interrupted"
        });
        persist(db, parent, now, child, false, events)?;
    }
    node(db, parent, None, events)
}
