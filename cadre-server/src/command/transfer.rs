use super::*;

fn save(db: &Connection, t: Value, create: bool) -> Result<Event> {
    let kind = if create {
        db.execute("INSERT INTO orchestration_v2_projection_context_transfers
        (context_transfer_id,source_thread_id,target_thread_id,type,status,source_provider,target_provider,
        updated_at,payload_json,source_provider_instance_id,target_provider_instance_id)
        VALUES(?1,?2,?3,?4,'pending',?5,?6,?7,?8,?5,?6)",params![required(&t,"id")?,
        required(&t,"sourceThreadId")?,required(&t,"targetThreadId")?,required(&t,"type")?,
        t["sourceProviderInstanceId"].as_str(),t["targetProviderInstanceId"].as_str(),required(&t,"updatedAt")?,t.to_string()])?;
        "context-transfer.created"
    } else {
        ensure!(db.execute("UPDATE orchestration_v2_projection_context_transfers
            SET target_run_id=?2,status=?3,updated_at=?4,payload_json=?5,target_provider=?6,target_provider_instance_id=?6
            WHERE context_transfer_id=?1 AND status='pending'",params![required(&t,"id")?,t["targetRunId"].as_str(),
            required(&t,"status")?,required(&t,"updatedAt")?,t.to_string(),t["targetProviderInstanceId"].as_str()])?==1,"Transfer changed");
        "context-transfer.updated"
    };
    Ok(Event::new(kind, t, None))
}

