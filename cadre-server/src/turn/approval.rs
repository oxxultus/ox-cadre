use super::*;
use cadre_provider_core::PromptRequest;

pub(crate) fn open(
    db: &Connection,
    job: &Job,
    now: &str,
    key: &str,
    request: &PromptRequest,
) -> Result<Vec<Event>> {
    create(db, job, now, key, request, false)
}

pub(crate) fn open_message(
    db: &Connection,
    job: &Job,
    now: &str,
    questions: Vec<Value>,
) -> Result<Vec<Event>> {
    create(
        db,
        job,
        now,
        &Uuid::new_v4().to_string(),
        &PromptRequest::Questions(questions),
        true,
    )
}

fn create(
    db: &Connection,
    job: &Job,
    now: &str,
    key: &str,
    request: &PromptRequest,
    message: bool,
) -> Result<Vec<Event>> {
    let run = &job.run;
    let thread = &job.thread;
    ensure!(
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM cadre_acp_active WHERE run_id=?1 AND thread_id=?2)",
            [run, thread],
            |r| r.get::<_, bool>(0)
        )?,
        "Inactive approval"
    );
    let node_id = Uuid::new_v4().to_string();
    let mut item = new_item(db, thread, run, now)?;
    let (kind, node_kind) = match request {
        PromptRequest::Approval {
            kind,
            prompt,
            options,
        } => {
            item["requestKind"] = json!(kind);
            item["prompt"] = json!(prompt);
            let mut choices = vec![json!({"decision":"accept","label":"Allow once"})];
            if options.session {
                choices.push(
                    json!({"decision":"acceptForSession","label":"Always allow this session"}),
                );
            }
            if options.project_tool.is_some() {
                choices.push(json!({"decision":"acceptAlways","label":"Always allow in this project","scope":"project"}));
            } else if options.always {
                choices.push(json!({"decision":"acceptAlways","label":"Always allow"}));
            }
            choices.push(json!({"decision":"decline","label":"Decline"}));
            item["options"] = Value::Array(choices);
            (*kind, "approval_request")
        }
        PromptRequest::Questions(questions) => {
            item["questions"] = json!(questions);
            ("user_input", "user_input_request")
        }
    };
    item["type"] = json!(node_kind);
    item["requestId"] = json!(key);
    item["nodeId"] = json!(node_id);
    item["status"] = json!("waiting");
    item["completedAt"] = Value::Null;
    let node = json!({"id":node_id,"threadId":thread,"runId":run,"parentNodeId":null,"rootNodeId":node_id,
        "kind":node_kind,"status":"waiting","countsForRun":false,"providerThreadId":null,
        "providerTurnId":null,"nativeItemRef":null,"runtimeRequestId":key,"checkpointScopeId":null,"startedAt":now,"completedAt":null});
    let owner:Option<String>=db.query_row("SELECT json_extract(p.payload_json,'$.providerSessionId') FROM orchestration_v2_projection_provider_threads p
        JOIN orchestration_v2_projection_runs r USING(thread_id,provider_thread_id)
        WHERE r.thread_id=?1 AND r.run_id=?2",[thread,run],|r|r.get(0)).optional()?.flatten();
    let capability = if message {
        item["responseMode"] = json!("message");
        json!({"type":"message"})
    } else {
        json!({"type":"live","providerSessionId":owner.as_deref().unwrap_or(run),"supportsFeedback":false})
    };
    let runtime = json!({"id":key,"nodeId":node_id,"providerTurnId":null,"nativeRequestRef":null,"kind":kind,
        "status":"pending","responseCapability":capability,
        "createdAt":now,"resolvedAt":null});
    db.execute("INSERT INTO orchestration_v2_projection_nodes
        (node_id,thread_id,run_id,root_node_id,kind,status,runtime_request_id,started_at,payload_json)
        VALUES(?1,?2,?3,?1,?7,'waiting',?4,?5,?6)",params![node_id,thread,run,key,now,node.to_string(),node_kind])?;
    db.execute(
        "INSERT INTO orchestration_v2_projection_runtime_requests
        (runtime_request_id,thread_id,node_id,kind,status,created_at,payload_json)
        VALUES(?1,?2,?3,?4,'pending',?5,?6)",
        params![key, thread, node_id, kind, now, runtime.to_string()],
    )?;
    save_item(db, &item, true)?;
    touch(db, thread, now)?;
    Ok(events(run, node, runtime, item))
}

fn events(run: &str, node: Value, runtime: Value, item: Value) -> Vec<Event> {
    vec![
        Event::new("node.updated", node, Some(run)),
        Event::new("runtime-request.updated", runtime, Some(run)),
        Event::new("turn-item.updated", item, Some(run)),
    ]
}

pub(crate) fn declined(db: &Connection, job: &Job) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_nodes n
         JOIN orchestration_v2_projection_runtime_requests q USING(thread_id,node_id)
         WHERE n.thread_id=?1 AND n.run_id=?2 AND n.kind='approval_request'
         AND q.status='resolved' AND json_extract(q.payload_json,'$.decision') IN ('decline','cancel'))",
        [&job.thread, &job.run],
        |row| row.get(0),
    )?)
}

