//! Read-only project and conversation summaries at the time of the backup.
//! Reject unsupported projections as a unit. A missing row would disappear from the client's cache.
use anyhow::{Context, Result, ensure};
use rusqlite::Connection;
use serde_json::{Value, json};

pub fn snapshot(db: Option<&Connection>, archived: bool) -> Result<Value> {
    let mut projects = vec![];
    let mut threads = vec![];
    let mut sequence: u64 = 0;
    if let Some(db) = db {
        sequence = db.query_row(
            "SELECT COALESCE(MAX(sequence), 0) FROM orchestration_events
             WHERE aggregate_kind = 'project' OR (application_event_version = 2 AND aggregate_kind = 'thread')",
            [], |r| r.get(0),
        )?;
        projects = project_rows(db, None)?;
        threads = thread_rows(db, archived, None)?;
    }
    let mut result = json!({"schemaVersion":2,"snapshotSequence":sequence,"projects":projects,"threads":threads});
    if !archived {
        result["archivedThreads"] = json!([]);
    }
    Ok(result)
}

pub fn project_rows(db: &Connection, id: Option<&str>) -> Result<Vec<Value>> {
    project_rows_with_deleted(db, id, false)
}
pub(crate) fn project_rows_with_deleted(
    db: &Connection,
    id: Option<&str>,
    include_deleted: bool,
) -> Result<Vec<Value>> {
    let mut projects = Vec::new();
    let mut query = db.prepare(
            "SELECT project_id, title, has_custom_title, workspace_root, default_model_selection_json,
                default_thread_env_mode, auto_pull, favicon_path, project_icon_json, scripts_json,
                tracked_folders_json, pinned_at, archived_at, created_at, updated_at, deleted_at
             FROM projection_projects WHERE (deleted_at IS NULL OR ?2) AND (?1 IS NULL OR project_id=?1) ORDER BY created_at, project_id")?;
    let mut rows = query.query(rusqlite::params![id, include_deleted])?;
    while let Some(row) = rows.next()? {
        let text = |name: &str| row.get::<_, String>(name);
        let optional = |name: &str| row.get::<_, Option<String>>(name);
        let parsed = |name: &str| -> Result<Value> {
            Ok(serde_json::from_str(
                optional(name)?.as_deref().unwrap_or("null"),
            )?)
        };
        let mut project = json!({
            "id":text("project_id")?, "title":text("title")?, "hasCustomTitle":row.get::<_,bool>("has_custom_title")?,
            "workspaceRoot":text("workspace_root")?, "repositoryIdentity":null,
            "defaultModelSelection":parsed("default_model_selection_json")?,
            "defaultThreadEnvMode":optional("default_thread_env_mode")?, "autoPull":row.get::<_,bool>("auto_pull")?,
            "faviconPath":optional("favicon_path")?, "projectIcon":parsed("project_icon_json")?,
            "scripts":parsed("scripts_json")?, "trackedFolders":parsed("tracked_folders_json")?,
            "pinnedAt":optional("pinned_at")?, "archivedAt":optional("archived_at")?,
            "createdAt":text("created_at")?, "updatedAt":text("updated_at")?
        });
        if include_deleted {
            project["deletedAt"] = json!(optional("deleted_at")?);
        }
        projects.push(project);
    }
    Ok(projects)
}

pub fn thread_rows(db: &Connection, archived: bool, id: Option<&str>) -> Result<Vec<Value>> {
    let mut threads = Vec::new();
    // The single-thread path must use the primary key on every write.
    let mut query = db.prepare_cached(if id.is_some() {
        concat!(include_str!("shell_threads.sql"), " AND t.thread_id=?2")
    } else {
        concat!(
            include_str!("shell_threads.sql"),
            " ORDER BY t.created_at,t.thread_id"
        )
    })?;
    let mut rows = match id {
        Some(id) => query.query(rusqlite::params![archived, id])?,
        None => query.query([archived])?,
    };
    while let Some(row) = rows.next()? {
        ensure!(
            !row.get::<_, bool>("unsupported")?,
            "Unsupported run or pending card in snapshot"
        );
        let thread: Value = serde_json::from_str(&row.get::<_, String>(2)?)?;
        ensure!(
            thread["id"] == row.get::<_, String>(0)?
                && thread["projectId"] == row.get::<_, String>(1)?
                && thread["archivedAt"].is_null() != archived,
            "Unsupported thread projection"
        );
        threads.push(shell_thread(&thread, row)?);
    }
    Ok(threads)
}

fn shell_thread(thread: &Value, row: &rusqlite::Row<'_>) -> Result<Value> {
    let text = |key: &str| row.get::<_, Option<String>>(key);
    let pending = if let Some(id) = text("runtime_request_id")? {
        json!({
            "id":id, "kind":row.get::<_,String>("kind")?, "createdAt":row.get::<_,String>("pending_at")?,
            "blocking":row.get::<_,bool>("blocking")?
        })
    } else {
        Value::Null
    };
    let mut pending = pending;
    if (pending.is_null() || pending["kind"] == "user_input")
        && let Some(raw) = text("waiting_card")?
    {
        let item: Value = serde_json::from_str(&raw)?;
        let at = item["startedAt"]
            .as_str()
            .or_else(|| item["updatedAt"].as_str())
            .context("Missing card timestamp")?;
        if pending["createdAt"]
            .as_str()
            .is_none_or(|other| other <= at)
        {
            pending = json!({"id":item["id"],"createdAt":at,"kind":"user_input","userOnly":true,"blocking":true});
        }
    }
    let count = row.get::<_, u64>("item_count")?;
    let mut shell = json!({
        "runningSubagentCount":row.get::<_,u64>("active_children")?,
        "latestRunId":text("run_id")?, "activeRunId":text("active_id")?, "pendingRuntimeRequest":pending,
        "status":text("status")?.as_deref().unwrap_or("idle"),
        "activityRunStatus":text("activity_status")?, "activityRunStartedAt":text("activity_started")?,
        "latestRunRequestedAt":text("requested_at")?, "latestRunStartedAt":text("started_at")?,
        "latestRunCompletedAt":text("completed_at")?, "latestRunStopRequested":row.get::<_,bool>("stop_requested")?,
        "latestVisibleMessage":null, "latestUserMessageAt":text("latest_prompt")?,
        "latestUserAuthoredMessageAt":text("latest_authored")?,
        "hasActionableProposedPlan":row.get::<_,bool>("has_plan")?,
        "itemCount":count, "visibleItemCount":count, "settledOverride":null, "settledAt":null
    });
    if let Some(messages) = thread["guestShare"]["messages"].as_array() {
        shell["pendingGuestMessageCount"] =
            json!(messages.iter().filter(|m| m["status"] == "pending").count());
    }
    if row.get::<_, bool>("handoff_blocked")? {
        shell["handoffBlocked"] = Value::Bool(true);
    }
    // Do not forward raw thread payloads. The shell has a narrower contract than a full thread.
    for field in [
        "id",
        "projectId",
        "title",
        "providerInstanceId",
        "modelSelection",
        "runtimeMode",
        "interactionMode",
        "branch",
        "worktreePath",
        "lineage",
        "forkedFrom",
        "activeProviderThreadId",
        "createdAt",
        "updatedAt",
        "archivedAt",
        "deletedAt",
    ] {
        let Some(value) = thread.get(field) else {
            anyhow::bail!("Missing thread field {field}");
        };
        shell[field] = value.clone();
    }
    for field in [
        "createdBy",
        "creationSource",
        "historyOrigin",
        "linkOrigin",
        "delegatedFrom",
        "workflowRun",
        "handoff",
        "linkedPullRequest",
        "branchPullRequest",
        "pullRequests",
        "toolOverrides",
        "tags",
        "opens",
        "autoSettleDisabledAt",
        "limitRecovery",
        "issues",
        "settledOverride",
        "settledAt",
        "unsettledAt",
        "snoozedUntil",
        "snoozedAt",
        "pinnedAt",
        "pinOrderKey",
        "activeOrderKey",
        "activeOrderAt",
        "threadColor",
        "lastVisitedAt",
    ] {
        if let Some(value) = thread.get(field) {
            shell[field] = value.clone();
        }
    }
    Ok(shell)
}
