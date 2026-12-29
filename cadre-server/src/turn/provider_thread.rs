use super::*;

fn persist(db: &Connection, row: &Value, run: &str, events: &mut Vec<Event>) -> Result<()> {
    db.execute("INSERT INTO orchestration_v2_projection_provider_threads
        (provider_thread_id,thread_id,provider,provider_instance_id,driver,status,first_run_ordinal,last_run_ordinal,updated_at,payload_json)
        VALUES(?1,?2,?3,?3,?4,?5,?6,?7,?8,?9)
        ON CONFLICT(provider_thread_id) DO UPDATE SET status=excluded.status,
        last_run_ordinal=excluded.last_run_ordinal,updated_at=excluded.updated_at,payload_json=excluded.payload_json",
        params![required(row,"id")?,required(row,"appThreadId")?,required(row,"providerInstanceId")?,
        required(row,"driver")?,required(row,"status")?,row["firstRunOrdinal"].as_u64(),row["lastRunOrdinal"].as_u64(),
        required(row,"updatedAt")?,row.to_string()])?;
    events.push(Event::new(
        "provider-thread.updated",
        row.clone(),
        Some(run),
    ));
    Ok(())
}

fn read(db: &Connection, id: &str, provider: &str) -> Result<Value> {
    let raw: String = db.query_row(
        "SELECT payload_json FROM orchestration_v2_projection_provider_threads
        WHERE thread_id=?1 AND provider_thread_id=?2",
        [id, provider],
        |r| r.get(0),
    )?;
    Ok(serde_json::from_str(&raw)?)
}

pub(super) fn start(
    db: &Connection,
    record: &mut Value,
    now: &str,
    start: SessionStart<'_>,
    events: &mut Vec<Event>,
) -> Result<()> {
    let SessionStart {
        driver,
        session,
        sign_ins,
        steering,
    } = start;
    let run = required(record, "id")?;
    let id = required(record, "threadId")?;
    let mut thread = detail::thread(db, id)?;
    let mut provider = thread["activeProviderThreadId"]
        .as_str()
        .map(|p| read(db, id, p))
        .transpose()?;
    if let Some(old) = provider.as_mut()
        && (old["nativeThreadRef"]["nativeId"] != session
            || old["driver"] != driver
            || old["providerInstanceId"] != record["providerInstanceId"]
            || db.query_row(
                "SELECT EXISTS(SELECT 1 FROM cadre_acp_resets WHERE thread_id=?1)",
                [id],
                |r| r.get::<_, bool>(0),
            )?)
    {
        if let Some(key) = old["providerSessionId"].as_str() {
            provider_session::unbind(db, id, key, now, None, events)?;
            old["providerSessionId"] = Value::Null;
        }
        old["status"] = json!("closed");
        old["updatedAt"] = json!(now);
        persist(db, old, run, events)?;
        provider = None;
    }
    let mut row = if let Some(previous) = provider {
        previous
    } else {
        let key = Uuid::new_v4().to_string();
        thread["activeProviderThreadId"] = json!(key);
        thread["updatedAt"] = json!(now);
        db.execute("UPDATE orchestration_v2_projection_threads SET active_provider_thread_id=?2,updated_at=?3,payload_json=?4 WHERE thread_id=?1",
            params![id,key,now,thread.to_string()])?;
        events.push(Event::new("thread.metadata-updated", thread, None));
        json!({"id":key,"driver":driver,"providerInstanceId":record["providerInstanceId"],
            "providerSessionId":null,"appThreadId":id,"ownerNodeId":null,
            "nativeThreadRef":{"driver":driver,"nativeId":session,"strength":"strong"},
            "nativeConversationHeadRef":null,"firstRunOrdinal":record["ordinal"],"handoffIds":[],
            "forkedFrom":null,"createdAt":now})
    };
    provider_session::update(db, &mut row, record, now, "running", Some(steering), events)?;
    row["status"] = json!("active");
    row["lastRunOrdinal"] = record["ordinal"].clone();
    row["updatedAt"] = json!(now);
    if let Some(handoff) = command::transfer::consume(db, record, &mut row, now, events)? {
        record["contextHandoffId"] = json!(handoff);
    }
    let run = required(record, "id")?;
    let id = required(record, "threadId")?;
    persist(db, &row, run, events)?;
    for name in sign_ins {
        let exists: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_turn_items
            WHERE thread_id=?1 AND provider_thread_id=?2 AND type='system_notice'
            AND json_extract(payload_json,'$.mcpSignIn.server')=?3)",
            params![id, row["id"].as_str(), name],
            |r| r.get(0),
        )?;
        if exists {
            continue;
        }
        let mut item = new_item(db, id, run, now)?;
        item["type"] = json!("system_notice");
        item["providerThreadId"] = row["id"].clone();
        item["status"] = json!("completed");
        item["message"] = json!(name);
        item["mcpSignIn"] = json!({"server":name});
        save_item(db, &item, true)?;
        events.push(Event::new("turn-item.updated", item, Some(run)));
    }
    record["providerThreadId"] = row["id"].take();
    Ok(())
}

pub(super) fn finish(
    db: &Connection,
    record: &Value,
    now: &str,
    events: &mut Vec<Event>,
) -> Result<()> {
    let Some(provider) = record["providerThreadId"].as_str() else {
        return Ok(());
    };
    let mut row = read(db, required(record, "threadId")?, provider)?;
    row["status"] = json!(if record["status"] == "failed" {
        "error"
    } else {
        "idle"
    });
    row["updatedAt"] = json!(now);
    let status = if row["status"] == "error" {
        "error"
    } else {
        "ready"
    };
    provider_session::update(db, &mut row, record, now, status, None, events)?;
    persist(db, &row, required(record, "id")?, events)
}
