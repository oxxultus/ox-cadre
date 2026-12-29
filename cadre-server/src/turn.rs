//! Durable text turns. Only the provider worker owning an active row may finish that run.
pub(crate) mod approval;
pub(crate) mod attempt;
mod context;
pub(crate) mod delegation;
pub(crate) mod output;
pub(crate) mod plan;
pub(crate) mod preparation;
pub(crate) mod provider_session;
mod provider_thread;
pub(crate) mod queue;
pub(crate) mod subagent;
use crate::{
    command::{self, Event, TextDelta, required},
    detail,
    store::Store,
};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Clone)]
pub struct Job {
    pub structured: bool,
    pub instance: String,
    pub project: String,
    pub switches: Value,
    pub disabled_skills: Vec<String>,
    pub requested_skills: Vec<String>,
    pub slash_command: Option<String>,
    pub thread: String,
    pub run: String,
    pub cwd: String,
    pub prompt: String,
    pub suggestions: bool,
    pub app_context: Value,
    pub attachments: Vec<Value>,
    pub model: String,
    pub mode: cadre_provider_core::RuntimeMode,
    pub plan: bool,
    pub options: command::ModelOptions,
    pub previous: Option<(String, String)>,
}

#[derive(Clone, Copy)]
pub enum Steering {
    Off,
    Text,
    Images,
}

pub struct SessionStart<'a> {
    pub session: &'a str,
    pub driver: &'a str,
    pub sign_ins: &'a [String],
    pub steering: Steering,
}

pub enum Progress<'a> {
    Started {
        binding: &'a str,
        start: SessionStart<'a>,
    },
    Text(&'a str),
    Completed(&'a str),
    Interrupted,
    Failed(&'static str),
}

fn touch(db: &Connection, id: &str, now: &str) -> Result<()> {
    db.execute(
        "UPDATE orchestration_v2_projection_threads SET updated_at=?2,
        payload_json=json_set(payload_json,'$.updatedAt',?2) WHERE thread_id=?1",
        params![id, now],
    )?;
    Ok(())
}

pub(crate) fn save_item(db: &Connection, item: &Value, insert: bool) -> Result<()> {
    let thread = required(item, "threadId")?;
    let run = if item["runId"].is_null()
        && insert
        && ((item["status"] == "completed"
            && matches!(
                item["type"].as_str(),
                Some("user_message" | "assistant_message")
            ))
            || (item["type"] == "command_execution"
                && item["nativeItemRef"]["driver"] == "codex"
                && matches!(item["status"].as_str(), Some("completed" | "failed"))))
    {
        None
    } else {
        Some(required(item, "runId")?)
    };
    let id = required(item, "id")?;
    let now = required(item, "updatedAt")?;
    let status = required(item, "status")?;
    if !insert {
        ensure!(db.execute("UPDATE orchestration_v2_projection_turn_items
            SET status=?1,updated_at=?2,payload_json=?3 WHERE turn_item_id=?4 AND thread_id=?5 AND run_id=?6",
            params![status,now,item.to_string(),id,thread,run])?==1,"Assistant item missing");
        return Ok(());
    }
    db.execute(
        "INSERT INTO orchestration_v2_projection_turn_items
        (turn_item_id,thread_id,run_id,ordinal,type,status,updated_at,payload_json,provider_thread_id)
        VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        params![
            id,
            thread,
            run,
            item["ordinal"].as_u64(),
            required(item, "type")?,
            status,
            now,
            item.to_string(),item["providerThreadId"].as_str()
        ],
    )?;
    // Backups have the upstream count triggers. New preview databases don't.
    if !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger'
        AND name='orchestration_v2_turn_item_counts_insert')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        db.execute(
            "INSERT INTO orchestration_v2_projection_turn_item_counts(thread_id,run_key,item_count)
            VALUES (?1,?2,1) ON CONFLICT(thread_id,run_key) DO UPDATE SET item_count=item_count+1",
            [thread, run.unwrap_or_default()],
        )?;
        db.execute(
            "INSERT INTO orchestration_v2_projection_thread_item_counts(thread_id,item_count)
            VALUES (?1,1) ON CONFLICT(thread_id) DO UPDATE SET item_count=item_count+1",
            [thread],
        )?;
    }
    Ok(())
}

pub(crate) fn new_item(db: &Connection, thread: &str, run: &str, now: &str) -> Result<Value> {
    item_base(db, thread, Some(run), now)
}

fn item_base(db: &Connection, thread: &str, run: Option<&str>, now: &str) -> Result<Value> {
    let ordinal: u64 = db.query_row(
        "SELECT coalesce(max(ordinal),0)+1 FROM orchestration_v2_projection_turn_items
        WHERE thread_id=?1",
        [thread],
        |r| r.get(0),
    )?;
    Ok(
        json!({"id":Uuid::new_v4().to_string(),"threadId":thread,"runId":run,"nodeId":null,
        "providerThreadId":null,"providerTurnId":null,"nativeItemRef":null,"parentItemId":null,
        "ordinal":ordinal,"title":null,"startedAt":now,"completedAt":now,"updatedAt":now}),
    )
}

