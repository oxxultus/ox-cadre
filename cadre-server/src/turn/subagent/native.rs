//! A provider child has an observable timeline but no independent Cadre run or credentials.
use super::*;

pub(super) fn status(
    db: &Connection,
    id: &str,
    task: &Value,
    events: &mut Vec<Event>,
) -> Result<()> {
    let root = json!({"threadId":id,"id":null,"rootNodeId":id,"status":task["status"],
        "startedAt":task["startedAt"],"completedAt":task["completedAt"],"nativeTaskRef":task["nativeTaskRef"]});
    node(db, &root, None, events)?;
    events.last_mut().unwrap().stream = Some(id.into());
    Ok(())
}

fn create(db: &Connection, task: &Value, id: &str, now: &str) -> Result<Value> {
    let parent = detail::thread(db, required(task, "threadId")?)?;
    let mut selection = parent["modelSelection"].clone();
    if let Some(model) = task["model"].as_str() {
        selection["model"] = json!(model);
    }
    let title = task["title"]
        .as_str()
        .and_then(|s| s.rsplit('/').next())
        .filter(|s| !s.trim().is_empty())
        .or_else(|| task["prompt"].as_str().filter(|s| !s.trim().is_empty()))
        .unwrap_or("Codex")
        .chars()
        .take(120)
        .collect::<String>();
    let child = json!({"id":id,"createdBy":"agent","creationSource":"provider","projectId":parent["projectId"],
        "title":title,"titleRenamed":false,"modelSelection":selection,"providerInstanceId":task["providerInstanceId"],
        "runtimeMode":parent["runtimeMode"],"interactionMode":parent["interactionMode"],
        "worktreePath":parent["worktreePath"],"branch":parent["branch"],"activeProviderThreadId":null,
        "lineage":{"parentThreadId":parent["id"],"rootThreadId":parent["lineage"]["rootThreadId"],"relationshipToParent":"subagent"},
        "forkedFrom":{"type":"node","nodeId":task["id"]},"pullRequests":[],"issues":[],
        "createdAt":now,"updatedAt":now,"archivedAt":null,"deletedAt":null,"settledAt":null,
        "settledOverride":null,"lastVisitedAt":null,"snoozedAt":null,"snoozedUntil":null});
    command::insert(db, child, id, now)
}