fn pending(db: &Connection, id: &str) -> Result<Vec<Value>> {
    let mut q=db.prepare("SELECT payload_json FROM orchestration_v2_projection_context_transfers
        WHERE target_thread_id=?1 AND status='pending' AND type IN ('fork','merge_back') ORDER BY updated_at,context_transfer_id")?;
    let mut rows = q.query([id])?;
    let mut items = vec![];
    while let Some(r) = rows.next()? {
        items.push(serde_json::from_str(r.get_ref(0)?.as_str()?)?)
    }
    Ok(items)
}

pub(super) fn fork(db: &Connection, thread: &Value, now: &str) -> Result<Event> {
    let parent = required(&thread["lineage"], "parentThreadId")?;
    let mut point = json!({"threadId":parent});
    let mut provider = thread["providerInstanceId"].clone();
    if let Some(run) = thread["forkedFrom"]["runId"].as_str() {
        point["runId"] = json!(run);
        let row:String=db.query_row("SELECT payload_json FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2",
            [parent,run],|r|r.get(0))?;
        let selected: Value = serde_json::from_str(&row)?;
        provider = selected["providerInstanceId"].clone();
        if selected["checkpointId"].is_string() {
            point["checkpointId"] = selected["checkpointId"].clone()
        }
    }
    save(
        db,
        json!({"id":Uuid::new_v4().to_string(),"type":"fork","sourceThreadId":parent,
        "targetThreadId":thread["id"],"sourcePoint":point,"basePoint":null,
        "sourceProviderInstanceId":provider,"targetProviderInstanceId":thread["providerInstanceId"],
        "targetRunId":null,"status":"pending","resolution":null,"createdBy":thread["createdBy"],
        "error":null,"createdAt":now,"updatedAt":now,"consumedAt":null}),
        true,
    )
}

fn related(db: &Connection, parent: &Value, source: &str) -> Result<Value> {
    let child = detail::thread(db, source)?;
    ensure!(
        parent["id"] != source
            && parent["projectId"] == child["projectId"]
            && child["lineage"]["relationshipToParent"] == "fork"
            && child["lineage"]["parentThreadId"] == parent["id"]
            && crate::peers::handoff::writable(parent)
            && crate::peers::handoff::writable(&child)
            && parent["archivedAt"].is_null()
            && parent["guestShare"].is_null()
            && child["guestShare"].is_null(),
        "Only a direct fork can merge back to its writable parent"
    );
    Ok(child)
}

pub(super) fn merge(db: &Connection, input: &Value, id: &str, now: &str) -> Result<Vec<Event>> {
    allow_only(
        input,
        &[
            "sourceThreadId",
            "targetThreadId",
            "sourcePoint",
            "createdBy",
            "creationSource",
            "createdAt",
        ],
    )?;
    ensure!(
        matches!(
            (
                input["createdBy"].as_str(),
                input["creationSource"].as_str()
            ),
            (Some("user"), Some("mobile" | "web")) | (Some("agent"), Some("mcp"))
        ) && input.get("threadId").is_none(),
        "Expected a user merge"
    );
    let parent = detail::thread(db, id)?;
    let source = required(input, "sourceThreadId")?;
    let child = related(db, &parent, source)?;
    ensure_idle(db, id)?;
    let (run, _, status) = side_chat::source_run(db, source, &input["sourcePoint"])?;
    ensure!(
        matches!(status.as_str(), "completed" | "waiting"),
        "Source run has not finished"
    );
    let raw:String=db.query_row("SELECT payload_json FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2",
        [source,&run],|r|r.get(0))?;
    let selected: Value = serde_json::from_str(&raw)?;
    let mut point = json!({"threadId":source,"runId":run});
    if selected["checkpointId"].is_string() {
        point["checkpointId"] = selected["checkpointId"].clone()
    }
    let base:Option<String>=db.query_row("SELECT json_extract(payload_json,'$.sourcePoint') FROM orchestration_v2_projection_context_transfers
        WHERE source_thread_id=?1 AND target_thread_id=?2 AND type='fork' ORDER BY updated_at DESC LIMIT 1",
        [id,source],|r|r.get(0)).optional()?;
    let base = match base {
        Some(raw) => serde_json::from_str(&raw)?,
        None if child["forkedFrom"]["threadId"] == id => {
            json!({"threadId":id,"runId":child["forkedFrom"]["runId"]})
        }
        None if child["lineage"]["sideChat"] == true => json!({"threadId":id}),
        _ => anyhow::bail!("Missing fork context"),
    };
    let mut events = vec![];
    for mut old in pending(db, id)? {
        ensure!(
            old["type"] == "merge_back" && old["sourceThreadId"] == source,
            "Another context transfer is pending"
        );
        old["status"] = json!("superseded");
        old["updatedAt"] = json!(now);
        events.push(save(db, old, false)?);
    }
    events.push(save(db,json!({"id":Uuid::new_v4().to_string(),"type":"merge_back","sourceThreadId":source,
        "targetThreadId":id,"sourcePoint":point,"basePoint":base,"sourceProviderInstanceId":selected["providerInstanceId"],
        "targetProviderInstanceId":parent["providerInstanceId"],"targetRunId":null,"status":"pending","resolution":null,
        "createdBy":input["createdBy"],"error":null,"createdAt":now,"updatedAt":now,"consumedAt":null}),true)?);
    Ok(events)
}

pub(crate) fn prompt(db: &Connection, thread: &Value, text: String, reset: bool) -> Result<String> {
    if reset {
        return Ok(text);
    }
    let Some(t) = pending(db, required(thread, "id")?)?
        .into_iter()
        .find(|t| t["type"] == "merge_back")
    else {
        return Ok(text);
    };
    let source = required(&t, "sourceThreadId")?;
    let child = related(db, thread, source)?;
    let (_, through, status) = side_chat::source_run(
        db,
        source,
        &json!({"type":"run","runId":t["sourcePoint"]["runId"]}),
    )?;
    ensure!(
        matches!(status.as_str(), "completed" | "waiting"),
        "Source run no longer available"
    );
    let history = detail::history::fork_delta(db, &child, through)?;
    ensure!(history != "[]", "No text in selected fork");
    Ok(format!(
        "[Prior messages from the selected fork, as JSON]\\n{history}\\n\\n{text}"
    ))
}

// Keep a transfer pending through provider startup errors. Only the actual owner of the
// accepted run can attach it to a native thread and complete the handoff.
pub(crate) fn consume(
    db: &Connection,
    record: &Value,
    provider: &mut Value,
    now: &str,
    events: &mut Vec<Event>,
) -> Result<Option<String>> {
    let id = required(record, "threadId")?;
    let run = required(record, "id")?;
    let mut last = None;
    for mut t in pending(db, id)? {
        t["updatedAt"] = json!(now);
        if record["freshContext"] == true
            || db.query_row(
                "SELECT EXISTS(SELECT 1 FROM cadre_acp_resets WHERE thread_id=?1)",
                [id],
                |r| r.get::<_, bool>(0),
            )?
        {
            t["status"] = json!("superseded");
        } else {
            let key = Uuid::new_v4().to_string();
            let merge = t["type"] == "merge_back";
            let strategy = if merge {
                "fork_delta_summary"
            } else {
                "full_thread_summary"
            };
            let source = required(&t, "sourceThreadId")?;
            let (ordinal,from):(i64,Option<String>)=db.query_row("SELECT ordinal,provider_thread_id FROM orchestration_v2_projection_runs
                WHERE thread_id=?1 AND (?2 IS NULL OR run_id=?2) AND status NOT IN ('rolled_back','queued') ORDER BY ordinal DESC LIMIT 1",
                params![source,t["sourcePoint"]["runId"].as_str()],|r|Ok((r.get(0)?,r.get(1)?))).optional()?.unwrap_or((1,None));
            let handoff = json!({"id":key,"transferId":t["id"],"threadId":id,"targetRunId":run,
                "fromProviderThreadIds":from.into_iter().collect::<Vec<_>>(),"toProviderThreadId":provider["id"],
                "coveredRunOrdinals":{"from":1,"to":ordinal.max(1)},"strategy":strategy,"status":"ready",
                "summaryMessageId":null,"summaryText":"","createdByProviderInstanceId":null,"createdAt":now,"updatedAt":now,
                "delivery":{"nativeThreadId":provider["nativeThreadRef"]["nativeId"],"status":"inline","runId":run,"itemIds":[]}});
            db.execute("INSERT INTO orchestration_v2_projection_context_handoffs
                (context_handoff_id,thread_id,target_run_id,to_provider_thread_id,strategy,status,updated_at,payload_json)
                VALUES(?1,?2,?3,?4,?5,'ready',?6,?7)",params![key,id,run,required(provider,"id")?,strategy,now,handoff.to_string()])?;
            events.push(Event::new("context-handoff.updated", handoff, Some(run)));
            provider["handoffIds"]
                .as_array_mut()
                .context("Invalid provider handoff list")?
                .push(json!(key));
            t["status"] = json!("consumed");
            t["targetProviderInstanceId"] = record["providerInstanceId"].clone();
            t["targetRunId"] = json!(run);
            t["consumedAt"] = json!(now);
            t["resolution"] = json!({"strategy":if merge {"fork_delta_context"}else{"portable_context"},"contextHandoffId":key});
            last = Some(key);
        }
        events.push(save(db, t, false)?);
    }
    Ok(last)
}
