pub(crate) mod maintenance;
mod metadata;
mod organize;
pub(crate) mod side_chat;
pub(crate) mod sync;
pub(crate) mod transfer;
use crate::{detail, shell, store::Store};
use anyhow::{Context, Result, ensure};
use chrono::{SecondsFormat, Utc};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

// A streaming message and its adjacent turn item commit together. A delta-capable
// subscriber consumes both at the second sequence, like the T3 thread stream.
pub enum TextDelta {
    Mirrored,
    Append { offset: usize, chunk: String },
}

pub struct Change {
    pub delta: Option<TextDelta>,
    pub sequence: u64,
    pub event: Option<Value>,
    pub shell: Value,
}

pub fn required<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .filter(|s| !s.is_empty() && s.trim() == *s && !s.contains('\0'))
        .context("Missing or invalid field")
}

pub fn allow_only(input: &Value, extra: &[&str]) -> Result<()> {
    ensure!(
        input
            .as_object()
            .context("Invalid command")?
            .keys()
            .all(|key| {
                matches!(key.as_str(), "commandId" | "threadId" | "type")
                    || extra.contains(&key.as_str())
            }),
        "Unsupported command fields"
    );
    Ok(())
}

#[derive(Clone, Default)]
pub(crate) struct ModelOptions {
    pub reasoning: Option<(String, String)>,
    pub service_tier: Option<String>,
}

pub(crate) fn model_options(selection: &Value) -> Result<ModelOptions> {
    ensure!(
        selection.as_object().is_some_and(|o| o
            .keys()
            .all(|k| matches!(k.as_str(), "instanceId" | "model" | "options"))),
        "Invalid selection"
    );
    let mut result = ModelOptions::default();
    let Some(options) = selection.get("options") else {
        return Ok(result);
    };
    let mut add = |key: &str, value: &str| -> Result<()> {
        ensure!(
            !key.is_empty()
                && key.len() <= 256
                && value.len() <= 256
                && key.trim() == key
                && !key.chars().chain(value.chars()).any(char::is_control),
            "Invalid option"
        );
        if key == "serviceTier" {
            ensure!(
                matches!(value, "default" | "priority" | "fast") && result.service_tier.is_none(),
                "Invalid service tier"
            );
            result.service_tier = Some(value.to_owned());
        } else {
            ensure!(
                result.reasoning.is_none(),
                "Only one reasoning control is supported"
            );
            result.reasoning = Some((key.to_owned(), value.to_owned()));
        }
        Ok(())
    };
    match options {
        Value::Array(rows) if rows.len() <= 2 => {
            for row in rows {
                ensure!(
                    row.as_object().is_some_and(|o| o.len() == 2),
                    "Invalid option"
                );
                add(required(row, "id")?, required(row, "value")?)?;
            }
        }
        Value::Object(map) if map.len() <= 2 => {
            for key in map.keys() {
                add(key, required(options, key)?)?;
            }
        }
        _ => anyhow::bail!("Invalid model options"),
    }
    Ok(result)
}

