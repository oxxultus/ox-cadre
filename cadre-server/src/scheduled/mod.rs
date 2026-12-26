mod gate;
pub(crate) mod time;
pub(crate) mod webhook;

use crate::{App, auth, command::required, detail, provider, rpc::ServiceReply};
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{Notify, broadcast};
use uuid::Uuid;

pub struct Scheduler {
    serial: Mutex<gate::Active>,
    events: [broadcast::Sender<Arc<Value>>; 3],
    origin: String,
    relay: Mutex<Option<String>>,
    changed: Arc<Notify>,
    zone: Option<String>,
}

impl Scheduler {
    pub fn new(origin: String) -> Self {
        Self {
            serial: Mutex::default(),
            events: std::array::from_fn(|_| broadcast::channel(8).0),
            origin,
            relay: Mutex::default(),
            changed: Arc::new(Notify::new()),
            zone: iana_time_zone::get_timezone().ok(),
        }
    }

    pub(crate) fn set_relay(&self, app: &App, base: Option<String>) {
        let mut current = self.relay.lock().unwrap();
        if *current != base {
            *current = base;
            drop(current);
            if let Ok(db) = app.store.connection() {
                let _ = self.publish(&db);
            }
        }
    }
    fn snapshot(&self, db: &Connection, level: usize) -> Result<Value> {
        let mut stmt = db.prepare(
            "SELECT data FROM cadre_tasks ORDER BY json_extract(data,'$.updatedAt') DESC,id",
        )?;
        let mut tasks = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .map(|v| Ok(serde_json::from_str::<Value>(&v?)?))
            .collect::<Result<Vec<_>>>()?;
        for task in &mut tasks {
            if level < 2 {
                task.as_object_mut()
                    .context("Malformed task")?
                    .remove("gateScript");
            }
            if level > 0 {
                webhook::endpoint(db, task, self)?;
            }
        }
        let mut result = json!({"tasks":tasks});
        if let Some(zone) = &self.zone {
            result["timeZone"] = json!(zone);
        }
        Ok(result)
    }

    fn publish(&self, db: &Connection) -> Result<()> {
        // The URL itself grants permission to run the task. Never put it on a read-only feed.
        for (index, feed) in self.events.iter().enumerate() {
            if feed.receiver_count() != 0 {
                let _ = feed.send(Arc::new(self.snapshot(db, index)?));
            }
        }
        Ok(())
    }
}

pub fn handles(method: &str) -> bool {
    matches!(
        method,
        "scheduledTasks.subscribe"
            | "scheduledTasks.upsert"
            | "scheduledTasks.setEnabled"
            | "scheduledTasks.delete"
            | "scheduledTasks.runNow"
            | "scheduledTasks.rotateWebhookToken"
            | "scheduledTasks.listWebhookDeliveries"
            | "scheduledTasks.getWebhookDelivery"
    )
}

pub async fn call(
    app: App,
    access: auth::Permissions,
    method: String,
    input: Value,
) -> Result<ServiceReply, Value> {
    invoke(app, access, method, input, None).await
}
pub(crate) async fn invoke(
    app: App,
    access: auth::Permissions,
    method: String,
    input: Value,
    agent: Option<(String, String)>,
) -> Result<ServiceReply, Value> {
    let read = method == "scheduledTasks.subscribe";
    if !read && !access.editable {
        return Err(
            json!({"_tag":"EnvironmentAuthorizationError","requiredScope":"orchestration:operate","message":"Scheduling requires thread access."}),
        );
    }
    let outcome = tokio::task::spawn_blocking(move || -> Result<ServiceReply> {
        let service = &app.scheduled;
        let _lock = service
            .serial
            .lock()
            .map_err(|_| anyhow::anyhow!("Scheduler unavailable"))?;
        if read {
            let level = usize::from(access.editable)
                + usize::from(access.editable && access.terminal_operate);
            let stream = service.events[level].subscribe();
            let value = if app.store.can_edit() {
                let db = app.store.connection()?;
                service.snapshot(&db, level)?
            } else {
                json!({"tasks":[]})
            };
            return Ok((value, Some(stream)));
        }
        if !access.terminal_operate {
            let current = if let Some(id) = input["id"].as_str() {
                load(&*app.store.connection()?, id)?
            } else {
                None
            };
            let gated = current.is_some_and(|v| v["gateScript"].is_string());
            ensure!(
                input["gateScript"].is_null()
                    && (!gated
                        || method == "scheduledTasks.delete"
                        || method == "scheduledTasks.setEnabled" && input["enabled"] == false),
                TaskError("Gate scripts require terminal access.")
            );
        }
        let mut value = match method.as_str() {
            "scheduledTasks.runNow" => {
                json!({"task":execute(&app,required(&input,"id")?,false,None)?})
            }
            "scheduledTasks.listWebhookDeliveries" | "scheduledTasks.getWebhookDelivery" => {
                let db = app.store.connection()?;
                return Ok((
                    webhook::history(&db, &input, method == "scheduledTasks.getWebhookDelivery")?,
                    None,
                ));
            }
            "scheduledTasks.rotateWebhookToken" => {
                webhook::rotate(&*app.store.connection()?, required(&input, "id")?)?
            }
            _ => mutate(&app, &method, &input, agent.as_ref())?,
        };
        service.changed.notify_one();
        let db = app.store.connection()?;
        if let Some(task) = value.get_mut("task") {
            webhook::endpoint(&db, task, service)?;
            if !access.terminal_operate {
                task.as_object_mut()
                    .context("Malformed task")?
                    .remove("gateScript");
            }
        }
        service.publish(&db)?;
        Ok((value, None))
    })
    .await;
    match outcome {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(err)) => {
            let reason = err
                .downcast_ref::<TaskError>()
                .map(|v| v.0)
                .unwrap_or("Check the task, project, model and schedule.");
            Err(json!({"_tag":"ScheduledTaskError","message":reason}))
        }
        Err(_) => Err(json!({"_tag":"ScheduledTaskError","message":"Scheduler unavailable."})),
    }
}