fn save_message(
    db: &Connection,
    msg: Value,
    item: Value,
    insert: bool,
    delta: Option<TextDelta>,
    events: &mut Vec<Event>,
) -> Result<()> {
    let run = msg["runId"].as_str().map(str::to_owned);
    ensure!(
        run.is_some() || insert && msg["streaming"] == false && item["runId"].is_null(),
        "Missing run"
    );
    let id = required(&msg, "id")?;
    let thread = required(&msg, "threadId")?;
    let streaming = msg["streaming"] == true;
    let now = required(&msg, "updatedAt")?;
    if insert {
        db.execute(
            "INSERT INTO orchestration_v2_projection_messages
            (message_id,thread_id,run_id,role,streaming,created_at,updated_at,payload_json)
            VALUES(?1,?2,?3,?4,?5,?6,?6,?7)",
            params![
                id,
                thread,
                run,
                required(&msg, "role")?,
                streaming,
                now,
                msg.to_string()
            ],
        )?;
    } else {
        ensure!(
            db.execute(
                "UPDATE orchestration_v2_projection_messages
            SET streaming=?1,updated_at=?2,payload_json=?3
            WHERE message_id=?4 AND thread_id=?5 AND run_id=?6 AND role=?7",
                params![
                    streaming,
                    now,
                    msg.to_string(),
                    id,
                    thread,
                    run,
                    required(&msg, "role")?
                ]
            )? == 1,
            "Message missing"
        );
    }
    save_item(db, &item, insert)?;
    let mut message = Event::new("message.updated", msg, run.as_deref());
    let mut mirror = Event::new("turn-item.updated", item, run.as_deref());
    if let Some(delta) = delta {
        message.delta = Some(TextDelta::Mirrored);
        mirror.delta = Some(delta);
    }
    events.extend([message, mirror]);
    Ok(())
}