fn draft(db: &Connection, input: &Value, id: &str, now: &str) -> Result<Value> {
    allow_only(
        input,
        &[
            "projectId",
            "title",
            "titleRenamed",
            "toolOverrides",
            "threadColor",
            "modelSelection",
            "createdBy",
            "creationSource",
            "runtimeMode",
            "interactionMode",
            "branch",
            "worktreePath",
        ],
    )?;
    let project = required(input, "projectId")?;
    let selection = &input["modelSelection"];
    let provider = required(selection, "instanceId")?;
    required(selection, "model")?;
    model_options(selection)?;
    let title = required(input, "title")?;
    let runtime = required(input, "runtimeMode")?;
    let interaction = required(input, "interactionMode")?;
    ensure!(
        matches!(
            runtime,
            "approval-required" | "auto-accept-edits" | "auto" | "full-access"
        ) && matches!(interaction, "default" | "plan")
            && input["createdBy"] == "user"
            && matches!(required(input, "creationSource")?, "web" | "mobile")
            && input
                .get("branch")
                .is_some_and(|v| v.is_null() || v.is_string())
            && input
                .get("worktreePath")
                .is_some_and(|v| v.is_null() || v.is_string())
            && input.get("titleRenamed").is_none_or(Value::is_boolean),
        "Only local user threads are supported"
    );
    let root:String=db.query_row("SELECT workspace_root FROM projection_projects WHERE project_id=?1 AND archived_at IS NULL AND deleted_at IS NULL",[project],|row|row.get(0))?;
    if let Some(branch) = input["branch"].as_str() {
        ensure!(
            !branch.trim().is_empty()
                && !branch.chars().any(char::is_control)
                && branch.len() <= 4096,
            "Invalid branch"
        );
    }
    let folder = if let Some(path) = input["worktreePath"].as_str() {
        ensure!(
            crate::project::managed::owned_worktree(db, &root, path)?,
            "Unregistered worktree"
        );
        Some(std::path::PathBuf::from(path))
    } else {
        crate::project::managed::thread_folder(db, &root, now, id)?
    };
    let mut thread = json!({
        "id":id,"projectId":project,"title":title,"titleRenamed":input["titleRenamed"]==true,
        "createdBy":"user","creationSource":input["creationSource"],"providerInstanceId":provider,
        "modelSelection":selection,"runtimeMode":runtime,"interactionMode":interaction,
        "branch":input["branch"],"worktreePath":folder,"activeProviderThreadId":null,"pullRequests":[],
        "lineage":{"rootThreadId":id,"parentThreadId":null,"relationshipToParent":null},
        "forkedFrom":null,"createdAt":now,"updatedAt":now,"archivedAt":null,"settledOverride":null,
        "settledAt":null,"snoozedUntil":null,"snoozedAt":null,"lastVisitedAt":null,"deletedAt":null
    });
    if let Some(color) = input.get("threadColor") {
        crate::project::metadata::validate_color(required(input, "threadColor")?)?;
        thread["threadColor"] = color.clone();
    }
    if let Some(overrides) = input.get("toolOverrides") {
        crate::provider::mcp::validate_overrides(overrides)?;
        thread["toolOverrides"] = overrides.clone();
    }
    Ok(thread)
}

pub fn create(db: &Connection, input: &Value, id: &str, now: &str) -> Result<Value> {
    let thread = draft(db, input, id, now)?;
    insert(db, thread, id, now)
}

pub(crate) fn insert(db: &Connection, thread: Value, id: &str, now: &str) -> Result<Value> {
    db.execute("INSERT INTO orchestration_v2_projection_threads
        (thread_id,project_id,title,default_provider,provider_instance_id,runtime_mode,interaction_mode,
         created_at,updated_at,payload_json) VALUES(?1,?2,?3,?4,?4,?5,?6,?7,?7,?8)",
        params![id,thread["projectId"].as_str(),thread["title"].as_str(),thread["providerInstanceId"].as_str(),
            thread["runtimeMode"].as_str(),thread["interactionMode"].as_str(),now,thread.to_string()])?;
    Ok(thread)
}

fn ensure_empty(db: &Connection, id: &str, thread: &Value) -> Result<()> {
    ensure!(
        thread["archivedAt"].is_null()
            && thread["deletedAt"].is_null()
            && thread["forkedFrom"].is_null()
            && thread["activeProviderThreadId"].is_null()
            && !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs WHERE thread_id=?1)
            OR EXISTS(SELECT 1 FROM orchestration_v2_projection_messages WHERE thread_id=?1)
            OR EXISTS(SELECT 1 FROM cadre_acp_sessions WHERE thread_id=?1)",
                [id],
                |r| r.get::<_, bool>(0)
            )?,
        "Only an empty active thread can be reused"
    );
    ensure_idle(db, id)
}

pub(crate) fn reuse(db: &Connection, input: &Value, id: &str, now: &str) -> Result<Value> {
    let mut thread = detail::thread(db, id)?;
    ensure!(
        crate::peers::handoff::writable(&thread)
            && thread["linkOrigin"].is_null()
            && thread["projectId"] == input["projectId"],
        "Wrong thread project"
    );
    ensure_empty(db, id, &thread)?;
    let mut next = draft(db, input, id, now)?;
    // Scratch folders belong to their thread even before its first message.
    if let Some(folder) = next["worktreePath"].as_str()
        && std::path::Path::new(folder).parent()
            == Some(crate::project::managed::scratch(db)?.as_path())
    {
        next["worktreePath"] = thread["worktreePath"].clone();
    }
    for key in [
        "modelSelection",
        "runtimeMode",
        "interactionMode",
        "providerInstanceId",
        "branch",
        "worktreePath",
        "updatedAt",
    ] {
        thread[key] = next[key].take();
    }
    ensure!(db.execute("UPDATE orchestration_v2_projection_threads SET provider_instance_id=?2,default_provider=?2,
            runtime_mode=?3,interaction_mode=?4,updated_at=?5,payload_json=?6 WHERE thread_id=?1 AND deleted_at IS NULL",
            params![id,thread["providerInstanceId"].as_str(),thread["runtimeMode"].as_str(),
                thread["interactionMode"].as_str(),now,thread.to_string()])?==1,"Missing thread");
    Ok(thread)
}