#[derive(Debug)]
struct TaskError(&'static str);
impl std::fmt::Display for TaskError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for TaskError {}

fn load(db: &Connection, id: &str) -> Result<Option<Value>> {
    let data: Option<String> = db
        .query_row("SELECT data FROM cadre_tasks WHERE id=?1", [id], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(data.map(|v| serde_json::from_str(&v)).transpose()?)
}

fn set_due(task: &mut Value, now: DateTime<Utc>, previous: Option<i64>) -> Result<()> {
    if task["schedule"]["type"] == "webhook" {
        task["nextRunAt"] = Value::Null;
        return Ok(());
    }
    let next = time::next(&task["schedule"], now, previous)?;
    if next.is_none() {
        task["enabled"] = json!(false);
    }
    task["nextRunAt"] = if task["enabled"] == true {
        json!(next.map(time::iso))
    } else {
        Value::Null
    };
    Ok(())
}

fn due(task: &Value) -> Result<Option<i64>> {
    Ok(task["nextRunAt"]
        .as_str()
        .map(DateTime::parse_from_rfc3339)
        .transpose()?
        .map(|t| t.timestamp_millis()))
}

pub(crate) fn validate_target(db: &Connection, task: &Value) -> Result<()> {
    let project = required(task, "projectId")?;
    ensure!(db.query_row("SELECT EXISTS(SELECT 1 FROM projection_projects WHERE project_id=?1 AND deleted_at IS NULL AND archived_at IS NULL)",[project],|r|r.get::<_,bool>(0))?,TaskError("Project unavailable."));
    if let Some(id) = task["threadId"].as_str() {
        let thread = detail::thread(db, id)?;
        ensure!(
            thread["projectId"] == project
                && thread["archivedAt"].is_null()
                && thread["worktreePath"].is_null()
                && thread["modelSelection"] == task["modelSelection"]
                && thread["runtimeMode"] == task["runtimeMode"]
                && thread["interactionMode"] == task["interactionMode"],
            TaskError("Thread does not match the requested project or agent.")
        );
    }
    Ok(())
}

fn configure(
    db: &Connection,
    id: &str,
    old: Option<&Value>,
    input: &Value,
    now: DateTime<Utc>,
) -> Result<Value> {
    ensure!(
        input.get("createdFrom").is_none() && input.get("createdBy").is_none_or(|v| v == "user"),
        TaskError("Agent-created tasks are unavailable.")
    );
    ensure!(
        input["interactionMode"] == "default"
            && input["workspaceStrategy"] == json!({"type":"root"})
            && crate::command::model_options(&input["modelSelection"]).is_ok(),
        TaskError("Use the project root and a configured model.")
    );
    for flag in ["unbindThread", "requireExisting", "enabled"] {
        ensure!(
            input.get(flag).is_none_or(Value::is_boolean),
            "Invalid flag"
        );
    }
    ensure!(
        input["enabled"].is_boolean()
            && required(input, "prompt")?.len() <= 64 * 1024
            && required(input, "title")?.len() <= 1024
            && input.to_string().len() <= 80 * 1024,
        "Invalid task"
    );
    ensure!(
        input["requireExisting"] != true || old.is_some(),
        TaskError("Task no longer exists.")
    );
    let mut task=old.cloned().unwrap_or_else(||json!({"id":id,"createdAt":time::iso(now),"createdBy":"user",
        "creationSource":input.get("creationSource").cloned().unwrap_or(json!("web")),
        "lastRunAt":null,"lastRunStatus":"never","lastRunError":null,"runCount":0,"threadId":null,"sendMode":"queue"}));
    ensure!(
        matches!(required(&task, "creationSource")?, "web" | "mobile")
            || task["createdBy"] == "agent" && task["creationSource"] == "mcp",
        "Invalid creation source"
    );
    let rebound = !input["threadId"].is_null();
    if rebound {
        ensure!(input["unbindThread"] != true, "Invalid binding");
        task["threadId"] = json!(required(input, "threadId")?);
    } else if input["unbindThread"] == true || task["projectId"] != input["projectId"] {
        task["threadId"] = Value::Null;
    }
    let mode = if let Some(mode) = input.get("threadMode") {
        mode.clone()
    } else if rebound {
        json!("continue")
    } else if input["unbindThread"] == true {
        json!("new_thread")
    } else {
        task.get("threadMode")
            .cloned()
            .unwrap_or(json!("new_thread"))
    };
    if mode == "new_thread" {
        task["threadId"] = Value::Null
    }
    ensure!(
        mode == "continue" || mode == "new_thread" || mode == "fresh_session",
        TaskError("Unsupported thread mode.")
    );
    task["threadMode"] = mode;
    if let Some(send) = input.get("sendMode") {
        task["sendMode"] = send.clone()
    }
    ensure!(
        task["sendMode"] == "queue" || task["sendMode"] == "auto",
        "Invalid send mode"
    );
    let unchanged = task["schedule"] == input["schedule"] && task["enabled"] == input["enabled"];
    for key in [
        "title",
        "prompt",
        "enabled",
        "schedule",
        "projectId",
        "workspaceStrategy",
        "modelSelection",
        "runtimeMode",
        "interactionMode",
    ] {
        task[key] = input[key].clone();
    }
    gate::configure(input, &mut task)?;
    webhook::configure(db, id, old, &mut task["schedule"])?;
    validate_target(db, &task)?;
    if !unchanged {
        set_due(&mut task, now, None)?;
    }
    Ok(task)
}

fn mutate(
    app: &App,
    method: &str,
    input: &Value,
    agent: Option<&(String, String)>,
) -> Result<Value> {
    let upsert = method == "scheduledTasks.upsert";
    let id = if upsert && input.get("id").is_none() {
        Uuid::new_v4().to_string()
    } else {
        required(input, "id")?.to_owned()
    };
    ensure!(id.len() <= 256, "Invalid id");
    if upsert {
        provider::validate_model(
            app,
            &input["modelSelection"],
            required(input, "runtimeMode")?,
        )?;
    }
    let mut db = app.store.connection()?;
    let tx = db.transaction()?;
    let now = Utc::now();
    let current = load(&tx, &id)?;
    if method == "scheduledTasks.delete" {
        webhook::clear(&tx, &id)?;
        tx.execute("DELETE FROM cadre_tasks WHERE id=?1", [&id])?;
        tx.commit()?;
        return Ok(json!({"id":id}));
    }
    let mut task = if upsert {
        if input.get("commandId").is_some() {
            let command = required(input, "commandId")?;
            let fingerprint = format!("{:x}", Sha256::digest(input.to_string()));
            let previous: Option<(String, String)> = tx
                .query_row(
                    "SELECT task_id, request FROM cadre_task_receipts WHERE command_id=?1",
                    [command],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((saved, hash)) = previous {
                ensure!(hash == fingerprint, TaskError("Command id was reused."));
                return Ok(json!({"task":load(&tx,&saved)?.context("Task deleted")?}));
            }
            tx.execute(
                "INSERT INTO cadre_task_receipts VALUES(?1,?2,?3)",
                params![command, id, fingerprint],
            )?;
        }
        {
            let mut task = configure(&tx, &id, current.as_ref(), input, now)?;
            if let Some((thread, run)) = agent {
                crate::turn::delegation::active(&tx, thread, run)?;
                if current.is_none() {
                    task["createdBy"] = json!("agent");
                    task["creationSource"] = json!("mcp");
                    task["createdFrom"] = json!({"threadId":thread});
                }
            }
            task
        }
    } else {
        let mut task = current.context("Missing task")?;
        ensure!(input["enabled"].is_boolean(), "Missing enabled");
        if task["enabled"] != input["enabled"] {
            task["enabled"] = input["enabled"].clone();
            set_due(&mut task, now, None)?;
            if task["enabled"] == true {
                validate_target(&tx, &task)?;
            }
        }
        task
    };
    task["updatedAt"] = json!(time::iso(now));
    tx.execute(
        "INSERT INTO cadre_tasks(id,data,due) VALUES(?1,?2,?3)
        ON CONFLICT(id) DO UPDATE SET data=excluded.data,due=excluded.due",
        params![id, task.to_string(), due(&task)?],
    )?;
    ensure!(
        tx.query_row(
            "SELECT count(*)<=128 AND sum(length(CAST(data AS BLOB)))<=1048576 FROM cadre_tasks",
            [],
            |r| r.get::<_, bool>(0)
        )?,
        TaskError("Task storage limit reached.")
    );
    tx.commit()?;
    Ok(json!({"task":task}))
}

// Persist the slot before dispatch. Recovery observes the recorded message and
// never resends a prompt whose provider may already have started.
fn execute(app: &App, id: &str, automatic: bool, rendered: Option<&str>) -> Result<Value> {
    let message = Uuid::new_v4().to_string();
    let mut task = {
        let db = app.store.connection()?;
        let mut task = load(&db, id)?.context("Missing task")?;
        let now = Utc::now();
        let slot = due(&task)?;
        if automatic {
            ensure!(slot.is_some_and(|v| v <= now.timestamp_millis()), "Not due");
        }
        ensure!(
            task["lastRunQueued"] != true
                && task["lastRunInProgress"] != true
                && task["lastRunStatus"] != "running",
            TaskError("The last scheduled turn is still running.")
        );
        set_due(&mut task, now, if automatic { slot } else { None })?;
        task["lastRunAt"] = json!(time::iso(now));
        task["updatedAt"] = task["lastRunAt"].clone();
        task["lastRunStatus"] = json!("running");
        task["lastRunError"] = Value::Null;
        task["runCount"] = json!(task["runCount"].as_u64().context("Missing count")? + 1);
        db.execute(
            "UPDATE cadre_tasks SET data=?1,due=?2,message_id=?3 WHERE id=?4",
            params![task.to_string(), due(&task)?, message, id],
        )?;
        task
    };
    let prompt = rendered.unwrap_or(required(&task, "prompt")?);
    let launch = task["threadId"].is_null();
    let thread = if launch {
        Uuid::new_v4().to_string()
    } else {
        required(&task, "threadId")?.to_owned()
    };
    let mut command = json!({"threadId":thread,"commandId":format!("schedule-{message}"),
        "creationSource":if task["creationSource"]=="mcp"{json!("web")}else{task["creationSource"].clone()},"modelSelection":task["modelSelection"]});
    if launch {
        for key in [
            "title",
            "projectId",
            "workspaceStrategy",
            "runtimeMode",
            "interactionMode",
        ] {
            command[key] = task[key].clone();
        }
        command["generateTitle"] = json!(false);
        command["initialMessage"] = json!({"messageId":message,"text":prompt,"attachments":[]});
    } else {
        command["type"] = json!("message.dispatch");
        command["text"] = json!(prompt);
        command["messageId"] = json!(message);
        command["attachments"] = json!([]);
        command["createdBy"] = json!("user");
        command["dispatchMode"] = json!({"type":"queue_after_active"});
        if task["threadMode"] == "fresh_session" {
            command["freshContext"] = json!(true);
        }
        if task["sendMode"] == "queue" || task["threadMode"] == "fresh_session" {
            command["explicitQueue"] = json!(true);
        }
    }
    // Dispatch checks the target inside the same transaction that records the prompt.
    let _ = provider::dispatch_scheduled(app.clone(), command, launch, &task);
    let db = app.store.connection()?;
    reconcile(&db, &mut task, &message)?;
    Ok(task)
}

fn reconcile(db: &Connection, task: &mut Value, message: &str) -> Result<bool> {
    let row: Option<(String, String)> = db
        .query_row(
            "SELECT m.thread_id,r.status FROM orchestration_v2_projection_messages m
        JOIN orchestration_v2_projection_runs r USING(thread_id,run_id)
        WHERE m.message_id=?1 AND m.role='user'",
            [message],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let previous = task.clone();
    if let Some((thread, _)) = &row
        && matches!(
            task["threadMode"].as_str(),
            Some("continue" | "fresh_session")
        )
        && task["threadId"].is_null()
    {
        task["threadId"] = json!(thread);
    }
    let status = row.as_ref().map(|(_, s)| s.as_str());
    let queued = status == Some("queued");
    let active = matches!(status, Some("starting" | "running"));
    let accepted = active || queued || status == Some("completed");
    task["lastRunQueued"] = json!(queued);
    task["lastRunInProgress"] = json!(active);
    task["lastRunStatus"] = json!(if accepted { "succeeded" } else { "failed" });
    task["lastRunError"] = if accepted {
        Value::Null
    } else if status.is_some() {
        json!("Scheduled turn did not complete.")
    } else {
        json!("Scheduled message could not be delivered.")
    };
    if *task == previous {
        return Ok(false);
    }
    task["updatedAt"] = json!(time::iso(Utc::now()));
    db.execute(
        "UPDATE cadre_tasks SET data=?1,message_id=?2 WHERE id=?3",
        params![
            task.to_string(),
            (queued || active).then_some(message),
            required(task, "id")?
        ],
    )?;
    Ok(true)
}

fn tick(app: App) -> Result<Duration> {
    let service = &app.scheduled;
    let mut active = service
        .serial
        .lock()
        .map_err(|_| anyhow::anyhow!("Scheduler unavailable"))?;
    let (ready, mut changed) = {
        let db = app.store.connection()?;
        let mut changed = false;
        let pending = db
            .prepare("SELECT data,message_id FROM cadre_tasks WHERE message_id IS NOT NULL")?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (raw, message) in pending {
            changed |= reconcile(&db, &mut serde_json::from_str(&raw)?, &message)?;
        }
        let ready: Option<(String, String)> = db
            .query_row(
                "SELECT id,data FROM cadre_tasks WHERE due<=?1 AND message_id IS NULL
            AND id NOT IN (SELECT value FROM json_each(?2))
            AND (?3 OR json_extract(data,'$.gateScript') IS NULL) ORDER BY due,id LIMIT 1",
                params![
                    Utc::now().timestamp_millis(),
                    serde_json::to_string(&*active)?,
                    active.len() < gate::LIMIT
                ],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        (ready, changed)
    };
    if let Some((id, raw)) = ready {
        let task: Value = serde_json::from_str(&raw)?;
        if task["gateScript"].is_null() {
            execute(&app, &id, true, None)?;
            changed = true;
        } else {
            gate::launch(&app, &mut active, id, task)?;
        }
    }
    let db = app.store.connection()?;
    if changed {
        service.publish(&db)?;
    }
    let next: Option<i64> = db.query_row(
        "SELECT MIN(due) FROM cadre_tasks WHERE message_id IS NULL
        AND id NOT IN (SELECT value FROM json_each(?1))
        AND (?2 OR json_extract(data,'$.gateScript') IS NULL)",
        params![serde_json::to_string(&*active)?, active.len() < gate::LIMIT],
        |r| r.get(0),
    )?;
    Ok(Duration::from_millis(next.map_or(60_000, |at| {
        (at - Utc::now().timestamp_millis()).clamp(1, 60_000) as u64
    })))
}

pub fn start(app: &App) {
    let Some(events) = &app.store.changes else {
        return;
    };
    let mut events = events.subscribe();
    let changed = app.scheduled.changed.clone();
    let server = Arc::downgrade(app);
    tokio::spawn(async move {
        loop {
            let Some(app) = server.upgrade() else { return };
            let delay = match tokio::task::spawn_blocking(move || tick(app)).await {
                Ok(Ok(delay)) => delay,
                _ => {
                    eprintln!("Could not refresh scheduled tasks.");
                    Duration::from_secs(30)
                }
            };
            let alarm = tokio::time::sleep(delay);
            tokio::pin!(alarm);
            loop {
                tokio::select! {
                    _=&mut alarm=>break,
                    _=changed.notified()=>break,
                    event=events.recv()=>match event{
                        Ok(change) if change.event.as_ref().is_some_and(|v|v["type"]=="run.updated")=>break,
                        Err(broadcast::error::RecvError::Lagged(_))=>break,
                        Err(broadcast::error::RecvError::Closed)=>return,
                        _=>{}
                    }
                }
            }
        }
    });
}
