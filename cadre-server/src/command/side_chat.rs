use super::*;

pub(super) fn source_run(
    db: &Connection,
    parent: &str,
    point: &Value,
) -> Result<(String, i64, String)> {
    Ok(match required(point,"type")? {
            "latest_stable"=>db.query_row("SELECT run_id,ordinal,status FROM orchestration_v2_projection_runs
                WHERE thread_id=?1 AND status='completed' AND json_extract(payload_json,'$.checkpointId') IS NOT NULL
                ORDER BY ordinal DESC LIMIT 1",[parent],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?,
            "run"|"checkpoint"=>{
                let run=if point["type"]=="checkpoint" {
                    db.query_row("SELECT run_id FROM orchestration_v2_projection_checkpoints
                        WHERE thread_id=?1 AND checkpoint_id=?2",[parent,required(point,"checkpointId")?],|r|r.get::<_,String>(0))?
                } else { required(point,"runId")?.to_owned() };
                db.query_row("SELECT run_id,ordinal,status FROM orchestration_v2_projection_runs
                    WHERE thread_id=?1 AND run_id=?2",[parent,&run],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?
            }
            _=>anyhow::bail!("Invalid fork source"),
        })
}

pub(super) fn create(db: &Connection, input: &Value, id: &str, now: &str) -> Result<Value> {
    allow_only(
        input,
        &[
            "sourceThreadId",
            "targetThreadId",
            "title",
            "createdBy",
            "creationSource",
            "sourcePoint",
            "sideChat",
            "createdAt",
        ],
    )?;
    let side = input["sideChat"] == true;
    ensure!(
        input.get("sideChat").is_none_or(Value::is_boolean)
            && matches!(
                (
                    input["createdBy"].as_str(),
                    input["creationSource"].as_str()
                ),
                (Some("user"), Some("mobile" | "web")) | (Some("agent"), Some("mcp"))
            )
            && input.get("threadId").is_none(),
        "Expected a user fork"
    );
    let parent = required(input, "sourceThreadId")?;
    ensure!(
        parent != id
            && parent.len() <= 512
            && id.len() <= 512
            && !parent.contains(char::is_control),
        "Invalid source thread"
    );
    let source = detail::thread(db, parent)?;
    let lineage = &source["lineage"];
    ensure!(
        crate::peers::handoff::writable(&source)
            && lineage["sideChat"] != true
            && lineage["relationshipToParent"] != "subagent"
            && source["delegatedFrom"].is_null()
            && source["guestShare"].is_null()
            && source["archivedAt"].is_null()
            && (source["forkedFrom"].is_null() || source["forkedFrom"]["type"] == "run")
            && source["rollbackRequestId"].is_null(),
        "Cannot fork this thread"
    );
    let root:String=db.query_row("SELECT workspace_root FROM projection_projects WHERE project_id=?1 AND archived_at IS NULL AND deleted_at IS NULL",[required(&source,"projectId")?],|row|row.get(0))?;
    crate::project::managed::cwd(db, &source, root, false)?;
    let point = &input["sourcePoint"];
    let selected = if side && point == &json!({"type":"latest_stable"}) {
        None
    } else {
        let (run, ordinal, status) = source_run(db, parent, point)?;
        ensure!(
            matches!(
                status.as_str(),
                "completed" | "waiting" | "failed" | "interrupted" | "cancelled"
            ),
            "Source run is not stable"
        );
        Some((run, ordinal))
    };
    let mut thread = json!({
        "id":id,"title":match input.get("title"){Some(_)=>required(input,"title")?.to_owned(),None=>format!("{} fork",required(&source,"title")?)},
        "titleRenamed":false,"createdBy":input["createdBy"],"creationSource":input["creationSource"],
        "activeProviderThreadId":null,"forkedFrom":null,"createdAt":now,"updatedAt":now,"archivedAt":null,
        "settledOverride":null,"settledAt":null,"snoozedUntil":null,"snoozedAt":null,"lastVisitedAt":null,"deletedAt":null,
        "lineage":{"rootThreadId":required(lineage,"rootThreadId")?,"parentThreadId":parent,"relationshipToParent":"fork","sideChat":side}
    });
    for name in [
        "projectId",
        "providerInstanceId",
        "modelSelection",
        "runtimeMode",
        "interactionMode",
        "toolOverrides",
        "worktreePath",
        "branch",
        "pullRequests",
        "issues",
    ] {
        if let Some(value) = source.get(name) {
            thread[name] = value.clone();
        }
    }
    if let Some(links) = thread["pullRequests"].as_array_mut() {
        for link in links.iter_mut().filter_map(Value::as_object_mut) {
            for name in ["watch", "endedWatch", "reviewTarget"] {
                link.remove(name);
            }
        }
    }
    if let Some((run, ordinal)) = selected {
        thread["forkedFrom"] = json!({"type":"run","threadId":parent,"runId":run});
        let thread = insert(db, thread, id, now)?;
        db.execute(
            "UPDATE orchestration_v2_projection_threads SET fork_run_ids_json=(
            SELECT json_group_array(run_id) FROM orchestration_v2_projection_runs
            WHERE thread_id=?2 AND ordinal<=?3 AND status<>'rolled_back') WHERE thread_id=?1",
            params![id, parent, ordinal],
        )?;
        Ok(thread)
    } else {
        insert(db, thread, id, now)
    }
}

// Native thread IDs stay private to each session. A side chat gets a bounded text digest once,
// including progress made between opening it and sending the first message.
pub(crate) fn context(db: &Connection, thread: &Value, text: String) -> Result<String> {
    if thread["lineage"]["sideChat"] != true {
        return Ok(text);
    }
    let parent = required(&thread["lineage"], "parentThreadId")?;
    let mut stmt=db.prepare("SELECT type,substr(json_extract(payload_json,CASE type WHEN 'command_execution' THEN '$.input' ELSE '$.text' END),1,512)
        FROM orchestration_v2_projection_turn_items WHERE thread_id=?1 AND parent_item_id IS NULL
        AND type IN ('user_message','assistant_message','command_execution') AND status NOT IN ('queued','cancelled')
        ORDER BY ordinal DESC,turn_item_id DESC LIMIT 1024")?;
    let mut data = stmt.query([parent])?;
    let header = "You are in a side chat beside the main thread. The main thread may still be running in the same worktree. Answer the user's questions; do not continue or redo the main thread's task.";
    let mut remaining = 8000 - header.len() - 128;
    let mut lines = Vec::new();
    while let Some(row) = data.next()? {
        let role = match row.get_ref(0)?.as_str()? {
            "user_message" => "User",
            "assistant_message" => "Assistant",
            _ => "Command",
        };
        let Some(raw) = row.get::<_, Option<String>>(1)? else {
            continue;
        };
        let compact = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        if compact.is_empty() {
            continue;
        }
        let mut line = format!(
            "- {role}: {}",
            compact.chars().take(240).collect::<String>()
        );
        if compact.chars().count() > 240 {
            line.push('…');
        }
        let size = line.encode_utf16().count() + 1;
        if size > remaining {
            lines.push("- Earlier items truncated.".into());
            break;
        }
        remaining -= size;
        lines.push(line);
    }
    let mut prefix = header.to_owned();
    if !lines.is_empty() {
        lines.reverse();
        prefix.push_str("\n\nMain thread activity since this side chat's starting point:\n");
        prefix.push_str(&lines.join("\n"));
    }
    Ok(format!("{prefix}\n\n{text}"))
}