pub(crate) fn ensure_no_open_tasks(db: &Connection, id: &str) -> Result<()> {
    ensure!(!db.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_subagents WHERE thread_id=?1 AND (status IN ('running','waiting','pending') OR completion_delivery_state IN ('pending','claimed')))",[id],|r|r.get::<_,bool>(0))?,"Open subagent task");
    Ok(())
}

pub(crate) fn ensure_idle(db: &Connection, id: &str) -> Result<()> {
    ensure_idle_or_held(db, id, false)
}

pub(crate) fn ensure_idle_or_held(db: &Connection, id: &str, allow_held: bool) -> Result<()> {
    ensure!(!db.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs
        WHERE thread_id=?1 AND status NOT IN ('completed','failed','cancelled','interrupted','rolled_back')
        AND NOT (?2 AND status='queued' AND json_extract(payload_json,'$.queueHeld') IS 1))
        OR EXISTS(SELECT 1 FROM cadre_checkpoint_pending WHERE thread_id=?1)
        OR EXISTS(SELECT 1 FROM orchestration_v2_projection_runtime_requests WHERE thread_id=?1 AND status='pending'
        AND json_extract(payload_json,'$.responseCapability.type') IS NOT 'message')",
        params![id,allow_held],|row|row.get::<_,bool>(0))?, "Thread has unfinished work");
    Ok(())
}