#[derive(Clone, Copy)]
pub(crate) enum Origin<'a> {
    Delegate(&'a Value),
    Completion(&'a Value),
    LaunchNotice(&'a Value),
    AgentForward(&'a Value),
    Continuation,
    Recovery(&'a Value),
    PullRequest(&'a crate::git::watch::Change),
    Workflow(&'a Value),
    Scheduled(&'a Value),
    Mcp(&'a crate::peers::tools::Caller),
}

fn launch(
    origin: Option<Origin<'_>>,
    db: &Connection,
    input: &Value,
    id: &str,
    now: &str,
    events: &mut Vec<Event>,
) -> Result<Value> {
    command::allow_only(
        input,
        &[
            "projectId",
            "title",
            "generateTitle",
            "creationSource",
            "modelSelection",
            "runtimeMode",
            "interactionMode",
            "workspaceStrategy",
            "initialMessage",
            "reuseExistingThread",
        ],
    )?;
    let strategy = &input["workspaceStrategy"];
    ensure!(
        input
            .get("reuseExistingThread")
            .is_none_or(Value::is_boolean),
        "Invalid thread reuse request"
    );
    let folder = match required(strategy, "type")? {
        "root" => {
            command::allow_only(strategy, &["type", "branch"])?;
            None
        }
        "existing_worktree" => {
            command::allow_only(strategy, &["type", "branch", "worktreePath"])?;
            Some(required(strategy, "worktreePath")?)
        }
        _ => bail!("Unsupported workspace strategy"),
    };
    let create = json!({"projectId":input["projectId"],"title":input["title"],
        "createdBy":"user","creationSource":input.get("creationSource").cloned().unwrap_or(json!("web")),
        "modelSelection":input["modelSelection"],"runtimeMode":input["runtimeMode"],
        "interactionMode":input["interactionMode"],"branch":strategy["branch"],"worktreePath":folder});
    let (kind, mut thread) = if input["reuseExistingThread"] == true {
        (
            "thread.metadata-updated",
            command::reuse(db, &create, id, now)?,
        )
    } else {
        ("thread.created", command::create(db, &create, id, now)?)
    };
    if let Some(Origin::Mcp(caller)) = origin
        && !caller.link.is_null()
    {
        thread["linkOrigin"] = caller.link.clone();
    }
    if let Some(Origin::Mcp(caller)) = origin {
        if let Some(pr) = &caller.review {
            crate::git::change_link(&mut thread, pr, now)?;
            if let Some(link) = thread["pullRequests"].as_array_mut().and_then(|rows| {
                rows.iter_mut()
                    .find(|l| l["number"] == pr["number"] && l["repository"] == pr["repository"])
            }) {
                link["reviewTarget"] = json!(true);
            }
        }
        if let Some(delegated) = &caller.delegated {
            thread["delegatedFrom"] = delegated.clone();
        }
    }
    if matches!(origin, Some(Origin::Mcp(_))) {
        thread["createdBy"] = json!("agent");
        thread["creationSource"] = json!("mcp");
    }
    if let Some(Origin::Delegate(request)) = origin {
        let parent = delegation::validate(db, request)?;
        ensure!(
            parent["projectId"] == thread["projectId"],
            "Task project changed"
        );
        if request.get("workspaceStrategy").is_none() {
            thread["worktreePath"] = parent["worktreePath"].clone();
            thread["branch"] = parent["branch"].clone();
        } else if request["workspaceStrategy"]["type"] == "root"
            && thread["worktreePath"].is_string()
        {
            anyhow::bail!("A scratch project has no shared project root");
        }
        thread["lineage"] = json!({"parentThreadId":parent["id"],"rootThreadId":parent["lineage"]["rootThreadId"],"relationshipToParent":"subagent"});
        thread["createdBy"] = request["createdBy"].clone();
        thread["creationSource"] = request["creationSource"].clone();
        if let Some(profile) = parent.get("agentProfile") {
            thread["agentProfile"] = profile.clone();
        }
        if let Some(overrides) = parent.get("toolOverrides") {
            thread["toolOverrides"] = overrides.clone();
        }
    }
    if let Some(Origin::Workflow(meta)) = origin {
        thread["lineage"]["workflowStep"] = json!(true);
        thread["workflowRun"] = meta["origin"].clone();
        if meta["agentProfile"].is_object() {
            thread["agentProfile"] = meta["agentProfile"].clone();
        }
    }
    if matches!(
        origin,
        Some(Origin::Mcp(_) | Origin::Delegate(_) | Origin::Workflow(_))
    ) {
        db.execute(
            "UPDATE orchestration_v2_projection_threads SET payload_json=?2 WHERE thread_id=?1",
            params![id, thread.to_string()],
        )?;
    }
    events.push(Event::new(kind, thread.clone(), None));
    Ok(thread)
}

fn modes(thread: &Value) -> Value {
    json!({"runtimeMode":thread["runtimeMode"],"interactionMode":thread["interactionMode"]})
}

// Change the saved modes only when a turn actually starts. Active tools keep the
// grants of their own worker, including while a queued message awaits steering.
fn apply_modes(
    db: &Connection,
    thread: &mut Value,
    requested: &Value,
    now: &str,
    events: &mut Vec<Event>,
) -> Result<()> {
    if modes(thread) == *requested {
        return Ok(());
    }
    let runtime = required(requested, "runtimeMode")?;
    let interaction = required(requested, "interactionMode")?;
    let event = if thread["runtimeMode"] != runtime {
        "thread.runtime-mode-updated"
    } else {
        "thread.interaction-mode-updated"
    };
    thread["runtimeMode"] = json!(runtime);
    thread["interactionMode"] = json!(interaction);
    thread["updatedAt"] = json!(now);
    ensure!(db.execute("UPDATE orchestration_v2_projection_threads SET runtime_mode=?2,interaction_mode=?3,updated_at=?4,payload_json=?5
        WHERE thread_id=?1 AND deleted_at IS NULL",
        params![required(thread,"id")?,runtime,interaction,now,thread.to_string()])? == 1, "Thread unavailable");
    events.push(Event::new(event, thread.clone(), None));
    Ok(())
}

pub fn begin(
    db: &Connection,
    input: &Value,
    id: &str,
    now: &str,
    instance: &str,
    origin: Option<Origin<'_>>,
    allows_model: impl FnOnce(&str) -> bool,
) -> Result<(Vec<Event>, Option<Job>)> {
    let mut events = Vec::new();
    let (mut thread, message) = if input["type"] == "thread.launch" {
        let thread = launch(origin, db, input, id, now, &mut events)?;
        let Some(message) = input.get("initialMessage") else {
            return Ok((events, None));
        };
        ensure!(
            message
                .as_object()
                .is_some_and(|o| o.keys().all(|key| matches!(
                    key.as_str(),
                    "text" | "messageId" | "attachments" | "context" | "outputSchema"
                ))),
            "Unsupported initial message"
        );
        (thread, message)
    } else {
        command::allow_only(
            input,
            &[
                "guestMessageId",
                "messageId",
                "createdBy",
                "creationSource",
                "text",
                "attachments",
                "modelSelection",
                "turnModes",
                "manualContinuationOfRunId",
                "sourcePlanRef",
                "freshContext",
                "deliveryIntent",
                "dispatchMode",
                "titleSeed",
                "context",
                "outputSchema",
                "explicitQueue",
            ],
        )?;
        ensure!(
            input["type"] == "message.dispatch"
                && input["createdBy"] == "user"
                && (input["dispatchMode"] == json!({"type":"start_immediately"})
                    || input["dispatchMode"] == json!({"type":"queue_after_active"})
                    || input["dispatchMode"]["type"] == "defer_start"
                    || matches!(
                        input["dispatchMode"]["type"].as_str(),
                        Some("steer_active" | "restart_active")
                    ) && input["dispatchMode"]["targetRunId"].is_string())
                && input.get("explicitQueue").is_none_or(|v| v == true)
                && input
                    .get("deliveryIntent")
                    .is_none_or(|v| matches!(v.as_str(), Some("auto" | "steer" | "restart"))),
            "Unsupported delivery mode"
        );
        (detail::thread(db, id)?, input)
    };
    ensure!(
        (crate::peers::handoff::writable(&thread) || matches!(origin, Some(Origin::Mcp(_))))
            && thread["archivedAt"].is_null()
            && (thread["forkedFrom"].is_null() || thread["forkedFrom"]["type"] == "run")
            && thread["providerInstanceId"] == instance
            && cadre_provider_core::RuntimeMode::parse(required(&thread, "runtimeMode")?).is_ok()
            && matches!(thread["interactionMode"].as_str(), Some("default" | "plan"))
            && input
                .get("modelSelection")
                .is_none_or(|m| *m == thread["modelSelection"]),
        "Unsupported thread configuration"
    );
    let model = required(&thread["modelSelection"], "model")?;
    ensure!(allows_model(model), "Unknown model");
    let source = input
        .get("creationSource")
        .and_then(Value::as_str)
        .unwrap_or("web");
    ensure!(matches!(source, "web" | "mobile"), "Invalid message source");
    let owner = match origin {
        Some(Origin::Mcp(c)) => Some(c.session()),
        _ => None,
    };
    let mut attachments = crate::assets::claim_owned(db, &message["attachments"], owner)?;
    let guest = if let Some(id) = input.get("guestMessageId") {
        ensure!(
            attachments.is_empty()
                && input.get("context").is_none()
                && input.get("sourcePlanRef").is_none(),
            "Cannot add content to a guest message"
        );
        let (guest, guest_files) = crate::guest::approve(
            db,
            &mut thread,
            id.as_str().context("Invalid guest message")?,
            now,
            &mut events,
        )?;
        attachments = guest_files;
        Some(guest)
    } else {
        None
    };
    let guest_text = guest.as_ref().map(|g| {
        format!(
            "Message from guest {}, sent by the owner:\n\n{}",
            g["name"].as_str().unwrap_or("Guest"),
            g["text"].as_str().unwrap_or_default()
        )
    });
    let text = guest_text
        .as_deref()
        .or_else(|| message["text"].as_str())
        .filter(|s| (!s.trim().is_empty() || !attachments.is_empty()) && s.len() <= 64 * 1024)
        .context("Invalid prompt")?;
    let message_id = match message.get("messageId") {
        None if input["type"] == "thread.launch" => Uuid::new_v4().to_string(),
        _ => required(message, "messageId")?.to_owned(),
    };
    let pending = if input["dispatchMode"]["type"] == "queue_after_active"
        || (input["dispatchMode"]["type"] == "start_immediately"
            && matches!(input["deliveryIntent"].as_str(), Some("auto" | "steer")))
    {
        queue::position(db, id)?
    } else {
        None
    };
    if pending.is_none() {
        let manual = input.get("manualContinuationOfRunId").is_some();
        command::ensure_idle_or_held(db, id, manual)?;
        if let Some(requested) = input.get("turnModes") {
            if manual {
                queue::limit_permissions(db, &thread, &requested["runtimeMode"], &mut events)?;
            }
            apply_modes(db, &mut thread, requested, now, &mut events)?;
        }
    }
    let ordinal: u64 = db.query_row(
        "SELECT coalesce(max(ordinal),0)+1 FROM orchestration_v2_projection_runs
        WHERE thread_id=?1",
        [id],
        |r| r.get(0),
    )?;
    let run = Uuid::new_v4().to_string();
    let mut record = json!({"id":run,"threadId":id,"ordinal":ordinal,"providerInstanceId":instance,
        "modelSelection":thread["modelSelection"],"providerThreadId":null,"userMessageId":message_id,
        "rootNodeId":null,"activeAttemptId":null,"status":"starting","requestedAt":now,
        "startedAt":null,"completedAt":null,"checkpointId":null,"contextHandoffId":null});
    if input.get("manualContinuationOfRunId").is_some() {
        let previous = required(input, "manualContinuationOfRunId")?;
        // Match the client's latest executed run even when held turns ran out of order.
        ensure!(
            origin.is_none()
                && input["dispatchMode"]["type"] == "start_immediately"
                && input.get("deliveryIntent").is_none()
                && input["freshContext"] != true
                && db.query_row(
                    "SELECT run_id=?2 AND status='interrupted' FROM orchestration_v2_projection_runs
                     WHERE thread_id=?1 AND status!='queued'
                       AND NOT (status='cancelled' AND json_extract(payload_json,'$.startedAt') IS NULL)
                     ORDER BY julianday(completed_at) DESC, ordinal DESC LIMIT 1",
                    [id, previous],
                    |row| row.get::<_, bool>(0),
                )?,
            "Invalid continuation"
        );
        record["manualContinuationOfRunId"] = json!(previous);
    }
    if let Some(Origin::Delegate(request)) = origin {
        record["delegatedTaskId"] = request["taskId"].clone();
    }
    if let Some(Origin::Recovery(recovery)) = origin {
        record["usageLimitContinuationOfRunId"] = recovery["runId"].clone();
    }
    if let Some(fresh) = input.get("freshContext") {
        ensure!(fresh.is_boolean(), "Invalid fresh context flag");
        record["freshContext"] = fresh.clone();
    }
    if let Some(reference) = input.get("sourcePlanRef") {
        ensure!(
            pending.is_none() && thread["interactionMode"] == "default",
            "Implement the plan in an idle chat"
        );
        events.push(plan::implement(db, id, reference)?);
        record["sourcePlanRef"] = json!({"planId":reference["planId"],"threadId":id});
    }
    if let Some(schema) = message.get("outputSchema") {
        ensure!(
            !text.trim_start().starts_with(['/', '$']) && input.get("guestMessageId").is_none(),
            "Unsupported output request"
        );
        crate::requests::output::validator(schema)?;
        record["outputSchema"] = schema.clone();
    }
    let deferred = input["dispatchMode"]["type"] == "defer_start";
    if deferred {
        ensure!(
            input.get("deliveryIntent").is_none() && input.get("explicitQueue").is_none(),
            "Invalid deferred delivery"
        );
        record["status"] = json!("preparing");
        if let Some(strategy) = input["dispatchMode"].get("workspaceStrategy") {
            ensure!(
                matches!(
                    strategy["type"].as_str(),
                    Some("root" | "worktree" | "existing_worktree")
                ),
                "Invalid workspace preparation"
            );
            record["workspacePreparation"] = strategy.clone();
        }
    }
    if let Some((position, held)) = pending {
        record["queuedModes"] = input
            .get("turnModes")
            .cloned()
            .unwrap_or_else(|| modes(&thread));
        record["status"] = json!("queued");
        record["queuePosition"] = json!(position);
        record["queueHeld"] = json!(held);
        if input["explicitQueue"] == true {
            record["explicitQueue"] = json!(true);
        }
    }
    db.execute(
        "INSERT INTO orchestration_v2_projection_runs
        (run_id,thread_id,ordinal,provider,provider_instance_id,status,requested_at,payload_json)
        VALUES(?1,?2,?3,?4,?4,?5,?6,?7)",
        params![
            run,
            id,
            ordinal,
            instance,
            required(&record, "status")?,
            now,
            record.to_string()
        ],
    )?;
    events.push(Event::new("run.created", record, Some(&run)));
    let mut msg = json!({"id":message_id,"threadId":id,"runId":run,"nodeId":null,"role":"user","text":text,
        "createdBy":"user","creationSource":source,"streaming":false,"attachments":attachments,"createdAt":now,"updatedAt":now});
    let mut item = new_item(db, id, &run, now)?;
    item.as_object_mut().unwrap().extend(json!({"type":"user_message","status":"completed",
        "messageId":message_id,"createdBy":"user","creationSource":source,"inputIntent":"turn_start",
        "text":text,"attachments":attachments}).as_object().unwrap().clone());
    context::bind(message, &mut msg, &mut item)?;
    if let Some(guest) = guest {
        msg["context"] = json!({"version":1,"records":[],"guest":guest});
        item["context"] = msg["context"].clone();
    }
    if matches!(
        origin,
        Some(Origin::PullRequest(_) | Origin::Continuation | Origin::Recovery(_))
    ) {
        for value in [&mut msg, &mut item] {
            value["createdBy"] = json!("system");
            value["creationSource"] = json!("server");
        }
    }
    if matches!(origin, Some(Origin::Mcp(_))) {
        for value in [&mut msg, &mut item] {
            value["createdBy"] = json!("agent");
            value["creationSource"] = json!("mcp");
        }
    }
    if let Some(Origin::Delegate(request)) = origin {
        for value in [&mut msg, &mut item] {
            value["createdBy"] = request["createdBy"].clone();
            value["creationSource"] = request["creationSource"].clone();
        }
    }
    if let Some(Origin::Completion(task) | Origin::LaunchNotice(task)) = origin {
        msg["createdBy"] = json!("system");
        msg["creationSource"] = json!("server");
        msg["notification"] = json!({"source":{"kind":"subagent","childThreadId":task["childThreadId"]},"sourceRunId":task["runId"],"outcome":task["status"],"summary":format!("Delegated task {}",task["status"])});
        if task["remoteChild"].is_object() {
            msg["notification"]["source"] = json!({"kind":"subagent"});
        }
        if matches!(origin, Some(Origin::LaunchNotice(_))) {
            msg["notification"] = task["notification"].clone();
        }
        item["type"] = json!("notification");
        for key in [
            "messageId",
            "inputIntent",
            "attachments",
            "text",
            "createdBy",
            "creationSource",
        ] {
            item.as_object_mut().unwrap().remove(key);
        }
        item.as_object_mut()
            .unwrap()
            .extend(msg["notification"].as_object().unwrap().clone());
        item["detail"] = task["result"]
            .as_str()
            .map(|v| json!(v))
            .unwrap_or_else(|| json!(""));
        if matches!(origin, Some(Origin::Completion(_))) {
            msg["delegatedCompletion"] =
                json!({"parentRunId":task["runId"],"generation":1,"taskIds":[task["id"]]});
        }
    }
    if let Some(Origin::Scheduled(task)) = origin {
        let task = required(task, "id")?;
        msg["scheduledTaskId"] = json!(task);
        item["scheduledTaskId"] = json!(task);
    }
    let step_run = deferred.then(|| run.clone());
    let work = if pending.is_some() {
        if item["type"] == "user_message" {
            item["inputIntent"] = json!("queued_turn");
        }
        item["status"] = json!("pending");
        item["completedAt"] = Value::Null;
        db.execute(
            "INSERT INTO cadre_acp_queue(thread_id,run_id) VALUES(?1,?2)",
            [id, &run],
        )?;
        None
    } else if deferred {
        activate(db, id, &run)?;
        None
    } else {
        activate(db, id, &run)?;
        Some(prepare_job(
            db,
            &thread,
            &msg,
            run,
            input["type"] == "thread.launch",
            input["freshContext"] == true,
        )?)
    };
    save_message(db, msg, item, true, None, &mut events)?;
    if let Some(run) = step_run {
        preparation::begin_step(db, id, &run, now, &mut events)?;
    }
    touch(db, id, now)?;
    Ok((events, work))
}

fn activate(db: &Connection, id: &str, run: &str) -> Result<()> {
    db.execute(
        "INSERT INTO cadre_acp_active(thread_id,run_id,reply_id) VALUES(?1,?2,?3)",
        params![id, run, Uuid::new_v4().to_string()],
    )?;
    Ok(())
}

// Restored history and side-chat context can precede the user's command in Job.prompt.
pub(crate) fn requested_skills(message: &Value) -> Vec<String> {
    // Pasted mentions can arrive as plain text without composer records.
    let mut tokens = message["text"]
        .as_str()
        .unwrap_or_default()
        .split_whitespace();
    let command = tokens
        .next()
        .and_then(|token| token.strip_prefix(['$', '/']))
        .filter(|name| !name.is_empty());
    let mentions = tokens
        .map_while(|token| token.strip_prefix('$').filter(|name| !name.is_empty()))
        .take_while(|_| command.is_some());
    message["context"]["records"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| v["kind"] == "skill")
        .filter_map(|v| v["name"].as_str())
        .chain(command)
        .chain(mentions)
        .map(str::to_owned)
        .collect()
}

fn prepare_job(
    db: &Connection,
    thread: &Value,
    message: &Value,
    run: String,
    creating: bool,
    fresh: bool,
) -> Result<Job> {
    let id = required(thread, "id")?;
    let cwd: String = db.query_row(
        "SELECT workspace_root FROM projection_projects
       WHERE project_id=?1 AND deleted_at IS NULL AND archived_at IS NULL",
        [required(thread, "projectId")?],
        |r| r.get(0),
    )?;
    let cwd = crate::project::managed::cwd(db, thread, cwd, creating)?;
    // Set this when the run actually starts. A cancelled queue entry must not affect
    // the active conversation, and a failed start must not resurrect earlier context.
    if fresh {
        db.execute(
            "INSERT OR IGNORE INTO cadre_acp_resets(thread_id) VALUES(?1)",
            [id],
        )?;
    }
    let reset: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM cadre_acp_resets WHERE thread_id=?1)",
        [id],
        |r| r.get(0),
    )?;
    let previous = db
        .query_row(
            "SELECT binding,native_id FROM cadre_acp_sessions WHERE thread_id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let imported = if reset || previous.is_some() {
        None
    } else if let Some(history) = detail::history::portable(db, thread, &run)? {
        Some(history)
    } else if id.starts_with("thread:import:") {
        db.query_row(
            "SELECT history FROM cadre_peer_imports WHERE thread_id=?1",
            [id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
    } else {
        None
    };
    // Never silently drop an imported provider's conversation context.
    if !reset && previous.is_none() && imported.is_none() {
        ensure!(
            !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_messages
            WHERE thread_id=?1 AND role='assistant')",
                [id],
                |r| r.get::<_, bool>(0)
            )?,
            "No provider binding"
        );
    }
    let text = message["text"].as_str().context("Missing prompt")?;
    let text = context::expand(text, &message["context"])?;
    let text = command::transfer::prompt(db, thread, text, reset)?;
    let mut attachments = message["attachments"]
        .as_array()
        .context("Missing attachments")?
        .clone();
    let text = if let Some(history) = imported.filter(|s| s != "[]") {
        for mut prior in serde_json::from_str::<Vec<Value>>(&history)? {
            if let Some(files) = prior.get_mut("attachments").and_then(Value::as_array_mut) {
                attachments.append(files);
            }
        }
        format!(
            "[Prior user and assistant messages from the linked chat, as JSON]\n{history}\n\n{text}"
        )
    } else if !reset && previous.is_none() {
        command::side_chat::context(db, thread, text)?
    } else {
        text
    };
    let prompt = if message["scheduledTaskId"].is_string()
        && !text.trim_start().starts_with(['/', '$'])
    {
        format!(
            "[T3 Code: scheduled task {} sent this prompt, not the user typing in this chat.]\n\n{text}",
            message["scheduledTaskId"]
        )
    } else {
        text
    };
    let schema:Option<String>=db.query_row("SELECT json_extract(payload_json,'$.outputSchema') FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2",params![id,run],|r|r.get(0))?;
    let structured = schema.is_some() || crate::requests::output::target(db, id, &run)?.is_some();
    let prompt = if let Some(schema) = schema {
        format!(
            "{prompt}\n\nA program reads the result of this turn, not a person.\nWhen the work is done, call the `t3_submit_output` tool once with `json` set to JSON text matching this JSON Schema:\n{schema}\nIf you could not finish, still submit, with the fields that say so. A rejected submission names what did not fit: correct it and submit again."
        )
    } else {
        prompt
    };
    Ok(Job {
        structured,
        instance: required(thread, "providerInstanceId")?.to_owned(),
        project: required(thread, "projectId")?.to_owned(),
        switches: crate::workflows::access::switches(db, thread)?,
        disabled_skills: Vec::new(),
        requested_skills: requested_skills(message),
        slash_command: message["text"]
            .as_str()
            .map(str::trim)
            .filter(|s| {
                !structured
                    && attachments.is_empty()
                    && s.starts_with('/')
                    && message["context"]["records"]
                        .as_array()
                        .is_none_or(Vec::is_empty)
            })
            .map(str::to_owned),
        thread: id.to_owned(),
        run,
        cwd,
        app_context: if reset {
            Value::Null
        } else {
            crate::provider::apps::context(db, id)?
        },
        suggestions: message["createdBy"] == "user"
            && matches!(message["creationSource"].as_str(), Some("web" | "mobile"))
            && !message["scheduledTaskId"].is_string()
            && !thread["lineage"]["parentThreadId"].is_string()
            && !prompt.trim_start().starts_with("/compact"),
        prompt,
        attachments,
        plan: thread["interactionMode"] == "plan",
        mode: cadre_provider_core::RuntimeMode::parse(required(thread, "runtimeMode")?)?,
        model: required(&thread["modelSelection"], "model")?.to_owned(),
        options: command::model_options(&thread["modelSelection"])?,
        previous: previous.filter(|_| !reset),
    })
}

fn reply(
    db: &Connection,
    id: &str,
    run: &str,
    now: &str,
    status: &str,
    text: Option<&str>,
    events: &mut Vec<Event>,
) -> Result<()> {
    let (reply,old):(String,Option<String>)=db.query_row("SELECT a.reply_id,i.payload_json FROM cadre_acp_active a
        LEFT JOIN orchestration_v2_projection_turn_items i ON i.thread_id=a.thread_id AND i.run_id=a.run_id
        AND i.type='assistant_message' AND json_extract(i.payload_json,'$.messageId')=a.reply_id
        WHERE a.thread_id=?1 AND a.run_id=?2",[id,run],
        |r|Ok((r.get(0)?,r.get(1)?)))?;
    if old.is_none() && text.is_none() {
        return Ok(());
    }
    let mut item = match old.as_deref() {
        Some(raw) => serde_json::from_str(raw)?,
        None => new_item(db, id, run, now)?,
    };
    let streaming = status == "running";
    let delta = if streaming
        && item["streaming"] == true
        && let Some(before) = item["text"].as_str()
        && let Some(chunk) = text.and_then(|next| next.strip_prefix(before))
    {
        // JavaScript clients index strings by UTF-16 code unit.
        Some(TextDelta::Append {
            offset: before.encode_utf16().count(),
            chunk: chunk.to_owned(),
        })
    } else {
        None
    };
    if let Some(text) = text {
        item["text"] = json!(text);
    }
    item["type"] = json!("assistant_message");
    item["status"] = json!(status);
    item["messageId"] = json!(reply);
    item["streaming"] = json!(streaming);
    item["updatedAt"] = json!(now);
    item["completedAt"] = if streaming { Value::Null } else { json!(now) };
    let msg = json!({"id":reply,"threadId":id,"runId":run,"nodeId":null,"role":"assistant",
        "createdBy":"agent","creationSource":"provider","text":item["text"],"streaming":streaming,
        "attachments":[],"createdAt":item["startedAt"],"updatedAt":now});
    save_message(db, msg, item, old.is_none(), delta, events)
}

pub(crate) fn finish_message(
    db: &Connection,
    id: &str,
    run: &str,
    now: &str,
    text: &str,
) -> Result<Vec<Event>> {
    let mut events = Vec::new();
    if !text.is_empty() {
        reply(db, id, run, now, "completed", Some(text), &mut events)?;
        db.execute(
            "UPDATE cadre_acp_active SET reply_id=?3 WHERE thread_id=?1 AND run_id=?2",
            params![id, run, Uuid::new_v4().to_string()],
        )?;
    }
    Ok(events)
}

pub fn advance(
    db: &Connection,
    id: &str,
    run: &str,
    now: &str,
    progress: Progress<'_>,
) -> Result<Vec<Event>> {
    let raw: String = db.query_row(
        "SELECT r.payload_json FROM orchestration_v2_projection_runs r
        JOIN cadre_acp_active a ON a.run_id=r.run_id AND a.thread_id=r.thread_id
        WHERE r.thread_id=?1 AND r.run_id=?2 AND r.status IN ('preparing','starting','running')",
        [id, run],
        |r| r.get(0),
    )?;
    let mut record: Value = serde_json::from_str(&raw)?;
    let mut events = vec![];
    let status = match progress {
        Progress::Started { binding, start } => {
            ensure!(record["status"] == "starting", "Already started");
            let session = start.session;
            provider_thread::start(db, &mut record, now, start, &mut events)?;
            db.execute("INSERT INTO cadre_acp_sessions(thread_id,binding,native_id) VALUES(?1,?2,?3)
                ON CONFLICT(thread_id) DO UPDATE SET binding=excluded.binding,native_id=excluded.native_id",
                [id,binding,session])?;
            db.execute("DELETE FROM cadre_acp_resets WHERE thread_id=?1", [id])?;
            record["startedAt"] = json!(now);
            "running"
        }
        Progress::Text(text) => {
            ensure!(record["status"] == "running", "Not running");
            reply(db, id, run, now, "running", Some(text), &mut events)?;
            return Ok(events);
        }
        Progress::Completed(text) => {
            ensure!(record["status"] == "running", "Not running");
            if !text.is_empty() {
                reply(db, id, run, now, "completed", Some(text), &mut events)?;
            }
            "completed"
        }
        Progress::Interrupted | Progress::Failed(_) => {
            let status = if matches!(progress, Progress::Interrupted) {
                "interrupted"
            } else {
                "failed"
            };
            reply(db, id, run, now, status, None, &mut events)?;
            if let Progress::Failed(message) = progress {
                let mut error = new_item(db, id, run, now)?;
                error["type"] = json!("error");
                error["status"] = json!("failed");
                error["failure"] = json!({"class":"provider_error","message":message,"code":null,"retryable":null});
                save_item(db, &error, true)?;
                events.push(Event::new("turn-item.updated", error, Some(run)));
            }
            status
        }
    };
    touch(db, id, now)?;
    if status != "running" {
        crate::requests::cancel(db, run, now, &mut events)?;
        events.extend(approval::close(db, id, run, now, None)?);
        events.extend(output::interrupt(db, id, run, now)?);
        db.execute(
            "DELETE FROM cadre_acp_active WHERE thread_id=?1 AND run_id=?2",
            [id, run],
        )?;
        record["completedAt"] = json!(now);
    }
    let was_starting = record["status"] == "starting";
    record["status"] = json!(status);
    if status == "running" {
        attempt::start(db, &mut record, &mut events)?;
    } else {
        attempt::finish(db, &record, &mut events)?;
    }
    if was_starting {
        delegation::accept(db, &record, now, &mut events)?;
    }
    if status != "running" {
        queue::clear_steering(db, id, run, &mut events)?;
        provider_thread::finish(db, &record, now, &mut events)?;
        subagent::finish(db, &record, now, &mut events)?;
        delegation::finished(db, &record, now, &mut events)?;
    }
    db.execute(
        "UPDATE orchestration_v2_projection_runs SET status=?1,completed_at=?2,payload_json=?3,provider_thread_id=json_extract(?3,'$.providerThreadId')
        WHERE run_id=?4 AND thread_id=?5",
        params![
            status,
            record["completedAt"].as_str(),
            record.to_string(),
            run,
            id
        ],
    )?;
    events.push(Event::new("run.updated", record, Some(run)));
    if matches!(status, "interrupted" | "failed") {
        queue::hold(db, id, &mut events)?;
    }
    Ok(events)
}

impl Store {
    pub fn recover_turns(&self) -> Result<()> {
        if !self.can_edit() {
            return Ok(());
        }
        // A post-crash working tree no longer represents the end of the interrupted turn.
        self.connection()?
            .execute("DELETE FROM cadre_checkpoint_pending", [])?;
        let interrupted = {
            let db = self.connection()?;
            let mut q = db.prepare("SELECT thread_id,run_id FROM cadre_acp_active")?;
            q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let queued = {
            let db = self.connection()?;
            let mut q = db.prepare("SELECT DISTINCT thread_id FROM cadre_acp_queue")?;
            q.query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        for (id, run) in interrupted {
            self.commit_thread(&id, None, |tx, now| {
                advance(tx, &id, &run, now, Progress::Interrupted)
            })?;
        }
        for id in queued {
            queue::hold_remaining(self, &id)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_preserves_partial_text_without_replaying_a_prompt() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().canonicalize()?;
        let store = Store::editable(&dir)?;
        store.mutate_project(
            &json!({"type":"project.create","commandId":"create","projectId":"p",
            "title":"Project","workspaceRoot":dir}),
        )?;
        let input = json!({"type":"thread.launch","commandId":"launch","threadId":"t","projectId":"p",
            "title":"Test","modelSelection":{"instanceId":"acp","model":"default"},
            "interactionMode":"default","runtimeMode":"approval-required","workspaceStrategy":{"type":"root"},
            "initialMessage":{"messageId":"m","text":"질문","attachments":[],"outputSchema":{"type":"integer"}}});
        let mut work = None;
        let original = store.commit_thread("t", Some(&input), |db, now| {
            let (events, job) = begin(db, &input, "t", now, "acp", None, |id| id == "default")?;
            work = job;
            Ok(events)
        })?;
        let job = work.unwrap();
        let run = job.run.clone();
        let mut changes = store.changes.as_ref().unwrap().subscribe();
        for state in [
            Progress::Started {
                binding: "test",
                start: crate::turn::SessionStart {
                    session: "s",
                    driver: "acpRegistry",
                    sign_ins: &[],
                    steering: crate::turn::Steering::Off,
                },
            },
            Progress::Text("부분🚀"),
            Progress::Text("부분🚀 응답"),
        ] {
            store.commit_thread("t", None, |db, now| advance(db, "t", &run, now, state))?;
        }
        assert!(job.structured);
        let submit = |value: &str| {
            crate::requests::output::submit(&store, "t", &run, &json!({"json":value}))
        };
        assert!(submit("false").is_err());
        assert_eq!(submit("42")?["runId"], run);
        assert!(submit("43").is_err());
        let permission = cadre_provider_core::PromptRequest::Approval {
            kind: "command",
            prompt: "Run test".to_owned(),
            options: Default::default(),
        };
        store.commit_thread("t", None, |db, now| {
            approval::open(db, &job, now, "approval", &permission)
        })?;
        let question = cadre_provider_core::PromptRequest::Questions(vec![
            json!({"id":"q","header":"Output","question":"Which format?"}),
        ]);
        store.commit_thread("t",None,|db,now|{
            let events=approval::open(db,&job,now,"later",&question)?;
            db.execute("UPDATE orchestration_v2_projection_runtime_requests SET payload_json=json_set(payload_json,'$.responseCapability',json_object('type','message')) WHERE runtime_request_id='later'",[])?;
            Ok(events)
        })?;
        let dismiss = json!({"type":"thread.user-input.dismiss","threadId":"t","commandId":"dismiss","requestId":"later"});
        let receipt = store.dispatch(&dismiss)?;
        assert_eq!(store.dispatch(&dismiss)?, receipt);
        assert!(store.dispatch(&json!({"type":"thread.user-input.dismiss","threadId":"t","commandId":"again","requestId":"later"})).is_err());
        let mut appended = vec![];
        while let Ok(change) = changes.try_recv() {
            if let Some(TextDelta::Append { offset, chunk }) = &change.delta {
                appended.push((*offset, chunk.to_owned()));
            }
        }
        assert_eq!(appended, [(4, " 응답".to_owned())]);
        let queued = json!({"type":"message.dispatch","threadId":"t","messageId":"q","commandId":"enqueue",
            "dispatchMode":{"type":"queue_after_active"},"createdBy":"user","text":"대기","attachments":[]});
        store.commit_thread("t", Some(&queued), |db, now| {
            let (events, job) = begin(db, &queued, "t", now, "acp", None, |_| true)?;
            assert!(job.is_none());
            Ok(events)
        })?;
        drop(store);

        let restored = Store::editable(&dir)?;
        restored.recover_turns()?;
        let request = detail::Request::full("t".to_owned());
        let snapshot = restored.projection(&request, true)?;
        let history = &snapshot["projection"];
        assert_eq!(history["runs"][0]["status"], "interrupted");
        assert_eq!(history["runs"][0]["output"]["value"], 42);
        assert!(
            crate::requests::output::submit(&restored, "t", &run, &json!({"json":"99"})).is_err()
        );
        assert_eq!(history["messages"][1]["text"], "부분🚀 응답");
        assert_eq!(history["messages"][1]["streaming"], false);
        assert_eq!(history["runs"][1]["status"], "queued");
        assert_eq!(history["runs"][1]["queueHeld"], true);
        assert_eq!(history["visibleTurnItems"].as_array().unwrap().len(), 4);
        let requests = history["runtimeRequests"].as_array().unwrap();
        assert!(
            requests
                .iter()
                .any(|r| r["id"] == "approval" && r["status"] == "cancelled")
        );
        assert!(
            requests.iter().any(|r| r["id"] == "later"
                && r["status"] == "resolved"
                && r["decision"] == "cancel")
        );
        let root = &history["runs"][0]["rootNodeId"];
        assert_eq!(history["attempts"][0]["status"], "interrupted");
        assert_eq!(history["providerTurns"][0]["status"], "interrupted");
        assert!(history["nodes"].as_array().unwrap().iter().all(|n| {
            n["status"]
                == if &n["id"] == root {
                    "interrupted"
                } else {
                    "cancelled"
                }
        }));
        assert_eq!(
            restored.commit_thread("t", Some(&input), |_, _| unreachable!())?,
            original
        );
        assert!(
            restored
                .commit_thread("t", None, |db, now| {
                    advance(db, "t", &run, now, Progress::Completed("late"))
                })
                .is_err()
        );
        restored.recover_turns()?;
        assert_eq!(restored.projection(&request, true)?, snapshot);
        let resume = json!({"type":"message.dispatch","threadId":"t","messageId":"resume","createdBy":"user",
            "dispatchMode":{"type":"start_immediately"},"manualContinuationOfRunId":run,
            "text":"Continue where you left off.", "attachments":[]});
        restored.commit_thread("t", None, |db, now| {
            let (mut events, job) = begin(db, &resume, "t", now, "acp", None, |_| true)?;
            let job = job.unwrap();
            let (changed, interrupt) = queue::restart_with_mode(
                db,
                &json!({"threadId":"t","runtimeMode":"full-access"}),
                detail::thread(db, "t")?,
                &job.run,
                now,
            )?;
            events.extend(changed);
            assert!(!interrupt);
            assert_eq!(detail::thread(db, "t")?["runtimeMode"], "full-access");
            assert_eq!(
                queue::pending(db, "t")?[0]["queuedModes"]["runtimeMode"],
                "approval-required"
            );
            Ok(events)
        })?;
        restored.commit_thread("t", None, |db, now| {
            let (events, job) = queue::command(
                db,
                &json!({"type":"queue.resume","threadId":"t"}),
                "t",
                now,
                None,
            )?;
            assert!(job.is_none());
            assert_eq!(queue::pending(db, "t")?[0]["queueHeld"], false);
            Ok(events)
        })?;
        Ok(())
    }
}