pub(crate) fn asked_by_message(db: &Connection, job: &Job) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_turn_items
        WHERE thread_id=?1 AND run_id=?2 AND type='user_input_request'
        AND json_extract(payload_json,'$.responseMode')='message')",
        [&job.thread, &job.run],
        |r| r.get(0),
    )?)
}

// Message questions outlive the provider turn. Resolve them in the same transaction as
// the ordinary user message so a failed send leaves the question available for retry.
pub(crate) fn answer_message(
    db: &Connection,
    thread: &str,
    input: &Value,
    now: &str,
) -> Result<Option<(Vec<Event>, Value)>> {
    let key = required(input, "requestId")?;
    let row: Option<(String,String)> = db.query_row("SELECT i.run_id,i.payload_json
        FROM orchestration_v2_projection_runtime_requests q
        JOIN orchestration_v2_projection_turn_items i ON i.thread_id=q.thread_id
          AND json_extract(i.payload_json,'$.nodeId')=q.node_id
        WHERE q.thread_id=?1 AND q.runtime_request_id=?2 AND q.kind='user_input' AND q.status='pending'
          AND json_extract(q.payload_json,'$.responseCapability.type')='message'
          AND i.type='user_input_request' AND i.status='waiting'",
        [thread,key], |r| Ok((r.get(0)?,r.get(1)?))).optional()?;
    let Some((run, raw)) = row else {
        return Ok(None);
    };
    command::allow_only(
        input,
        &[
            "requestId",
            "answers",
            "attachmentsByQuestionId",
            "createdBy",
            "creationSource",
            "modelSelection",
        ],
    )?;
    let item: Value = serde_json::from_str(&raw)?;
    let questions = item["questions"].as_array().context("Missing questions")?;
    let files = input
        .get("attachmentsByQuestionId")
        .map(|v| v.as_object().context("Invalid files"))
        .transpose()?;
    if let Some(files) = files {
        ensure!(
            files
                .keys()
                .all(|k| questions.iter().any(|q| q["id"] == *k)),
            "Unknown question"
        );
    }
    let events = close(db, thread, &run, now, Some((key, input)))?;
    let mut replies = vec![];
    let mut attachments = vec![];
    for q in questions {
        let id = required(q, "id")?;
        let answer = &input["answers"][id];
        let text = if let Some(list) = answer.as_array() {
            list.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        } else {
            answer.as_str().unwrap_or_default().to_owned()
        };
        let start = attachments.len();
        if let Some(values) = files.and_then(|m| m.get(id)) {
            attachments.extend_from_slice(values.as_array().context("Invalid attachments")?);
        }
        let title = required(q, "question")?;
        if text.trim().is_empty() {
            ensure!(attachments.len() > start, "Missing answer");
            replies.push(title.to_owned());
        } else {
            replies.push(format!("{title}\n{text}"));
        }
    }
    let mut text = replies.join("\n\n");
    // A provider-supplied question must never become a slash command or skill invocation.
    if text.starts_with(['/', '$']) {
        text.insert_str(0, "> ");
    }
    let mut message = json!({"type":"message.dispatch","commandId":input["commandId"],"threadId":thread,
        "messageId":format!("async-answer:{key}"),"createdBy":"user","text":text,
        "attachments":attachments,"dispatchMode":{"type":"start_immediately"},"deliveryIntent":"auto"});
    for field in ["modelSelection", "creationSource"] {
        if let Some(value) = input.get(field) {
            message[field] = value.clone();
        }
    }
    Ok(Some((events, message)))
}