pub(crate) fn apply(
    agent: Option<(&crate::provider::Provider, &str)>,
    db: &Connection,
    input: &Value,
    kind: &str,
    id: &str,
    now: &str,
) -> Result<(&'static str, Value)> {
    if kind == "thread.fork" {
        return Ok(("thread.created", side_chat::create(db, input, id, now)?));
    }
    if kind == "thread.create" {
        return Ok(("thread.created", create(db, input, id, now)?));
    }
    let mut thread = detail::thread(db, id)?;
    ensure!(
        thread["forkedFrom"].is_null() || thread["forkedFrom"]["type"] == "run",
        "This fork belongs to another provider or agent"
    );
    ensure!(
        kind == "thread.visit" || crate::peers::handoff::writable(&thread),
        "Read-only moved thread"
    );
    let event = match kind {
        "thread.guest-share.close" => {
            allow_only(input, &[])?;
            db.execute("DELETE FROM cadre_guest_sessions WHERE thread_id=?1", [id])?;
            thread["guestShare"] = Value::Null;
            "thread.guest-share-updated"
        }
        "thread.guest-message.dismiss" => {
            allow_only(input, &["guestMessageId"])?;
            crate::guest::dismiss(db, &mut thread, required(input, "guestMessageId")?)?;
            "thread.guest-share-updated"
        }
        "thread.issue.link" | "thread.issue.unlink" => {
            crate::git::issues::links::change(&mut thread, input, now)?;
            "thread.issue-synced"
        }
        "thread.pull-request-link.sync" | "thread.pull-request.sync" => {
            sync::pull_request(db, &mut thread, input, now)?;
            "thread.pull-request-synced"
        }
        "thread.title.regeneration.complete" => {
            sync::title(&mut thread, input, now)?;
            "thread.metadata-updated"
        }
        "thread.pull-request.watch" => {
            crate::git::watch::set(db, &mut thread, input, now)?;
            "thread.pull-request-synced"
        }
        "thread.pull-request.link" | "thread.pull-request.unlink" => {
            crate::git::change_link(&mut thread, input, now)?;
            if kind == "thread.pull-request.unlink"
                && thread["linkedPullRequest"]["number"] == input["number"]
                && thread["linkedPullRequest"]["repository"]
                    .as_str()
                    .is_some_and(|s| {
                        input["repository"]
                            .as_str()
                            .is_some_and(|r| r.eq_ignore_ascii_case(s))
                    })
            {
                thread["linkedPullRequest"] = Value::Null;
            }
            "thread.pull-request-synced"
        }
        "thread.tool-overrides.set" => {
            allow_only(input, &["toolOverrides"])?;
            crate::provider::mcp::validate_overrides(&input["toolOverrides"])?;
            ensure!(
                thread["archivedAt"].is_null(),
                "Cannot change tools on archived thread"
            );
            if thread["toolOverrides"] != input["toolOverrides"] {
                ensure_idle(db, id)?;
            }
            thread["toolOverrides"] = input["toolOverrides"].clone();
            "thread.tool-overrides-updated"
        }
        "thread.metadata.update" => {
            metadata::update(db, agent, &mut thread, input, now)?;
            "thread.metadata-updated"
        }
        "thread.delete" => {
            allow_only(input, &["onlyIfUnused", "expectedArchivedAt"])?;
            if input.get("expectedArchivedAt").is_some() {
                let expected = required(input, "expectedArchivedAt")?;
                ensure!(thread["archivedAt"] == expected, "Thread archive changed");
            }
            ensure!(
                input.get("onlyIfUnused").is_none_or(Value::is_boolean),
                "Invalid delete condition"
            );
            ensure_idle(db, id)?;
            ensure!(thread["guestShare"].is_null() && (thread["lineage"]["parentThreadId"].is_null() || thread["lineage"]["relationshipToParent"]=="fork") && !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM cadre_acp_queue WHERE thread_id=?1)
                   OR EXISTS(SELECT 1 FROM cadre_tasks WHERE json_extract(data,'$.threadId')=?1)
                   OR EXISTS(SELECT 1 FROM orchestration_v2_projection_threads
                   WHERE deleted_at IS NULL AND json_extract(payload_json,'$.lineage.parentThreadId')=?1)",
                [id],|r|r.get::<_,bool>(0))?,"Thread has dependent work");
            thread["deletedAt"] = json!(now);
            thread["updatedAt"] = json!(now);
            thread["titleRegeneration"] = Value::Null;
            ensure!(db.execute("UPDATE orchestration_v2_projection_threads SET deleted_at=?2,updated_at=?2,payload_json=?3
                WHERE thread_id=?1 AND deleted_at IS NULL",params![id,now,thread.to_string()])?==1,"Missing thread");
            return Ok(("thread.deleted", thread));
        }
        _ => organize::apply(db, input, kind, &mut thread, now)?,
    };
    if matches!(
        kind,
        "thread.archive"
            | "thread.guest-share.close"
            | "thread.guest-message.dismiss"
            | "thread.unarchive"
            | "thread.metadata.update"
            | "thread.issue.link"
            | "thread.issue.unlink"
            | "thread.pull-request.link"
            | "thread.pull-request.unlink"
            | "thread.pull-request.watch"
    ) && !(kind == "thread.metadata.update" && input.get("threadColor").is_some())
    {
        thread["updatedAt"] = json!(now);
    }
    ensure!(
        db.execute(
            "UPDATE orchestration_v2_projection_threads
        SET title=?1, updated_at=?2, archived_at=?3, payload_json=?4
        WHERE thread_id=?5 AND deleted_at IS NULL",
            params![
                required(&thread, "title")?,
                required(&thread, "updatedAt")?,
                thread["archivedAt"].as_str(),
                thread.to_string(),
                id
            ]
        )? == 1,
        "Missing thread"
    );
    if event == "thread.visit-recorded" {
        let mut payload = json!({"lastVisitedAt":thread["lastVisitedAt"]});
        if input["opened"] == true {
            payload["opens"] = thread["opens"].clone();
        }
        return Ok((event, payload));
    }
    Ok((event, thread))
}

pub struct Event {
    pub(crate) stream: Option<String>,
    pub project: Option<Change>,
    pub delta: Option<TextDelta>,
    kind: &'static str,
    payload: Value,
    run: Option<String>,
}

impl Event {
    pub fn new(kind: &'static str, payload: Value, run: Option<&str>) -> Self {
        Self {
            stream: None,
            project: None,
            kind,
            payload,
            run: run.map(str::to_owned),
            delta: None,
        }
    }
}

fn persist(
    tx: &Connection,
    id: &str,
    now: &str,
    command: Option<&str>,
    event: Event,
) -> Result<Change> {
    let Event {
        kind,
        payload,
        run,
        delta,
        ..
    } = event;
    let event_id = Uuid::new_v4().to_string();
    let metadata = match &run {
        Some(id) => json!({"runId":id}),
        None => json!({}),
    };
    let sequence:u64=tx.query_row(
                "INSERT INTO orchestration_events
                 (event_id,aggregate_kind,stream_id,stream_version,event_type,occurred_at,command_id,
                  correlation_id,actor_kind,payload_json,metadata_json,application_event_version)
                 VALUES(?1,'thread',?2,coalesce((SELECT max(stream_version)+1 FROM orchestration_events
                   WHERE aggregate_kind='thread' AND stream_id=?2),0),?3,?4,?5,?5,'server',?6,?7,2)
                 RETURNING sequence",params![event_id,id,kind,now,command,payload.to_string(),metadata.to_string()],
                |r|r.get(0))?;
    let mut event = json!({"id":event_id,"type":kind,"threadId":id,"occurredAt":now});
    if let Some(run) = run {
        event["runId"] = Value::String(run);
    }
    event["payload"] = payload;
    Ok(Change {
        delta,
        sequence,
        event: Some(event),
        shell: Value::Null,
    })
}