pub(super) fn observe(
    db: &Connection,
    task: &mut Value,
    first: bool,
    mut entries: Vec<SubagentEntry>,
    now: &str,
    events: &mut Vec<Event>,
) -> Result<()> {
    let start = events.len();
    if first {
        let id = Uuid::new_v4().to_string();
        events.push(Event::new(
            "thread.created",
            create(db, task, &id, now)?,
            None,
        ));
        task["childThreadId"] = json!(id);
    }
    let Some(id) = task["childThreadId"].as_str() else {
        return Ok(());
    };
    if entries.is_empty()
        && !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_messages WHERE thread_id=?1)",
            [id],
            |r| r.get::<_, bool>(0),
        )?
        && task["status"] == "completed"
        && let Some(result) = task["result"].as_str().filter(|s| !s.is_empty())
    {
        entries.push(SubagentEntry::Message {
            id: format!("result:{}", required(task, "id")?),
            text: result.into(),
        });
    }
    let mut known = std::collections::HashSet::new();
    if !first && !entries.is_empty() {
        let mut stmt=db.prepare_cached("SELECT json_extract(payload_json,'$.nativeItemRef.nativeId') FROM orchestration_v2_projection_turn_items WHERE thread_id=?1")?;
        known = stmt
            .query_map([id], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?;
    }
    for entry in entries {
        let key = match &entry {
            SubagentEntry::Message { id, .. } | SubagentEntry::Command { id, .. } => id,
        };
        if !known.insert(key.clone()) {
            continue;
        }
        let mut item = item_base(db, id, None, now)?;
        item["nodeId"] = json!(id);
        item["nativeItemRef"] = json!({"driver":"codex","nativeId":key,"strength":"strong"});
        item["status"] = json!("completed");
        match entry {
            SubagentEntry::Message { text, .. } => {
                let message = json!({"id":Uuid::new_v4(),"threadId":id,"runId":null,"nodeId":id,"role":"assistant",
                    "createdBy":"agent","creationSource":"provider","text":text,"streaming":false,"attachments":[],
                    "createdAt":now,"updatedAt":now});
                item["type"] = json!("assistant_message");
                item["messageId"] = message["id"].clone();
                item["text"] = json!(text);
                item["streaming"] = json!(false);
                save_message(db, message, item, true, None, events)?;
            }
            SubagentEntry::Command {
                input,
                output,
                exit_code,
                ..
            } => {
                item["type"] = json!("command_execution");
                item["input"] = json!(input);
                item["output"] = json!(output);
                if let Some(code) = exit_code {
                    item["exitCode"] = json!(code);
                    if code != 0 {
                        item["status"] = json!("failed")
                    }
                }
                save_item(db, &item, true)?;
                events.push(Event::new("turn-item.updated", item, None));
            }
        }
    }
    for event in &mut events[start..] {
        event.stream = Some(id.into())
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn native_child_replays_without_duplicates_or_a_writable_run() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path().canonicalize()?;
    let store = Store::editable(&dir)?;
    store.mutate_project(&json!({"type":"project.create","commandId":"create","projectId":"p","title":"Project","workspaceRoot":dir}))?;
    let launch = json!({"type":"thread.launch","commandId":"launch","threadId":"parent","projectId":"p","title":"Parent",
        "modelSelection":{"instanceId":"localCodex","model":"default"},"interactionMode":"default","runtimeMode":"approval-required",
        "workspaceStrategy":{"type":"root"},"initialMessage":{"messageId":"m","text":"parallel","attachments":[]}});
    let mut job = None;
    store.commit_thread("parent", Some(&launch), |db, now| {
        let (events, work) = begin(db, &launch, "parent", now, "localCodex", None, |_| true)?;
        job = work;
        Ok(events)
    })?;
    let job = job.unwrap();
    store.commit_thread("parent", None, |db, now| {
        advance(
            db,
            "parent",
            &job.run,
            now,
            Progress::Started {
                binding: "test",
                start: crate::turn::SessionStart {
                    session: "native",
                    driver: "codex",
                    sign_ins: &[],
                    steering: crate::turn::Steering::Images,
                },
            },
        )
    })?;
    for status in ["running", "completed", "completed"] {
        let done = status == "completed";
        let child = Subagent {
            native_id: "provider-child".into(),
            status,
            workflow: false,
            model: None,
            prompt: None,
            title: Some("/root/alpha".into()),
            result: done.then(|| "done".into()),
            transcript: if done {
                vec![SubagentEntry::Message {
                    id: "native-item".into(),
                    text: "done".into(),
                }]
            } else {
                vec![]
            },
        };
        store.commit_thread("parent", None, |db, now| save(db, &job, now, child, false))?;
    }
    let parent = store.bounded("parent".into(), None)?;
    let children = parent["projection"]["subagents"].as_array().unwrap();
    assert_eq!(children.len(), 1);
    let id = required(&children[0], "childThreadId")?;
    let page = store.bounded(id.to_owned(), None)?;
    let p = &page["projection"];
    assert_eq!(p["thread"]["lineage"]["parentThreadId"], "parent");
    assert_eq!(p["runs"], json!([]));
    assert_eq!(p["visibleTurnItems"].as_array().unwrap().len(), 1);
    assert_eq!(p["messages"][0]["text"], "done");
    assert_eq!(p["nodes"][0]["status"], "completed");
    assert_eq!(parent["projection"]["runs"][0]["status"], "running");
    let dispatch = json!({"type":"message.dispatch","threadId":id,"createdBy":"user","dispatchMode":{"type":"start_immediately"},"attachments":[],"text":"mutate","messageId":"other"});
    assert!(
        begin(
            &*store.connection()?,
            &dispatch,
            id,
            "2026-01-01T00:00:00Z",
            "localCodex",
            None,
            |_| true
        )
        .is_err()
    );
    Ok(())
}