pub(crate) fn dismiss(
    db: &Connection,
    thread: &str,
    input: &Value,
    now: &str,
) -> Result<Vec<Event>> {
    command::allow_only(input, &["requestId"])?;
    ensure!(
        crate::peers::handoff::writable(&detail::thread(db, thread)?),
        "Read-only thread"
    );
    let request = required(input, "requestId")?;
    let run:String=db.query_row("SELECT n.run_id FROM orchestration_v2_projection_runtime_requests q
        JOIN orchestration_v2_projection_nodes n ON n.thread_id=q.thread_id AND n.node_id=q.node_id
        WHERE q.thread_id=?1 AND q.runtime_request_id=?2 AND q.kind='user_input' AND q.status='pending'
        AND json_extract(q.payload_json,'$.responseCapability.type')='message'",
        [thread,request],|r|r.get(0))?;
    close(db, thread, &run, now, Some((request, input)))
}

pub(crate) fn close(
    db: &Connection,
    thread: &str,
    run: &str,
    now: &str,
    response: Option<(&str, &Value)>,
) -> Result<Vec<Event>> {
    let row:Option<(String,String,String)>=db.query_row("SELECT n.payload_json,q.payload_json,i.payload_json
        FROM orchestration_v2_projection_nodes n
        JOIN orchestration_v2_projection_runtime_requests q ON n.runtime_request_id=q.runtime_request_id AND q.thread_id=n.thread_id
        JOIN orchestration_v2_projection_turn_items i ON i.run_id=n.run_id AND i.thread_id=n.thread_id
            AND i.type=n.kind AND json_extract(i.payload_json,'$.requestId')=q.runtime_request_id
        WHERE n.thread_id=?1 AND n.run_id=?2 AND q.status='pending' AND n.kind IN ('approval_request','user_input_request') AND n.status='waiting'
        AND ((?3 IS NULL AND json_extract(q.payload_json,'$.responseCapability.type') IS NOT 'message') OR q.runtime_request_id=?3)",
        params![thread,run,response.map(|(id,_)|id)],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
    let Some((node, runtime, item)) = row else {
        ensure!(response.is_none(), "Approval expired");
        return Ok(vec![]);
    };
    let mut node: Value = serde_json::from_str(&node)?;
    let mut runtime: Value = serde_json::from_str(&runtime)?;
    let mut item: Value = serde_json::from_str(&item)?;
    let (status, resolved) = if let Some((id, input)) = response {
        ensure!(runtime["id"] == id, "Different request");
        if input["type"] == "thread.user-input.dismiss" {
            ensure!(
                runtime["kind"] == "user_input"
                    && runtime["responseCapability"]["type"] == "message",
                "Live question needs an answer"
            );
            runtime["decision"] = json!("cancel");
        } else if runtime["kind"] == "user_input" {
            let answers = input["answers"].as_object().context("Expected answers")?;
            let questions = item["questions"].as_array().context("Missing questions")?;
            ensure!(
                input["answers"].to_string().len() <= 32 * 1024
                    && answers
                        .keys()
                        .all(|key| questions.iter().any(|q| q["id"] == *key))
                    && answers.values().all(|v| v.is_string()
                        || v.as_array()
                            .is_some_and(|a| a.len() <= 32 && a.iter().all(Value::is_string))),
                "Invalid question answer"
            );
            runtime["answers"] = input["answers"].clone();
        } else {
            let decision = required(input, "decision")?;
            ensure!(
                decision == "cancel"
                    || item["options"]
                        .as_array()
                        .is_some_and(|opts| opts.iter().any(|o| o["decision"] == decision)),
                "Decision not offered"
            );
            runtime["decision"] = json!(decision);
        }
        (
            if runtime["decision"] == "cancel" {
                "cancelled"
            } else {
                "completed"
            },
            "resolved",
        )
    } else {
        ("cancelled", "cancelled")
    };
    runtime["status"] = json!(resolved);
    runtime["resolvedAt"] = json!(now);
    node["status"] = json!(status);
    node["completedAt"] = json!(now);
    item["status"] = json!(status);
    item["updatedAt"] = json!(now);
    item["completedAt"] = json!(now);
    db.execute("UPDATE orchestration_v2_projection_nodes SET payload_json=?1,status=?2,completed_at=?3 WHERE node_id=?4",
        params![node.to_string(),status,now,required(&node,"id")?])?;
    ensure!(db.execute("UPDATE orchestration_v2_projection_runtime_requests SET payload_json=?1,status=?2,resolved_at=?3 WHERE runtime_request_id=?4 AND status='pending'",
        params![runtime.to_string(),resolved,now,required(&runtime,"id")?])?==1,"Request expired");
    save_item(db, &item, false)?;
    touch(db, thread, now)?;
    Ok(events(run, node, runtime, item))
}