pub(crate) fn retain_thread_folder(
    tx: &Connection,
    mut thread: Value,
    folder: Value,
    now: &str,
    command: &str,
) -> Result<Change> {
    thread["worktreePath"] = folder;
    let id = required(&thread, "id")?.to_owned();
    let archived = !thread["archivedAt"].is_null();
    ensure!(tx.execute("UPDATE orchestration_v2_projection_threads SET payload_json=?2 WHERE thread_id=?1 AND deleted_at IS NULL",params![id,thread.to_string()])? == 1,"Missing thread");
    let mut change = persist(
        tx,
        &id,
        now,
        Some(command),
        Event::new("thread.metadata-updated", thread, None),
    )?;
    change.shell = shell::thread_rows(tx, archived, Some(&id))?
        .pop()
        .context("Missing thread")?;
    Ok(change)
}

pub(crate) fn delete_for_project(
    tx: &Connection,
    id: &str,
    now: &str,
    command: &str,
) -> Result<Change> {
    let input = json!({"type":"thread.delete","threadId":id});
    let (kind, payload) = apply(None, tx, &input, "thread.delete", id, now)?;
    let row = json!({"archivedAt":payload["archivedAt"],"removed":id});
    let mut change = persist(tx, id, now, Some(command), Event::new(kind, payload, None))?;
    change.shell = row;
    Ok(change)
}

impl Store {
    pub fn dispatch(&self, input: &Value) -> Result<u64> {
        self.dispatch_once(input).map(|(sequence, _)| sequence)
    }

    pub(crate) fn dispatch_once(&self, input: &Value) -> Result<(u64, bool)> {
        let id = required(
            input,
            if matches!(
                input["type"].as_str(),
                Some("thread.fork" | "thread.merge_back")
            ) {
                "targetThreadId"
            } else {
                "threadId"
            },
        )?;
        let mut applied = false;
        let sequence = self.commit_thread(id, Some(input), |tx, now| {
            if input["type"]=="thread.delete" && input["onlyIfUnused"]==true {
                allow_only(input,&["onlyIfUnused"])?;
                detail::thread(tx,id)?;
                if tx.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs WHERE thread_id=?1)
                    OR EXISTS(SELECT 1 FROM orchestration_v2_projection_messages WHERE thread_id=?1)",
                    [id],|r|r.get::<_,bool>(0))? {return Ok(vec![])}
            }
            if input["type"]=="notification.delivery.accept" {
                applied=true;
                return crate::turn::delegation::accept_message(tx,id,input,now);
            }
            if input["type"]=="thread.user-input.dismiss" {
                applied=true;
                return crate::turn::approval::dismiss(tx,id,input,now)
            }
            if input["type"]=="thread.merge_back" {
                applied=true;
                return transfer::merge(tx,input,id,now)
            }
            let (kind, thread) = apply(None, tx, input, required(input, "type")?, id, now)?;
            if input["type"]=="thread.fork" {
                applied=true;
                let transfer=transfer::fork(tx,&thread,now)?;
                return Ok(vec![Event::new(kind,thread,None),transfer])
            }
            applied = true;
            Ok(vec![Event::new(kind, thread, None)])
        })?;
        Ok((sequence, applied))
    }

    pub fn commit_thread(
        &self,
        id: &str,
        input: Option<&Value>,
        decide: impl FnOnce(&Connection, &str) -> Result<Vec<Event>>,
    ) -> Result<u64> {
        let changes = self.changes.as_ref().context("Read-only workspace")?;
        let command = input.map(|c| required(c, "commandId")).transpose()?;
        let mut db = self.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let (Some(command), Some(input)) = (command, input) {
            let existing: Option<(String, u64)> = tx
                .query_row(
                    "SELECT c.request, r.result_sequence FROM cadre_commands c
                 JOIN orchestration_v2_command_receipts r USING(command_id)
                 WHERE c.command_id=?1 AND r.status='accepted'",
                    [command],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            if let Some((old, sequence)) = existing {
                ensure!(
                    serde_json::from_str::<Value>(&old)? == *input,
                    "Command id was reused"
                );
                return Ok(sequence);
            }
            ensure!(!tx.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_command_receipts WHERE command_id=?1)",
                [command],|r|r.get::<_,bool>(0))?,"Project command id already exists");
        }
        let now = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
        let mut updates = Vec::new();
        let mut folder = None;
        let events = decide(&tx, &now)?;
        // Imported threads cannot have subscribers before commit. Keep the full log in
        // SQLite, but avoid overflowing live feeds with every turn of a new transcript.
        let imported =
            input.is_none() && events.first().is_some_and(|e| e.kind == "thread.created");
        let mut other = std::collections::HashMap::new();
        for mut event in events {
            if let Some(change) = event.project.take() {
                updates.push(change);
            }
            // An imported scratch folder is already populated and rollback-owned by the importer.
            let payload = &event.payload;
            if event.kind == "thread.created"
                && !matches!(
                    payload["lineage"]["relationshipToParent"].as_str(),
                    Some("fork" | "subagent")
                )
                && !(imported && id.starts_with("thread:import:"))
            {
                let scratch = crate::project::managed::scratch(&tx)?;
                folder = payload["worktreePath"]
                    .as_str()
                    .map(std::path::PathBuf::from)
                    .filter(|path| path.parent() == Some(scratch.as_path()));
                // An open draft terminal already owns this directory, including any unsaved work.
                if let Some(path) = &folder
                    && path.file_name().and_then(|s| s.to_str()) == Some(&format!("draft-{id}"))
                    && path.try_exists()?
                {
                    ensure!(
                        path.is_dir() && path.canonicalize()? == *path,
                        "Invalid draft folder"
                    );
                    folder = None;
                }
            }
            let stream = event.stream.take();
            if let Some(other_id) = stream.as_deref().filter(|v| *v != id) {
                other.insert(other_id.to_string(), updates.len());
            }
            updates.push(persist(
                &tx,
                stream.as_deref().unwrap_or(id),
                &now,
                command,
                event,
            )?);
        }
        // Send one summary for a transaction, but preserve every event for open conversations.
        for (other_id, index) in &other {
            updates[*index].shell = shell::thread_rows(&tx, false, Some(other_id))?
                .pop()
                .context("Missing related thread")?;
        }
        let final_sequence = updates.last().map(|c| c.sequence);
        let last = updates
            .iter_mut()
            .rfind(|change| change.event.as_ref().is_some_and(|e| e["threadId"] == id));
        let sequence = if let Some(sequence) = final_sequence {
            sequence
        } else {
            ensure!(
                input.is_some_and(|v| v["type"] == "thread.delete" && v["onlyIfUnused"] == true),
                "Empty thread transaction"
            );
            tx.query_row(
                "SELECT COALESCE(MAX(sequence),0) FROM orchestration_events",
                [],
                |r| r.get(0),
            )?
        };
        if let Some(last) = last
            && last.delta.is_none()
        {
            if let Some(event) = last
                .event
                .as_ref()
                .filter(|v| v["type"] == "thread.deleted")
            {
                last.shell = json!({"archivedAt":event["payload"]["archivedAt"],"removed":id});
            } else {
                let archived: bool = tx.query_row(
                    "SELECT archived_at IS NOT NULL FROM orchestration_v2_projection_threads
            WHERE thread_id=?1",
                    [id],
                    |row| row.get(0),
                )?;
                last.shell = shell::thread_rows(&tx, archived, Some(id))?
                    .pop()
                    .context("Missing thread summary")?;
            }
        }
        if let (Some(command), Some(input)) = (command, input) {
            tx.execute(
                "INSERT INTO orchestration_v2_command_receipts
                (command_id,thread_id,command_type,accepted_at,result_sequence,status)
                VALUES(?1,?2,?3,?4,?5,'accepted')",
                params![command, id, required(input, "type")?, now, sequence],
            )?;
            tx.execute(
                "INSERT INTO cadre_commands(command_id,request) VALUES(?1,?2)",
                params![command, input.to_string()],
            )?;
        }
        if updates.is_empty() {
            // A conditional delete of a used thread still consumes the command ID.
            tx.commit()?;
            return Ok(sequence);
        }
        ensure!(
            tx.execute(
                "UPDATE orchestration_v2_projection_metadata SET last_sequence=?1, updated_at=?2
            WHERE projection_name='thread-projections' AND last_sequence<?1",
                params![sequence, now]
            )? == 1,
            "Projection cursor mismatch"
        );
        if let Some(path) = &folder {
            std::fs::create_dir(path)?;
        }
        if let Err(error) = tx.commit() {
            if let Some(path) = folder {
                let _ = std::fs::remove_dir(path);
            }
            return Err(error.into());
        }
        // Retain the writer lock until publication so subscribers observe commit order.
        for change in updates {
            if imported && change.event.is_some() && change.sequence != sequence {
                continue;
            }
            let _ = changes.send(Arc::new(change));
        }
        Ok(sequence)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_and_reasoning_are_independent() -> Result<()> {
        for options in [
            json!({"reasoningEffort":"high","serviceTier":"priority"}),
            json!([{"id":"serviceTier","value":"priority"},{"id":"reasoningEffort","value":"high"}]),
        ] {
            let opts = model_options(&json!({"options":options}))?;
            assert_eq!(opts.service_tier.as_deref(), Some("priority"));
            assert_eq!(
                opts.reasoning,
                Some(("reasoningEffort".into(), "high".into()))
            );
        }
        assert!(model_options(&json!({"options":[{"id":"serviceTier","value":"default"},{"id":"serviceTier","value":"priority"}]})).is_err());
        assert!(model_options(&json!({"options":{"serviceTier":"unknown"}})).is_err());
        Ok(())
    }

    #[test]
    fn legacy_settlement_becomes_one_restorable_archive() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let store = Store::editable(&root)?;
        store.mutate_project(&json!({"type":"project.create","commandId":"create-project","projectId":"p","title":"Project","workspaceRoot":root}))?;
        store.dispatch(&json!({"type":"thread.create","commandId":"create-thread","threadId":"t","projectId":"p","title":"Original","createdBy":"user","creationSource":"web","modelSelection":{"instanceId":"test","model":"test"},"runtimeMode":"auto","interactionMode":"default","branch":null,"worktreePath":null}))?;
        store.connection()?.execute("UPDATE orchestration_v2_projection_threads SET payload_json=json_set(payload_json,'$.settledOverride','settled','$.settledAt',updated_at) WHERE thread_id='t'", [])?;
        drop(store);
        let store = Store::editable(&root)?;
        assert_eq!(store.snapshot(false)?["threads"], json!([]));
        assert_eq!(store.snapshot(true)?["threads"][0]["title"], "Original");
        store.dispatch(&json!({"type":"thread.unarchive","threadId":"t","commandId":"restore"}))?;
        store.dispatch(&json!({"type":"thread.settle","threadId":"t","commandId":"old-client"}))?;
        assert_eq!(
            store.snapshot(true)?["threads"].as_array().unwrap().len(),
            1
        );
        store.dispatch(
            &json!({"type":"thread.unsettle","threadId":"t","commandId":"undo","reason":"user"}),
        )?;
        drop(store);
        let reopened = Store::editable(&root)?;
        assert_eq!(reopened.snapshot(true)?["threads"], json!([]));
        assert_eq!(
            reopened.snapshot(false)?["threads"][0]["settledOverride"],
            "active"
        );
        Ok(())
    }

    #[test]
    fn empty_archive_rejects_restored_or_changed_threads() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let store = Store::editable(&root)?;
        store.mutate_project(&json!({"type":"project.create","commandId":"create-project","projectId":"p","title":"Project","workspaceRoot":root}))?;
        store.dispatch(&json!({"type":"thread.create","commandId":"create-thread","threadId":"t","projectId":"p","title":"Original","createdBy":"user","creationSource":"web","modelSelection":{"instanceId":"test","model":"test"},"runtimeMode":"auto","interactionMode":"default","branch":null,"worktreePath":null}))?;
        store.dispatch(&json!({"type":"thread.archive","threadId":"t","commandId":"archive"}))?;
        let at = store.snapshot(true)?["threads"][0]["archivedAt"].clone();
        let delete = |stamp: &Value| json!({"type":"thread.delete","threadId":"t","commandId":"clear","expectedArchivedAt":stamp});
        assert!(store.dispatch(&delete(&json!("stale"))).is_err());
        store.dispatch(&json!({"type":"thread.unarchive","threadId":"t","commandId":"restore"}))?;
        assert!(store.dispatch(&delete(&at)).is_err());
        assert!(store.dispatch(&delete(&Value::Null)).is_err());
        assert_eq!(store.snapshot(false)?["threads"][0]["title"], "Original");
        store.dispatch(&json!({"type":"thread.archive","threadId":"t","commandId":"again"}))?;
        let fresh = store.snapshot(true)?["threads"][0]["archivedAt"].clone();
        store.dispatch(&delete(&fresh))?;
        assert!(
            store.snapshot(true)?["threads"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn workspace_guards_and_settlement_reject_stale_commands() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let store = Store::editable(&root)?;
        store.mutate_project(&json!({"type":"project.create","commandId":"create-project","projectId":"p","title":"Project","workspaceRoot":root}))?;
        store.dispatch(&json!({"type":"thread.create","commandId":"create-thread","threadId":"t","projectId":"p","title":"Original","createdBy":"user","creationSource":"web","modelSelection":{"instanceId":"test","model":"test"},"runtimeMode":"auto","interactionMode":"default","branch":null,"worktreePath":null}))?;
        let stale = json!({"type":"thread.auto-settle","threadId":"t","commandId":"settle","snapshotAt":Utc::now(),"settledAt":Utc::now(),"version":2});
        let update = json!({"type":"thread.metadata.update","threadId":"t","commandId":"edit","expectedBranch":null,"expectedWorktreePath":null,"branch":"main","linkedPullRequest":{"projectId":"p","repository":"example/project","number":9,"url":"https://github.com/example/project/pull/9"}});
        assert_eq!(store.dispatch(&update)?, 3);
        assert_eq!(store.dispatch(&update)?, 3);
        assert!(store.dispatch(&stale).is_err());
        let mut invalid = update;
        invalid["commandId"] = json!("stale-move");
        invalid["title"] = json!("Invalid title");
        assert!(store.dispatch(&invalid).is_err());
        invalid["expectedBranch"] = json!("main");
        invalid["worktreePath"] = json!(root);
        assert!(store.dispatch(&invalid).is_err());
        let thread = detail::thread(&*store.connection()?, "t")?;
        assert_eq!(thread["title"], "Original");
        assert_eq!(thread["branch"], "main");
        assert_eq!(thread["pullRequests"][0]["number"], 9);
        assert!(thread["settledAt"].is_null());
        Ok(())
    }
    #[test]
    fn edits_survive_restarts_and_failed_commits_are_not_published() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().canonicalize()?;
        let project = json!({"type":"project.create","commandId":"create-project","projectId":"p",
            "title":"Project","workspaceRoot":dir});
        let create = json!({"type":"thread.create","commandId":"create-thread","threadId":"t",
            "projectId":"p","title":"Original","createdBy":"user","creationSource":"mobile",
            "modelSelection":{"instanceId":"test","model":"test"},"runtimeMode":"auto",
            "interactionMode":"default","branch":null,"worktreePath":null});
        let rename = json!({"type":"thread.metadata.update","threadId":"t","commandId":"rename","title":"Changed"});
        let store = Store::editable(&dir)?;
        store.mutate_project(&project)?;
        assert_eq!(store.dispatch(&create)?, 2);
        let mut changes = store.changes.as_ref().unwrap().subscribe();
        store.connection()?.execute_batch(
            "CREATE TEMP TRIGGER fail_cursor BEFORE UPDATE ON orchestration_v2_projection_metadata
            BEGIN SELECT RAISE(ABORT,'forced failure after receipt'); END;",
        )?;
        assert!(store.dispatch(&rename).is_err());
        assert!(changes.is_empty());
        assert_eq!(store.snapshot(false)?["snapshotSequence"], 2);
        assert_eq!(store.snapshot(false)?["threads"][0]["title"], "Original");
        store
            .connection()?
            .execute_batch("DROP TRIGGER fail_cursor")?;
        assert_eq!(store.dispatch(&rename)?, 3);
        assert_eq!(changes.try_recv()?.sequence, 3);
        drop(store);
        let restored = Store::editable(&dir)?;
        assert_eq!(restored.dispatch(&rename)?, 3);
        assert_eq!(restored.snapshot(false)?["threads"][0]["title"], "Changed");
        let delete = json!({"type":"thread.delete","commandId":"delete","threadId":create["threadId"],"onlyIfUnused":true});
        assert_eq!(restored.dispatch(&delete)?, 4);
        assert!(
            restored.snapshot(false)?["threads"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        drop(restored);
        let reopened = Store::editable(&dir)?;
        assert_eq!(reopened.dispatch(&delete)?, 4);
        assert!(
            reopened.snapshot(true)?["threads"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert!(!dir.join("statev2.sqlite").exists());
        Ok(())
    }
}
