pub(crate) mod managed;
pub(crate) mod metadata;
use crate::{
    command::{Change, required},
    shell,
    store::Store,
};
use anyhow::{Context, Result, ensure};
use chrono::{SecondsFormat, Utc};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc};
use uuid::Uuid;

pub(crate) fn configuration(root: &Path) -> Result<Value> {
    use std::io::Read;
    let file = match crate::files::open_asset(root, Path::new("cadre.json")) {
        Ok(file) => file,
        Err(err)
            if err
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            return Ok(Value::Null);
        }
        Err(err) => return Err(err),
    };
    ensure!(file.metadata()?.is_file(), "Invalid cadre.json");
    let mut bytes = Vec::new();
    file.take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= 1024 * 1024,
        "Project configuration too large"
    );
    let config: Value = serde_json::from_slice(&bytes)?;
    ensure!(config.is_object(), "Invalid cadre.json");
    Ok(config)
}

fn as_project(mut row: Value) -> Value {
    if row.get("deletedAt").is_none() {
        row["deletedAt"] = Value::Null;
    }
    row.as_object_mut().unwrap().remove("hasCustomTitle");
    row
}

fn load(db: &Connection, id: &str) -> Result<Value> {
    shell::project_rows(db, Some(id))?
        .pop()
        .context("Missing project")
}

// Resolve only existing directories. A metadata command must never create a checkout or run a script.
fn directory(input: &Value, key: &str) -> Result<String> {
    let value = Path::new(required(input, key)?);
    ensure!(
        value.is_absolute()
            && !required(input, key)?.replace('\\', "/").starts_with("//")
            && value.is_dir(),
        "An existing local directory is required"
    );
    Ok(value
        .canonicalize()?
        .to_str()
        .context("Invalid path")?
        .to_owned())
}

fn folders(input: &Value, key: &str) -> Result<Value> {
    let mut rows = Vec::new();
    if let Some(value) = input.get(key) {
        let list = value.as_array().context("Expected folders")?;
        ensure!(list.len() <= 128, "Too many folders");
        for entry in list {
            let path = directory(entry, "path")?;
            let name = required(entry, "name")?;
            ensure!(
                name.encode_utf16().count() <= 128
                    && !rows.iter().any(|row: &Value| row["path"] == path),
                "Invalid tracked folder"
            );
            rows.push(json!({"path":path,"name":name}));
        }
    }
    Ok(Value::Array(rows))
}

fn prepare(input: &Value) -> Result<Value> {
    let mut value = input.clone();
    match required(input, "type")? {
        "project.create" if input["createWorkspaceRootIfMissing"] == true => {
            let path = Path::new(required(input, "workspaceRoot")?);
            ensure!(
                path.is_absolute()
                    && !path
                        .components()
                        .any(|c| c == std::path::Component::ParentDir)
                    && !required(input, "workspaceRoot")?
                        .replace('\\', "/")
                        .starts_with("//"),
                "Invalid project folder"
            );
            let anchor = path
                .ancestors()
                .find(|p| p.exists())
                .context("Missing project parent")?;
            ensure!(anchor.is_dir(), "Expected a directory");
            let parent = anchor.canonicalize()?;
            value["workspaceRoot"] = json!(if anchor == path {
                parent
            } else {
                parent.join(path.strip_prefix(anchor)?)
            });
        }
        "project.create" | "project.update" if input.get("workspaceRoot").is_some() => {
            value["workspaceRoot"] = json!(directory(input, "workspaceRoot")?)
        }
        "project.update" | "project.delete" => {}
        _ => anyhow::bail!("Unsupported project mutation"),
    }
    for key in ["trackedFolders", "trackFolders"] {
        if input.get(key).is_some() {
            value[key] = folders(input, key)?;
        }
    }
    if let Some(removed) = input.get("untrackFolders") {
        ensure!(
            removed.as_array().is_some_and(|list| list
                .iter()
                .all(|entry| entry.as_str().is_some_and(|s| Path::new(s).is_absolute()))),
            "Expected absolute paths"
        );
    }
    Ok(value)
}

// Merge deltas against the row held by the transaction. Clients may have read different snapshots.
fn extra_folders(input: &Value, current: &Value, root: &str) -> Result<Value> {
    let stored = current["trackedFolders"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let listed = input["trackedFolders"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(stored);
    let mut rows: Vec<_> = stored
        .iter()
        .filter(|f| f["discovered"] == true)
        .cloned()
        .collect();
    let kept = listed.iter().filter(|f| {
        !input["untrackFolders"]
            .as_array()
            .is_some_and(|removed| removed.contains(&f["path"]))
    });
    for entry in kept.chain(input["trackFolders"].as_array().into_iter().flatten()) {
        ensure!(
            entry["path"] != root,
            "Main directory cannot also be an extra folder"
        );
        if !rows.iter().any(|row| row["path"] == entry["path"]) {
            rows.push(entry.clone());
        }
    }
    ensure!(rows.len() <= 128, "Too many folders");
    Ok(Value::Array(rows))
}

fn apply(db: &Connection, input: &Value, id: &str, now: &str) -> Result<(&'static str, Value)> {
    let keys = input
        .as_object()
        .context("Invalid project command")?
        .keys()
        .filter(|k| !matches!(k.as_str(), "type" | "commandId" | "projectId"));
    match required(input, "type")? {
        "project.create" => {
            ensure!(
                keys.into_iter().all(|k| matches!(
                    k.as_str(),
                    "title"
                        | "workspaceRoot"
                        | "trackedFolders"
                        | "createWorkspaceRootIfMissing"
                        | "defaultModelSelection"
                        | "scripts"
                )) && input
                    .get("createWorkspaceRootIfMissing")
                    .is_none_or(Value::is_boolean),
                "Unsupported project settings"
            );
            let root = required(input, "workspaceRoot")?;
            let title = required(input, "title")?;
            metadata::validate(input, &Value::Null)?;
            let scripts = input.get("scripts").cloned().unwrap_or_else(|| json!([]));
            let tracked = extra_folders(input, &Value::Null, root)?;
            ensure!(db.execute("INSERT INTO projection_projects
                (project_id,title,workspace_root,scripts_json,tracked_folders_json,created_at,updated_at,default_model_selection_json)
                SELECT ?1,?2,?3,?6,?4,?5,?5,?7 WHERE NOT EXISTS (
                    SELECT 1 FROM projection_projects WHERE deleted_at IS NULL AND workspace_root=?3)",
                params![id,title,root,tracked.to_string(),now,scripts.to_string(),metadata::optional(&input["defaultModelSelection"])])?==1,"Duplicate workspace");
            Ok((
                "project.created",
                json!({"projectId":id,"title":title,"workspaceRoot":root,
                "defaultModelSelection":input["defaultModelSelection"],"faviconPath":null,"projectIcon":null,"scripts":scripts,
                "trackedFolders":tracked,"createdAt":now,"updatedAt":now}),
            ))
        }
        "project.update" => {
            let current = load(db, id)?;
            metadata::validate(input, &current)?;
            let mut event = json!({"projectId":id,"updatedAt":now});
            for key in keys {
                match key.as_str() {
                    "title" => event["title"] = json!(required(input, key)?),
                    "autoPull" => {
                        event[key] =
                            json!(input[key].as_bool().context("Invalid auto-pull setting")?)
                    }
                    "workspaceRoot" => {
                        let path = required(input, key)?;
                        if current[key] != path {
                            ensure!(!db.query_row("SELECT EXISTS(SELECT 1 FROM projection_projects WHERE workspace_root=?2 AND deleted_at IS NULL)
                                OR EXISTS(SELECT 1 FROM orchestration_v2_projection_threads WHERE project_id=?1 AND deleted_at IS NULL)",[id,path],|r|r.get::<_,bool>(0))?,
                                "Project folder is in use");
                            ensure!(
                                !Path::new(path).starts_with(
                                    managed::scratch(db)?
                                        .parent()
                                        .context("Missing workspace home")?
                                ) && current[key]
                                    != managed::scratch(db)?.to_str().unwrap_or_default(),
                                "Reserved folder"
                            );
                        }
                        event[key] = json!(path);
                    }
                    "defaultModelSelection"
                    | "defaultThreadEnvMode"
                    | "projectIcon"
                    | "faviconPath"
                    | "scripts" => event[key] = input[key].clone(),
                    "pinned" | "archived" => {
                        let field = if key == "pinned" {
                            "pinnedAt"
                        } else {
                            "archivedAt"
                        };
                        event[field] = if input[key].as_bool().context("Expected boolean")? {
                            json!(current[field].as_str().unwrap_or(now))
                        } else {
                            Value::Null
                        };
                    }
                    "trackedFolders" | "trackFolders" | "untrackFolders" => {
                        if event["trackedFolders"].is_null() {
                            event["trackedFolders"] = extra_folders(
                                input,
                                &current,
                                input["workspaceRoot"]
                                    .as_str()
                                    .unwrap_or(required(&current, "workspaceRoot")?),
                            )?;
                        }
                    }
                    _ => anyhow::bail!("Unsupported project change"),
                }
            }
            ensure!(event.as_object().unwrap().len() > 2, "Empty project change");
            let field = |key: &str| event.get(key).unwrap_or(&current[key]);
            ensure!(
                !field("trackedFolders")
                    .as_array()
                    .is_some_and(|folders| folders
                        .iter()
                        .any(|f| f["path"] == field("workspaceRoot").as_str().unwrap_or_default())),
                "Duplicate folder"
            );
            db.execute("UPDATE projection_projects SET title=coalesce(?2,title),
                has_custom_title=CASE WHEN ?2 IS NULL THEN has_custom_title ELSE 1 END,
                pinned_at=?3,archived_at=?4,tracked_folders_json=?5,updated_at=?6,
                default_model_selection_json=?7,default_thread_env_mode=?8,project_icon_json=?9,favicon_path=?10,scripts_json=?11,workspace_root=?12,auto_pull=?13
                WHERE project_id=?1",
                params![id,event["title"].as_str(),field("pinnedAt").as_str(),field("archivedAt").as_str(),field("trackedFolders").to_string(),now,
                    metadata::optional(field("defaultModelSelection")),field("defaultThreadEnvMode").as_str(),metadata::optional(field("projectIcon")),
                    field("faviconPath").as_str(),field("scripts").to_string(),field("workspaceRoot").as_str(),field("autoPull").as_bool()])?;
            Ok(("project.meta-updated", event))
        }
        "project.delete" => {
            ensure!(
                keys.into_iter().all(|k| matches!(
                    k.as_str(),
                    "force" | "expectedThreadIds" | "snapshotSequence"
                )),
                "Invalid removal"
            );
            ensure!(db.execute("UPDATE projection_projects SET deleted_at=?2,updated_at=?2 WHERE project_id=?1 AND deleted_at IS NULL",[id,now])?==1,"Missing project");
            Ok(("project.deleted", json!({"projectId":id,"deletedAt":now})))
        }
        _ => anyhow::bail!("Unsupported project mutation"),
    }
}

fn removal_row(db: &Connection, id: &str) -> Result<Value> {
    shell::project_rows_with_deleted(db, Some(id), true)?
        .pop()
        .filter(|r| r["deletedAt"].is_string())
        .context("Missing deleted project")
}

fn delete_threads(
    tx: &Connection,
    input: &Value,
    id: &str,
    now: &str,
    command: &str,
    check: impl FnMut(&str) -> Result<()>,
) -> Result<Vec<Change>> {
    let project = load(tx, id)?;
    ensure!(
        project["workspaceRoot"] != managed::scratch(tx)?.to_str().unwrap_or_default(),
        "Cannot delete scratch project"
    );
    let mut query = tx.prepare(
        "SELECT thread_id FROM orchestration_v2_projection_threads
        WHERE project_id=?1 AND deleted_at IS NULL ORDER BY created_at DESC,rowid DESC",
    )?;
    let threads = query
        .query_map([id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    ensure!(
        input.get("force").is_none_or(Value::is_boolean)
            && (threads.is_empty() || input["force"] == true),
        "Project still has threads"
    );
    if let Some(expected) = input.get("expectedThreadIds") {
        let expected = expected.as_array().context("Invalid thread list")?;
        ensure!(expected.iter().all(Value::is_string), "Invalid thread list");
        for thread in &threads {
            if !expected.iter().any(|value| value == thread) {
                let snapshot = input["snapshotSequence"]
                    .as_u64()
                    .context("Unconfirmed thread")?;
                let latest:Option<u64>=tx.query_row("SELECT max(sequence) FROM orchestration_events WHERE aggregate_kind='thread' AND stream_id=?1",[thread],|r|r.get(0))?;
                ensure!(
                    latest.is_some_and(|n| n <= snapshot),
                    "Project gained a thread"
                );
            }
        }
    } else {
        ensure!(
            input.get("snapshotSequence").is_none(),
            "Missing thread list"
        );
    }
    delete_thread_batch(tx, threads, now, command, check)
}

pub(crate) fn delete_thread_batch(
    tx: &Connection,
    threads: Vec<String>,
    now: &str,
    command: &str,
    mut check: impl FnMut(&str) -> Result<()>,
) -> Result<Vec<Change>> {
    let mut updates = Vec::new();
    for thread in threads {
        check(&thread)?;
        updates.push(crate::command::delete_for_project(
            tx, &thread, now, command,
        )?);
    }
    if let Some(change) = updates.last() {
        ensure!(tx.execute("UPDATE orchestration_v2_projection_metadata SET last_sequence=?1,updated_at=?2 WHERE projection_name='thread-projections' AND last_sequence<?1",params![change.sequence,now])?==1,"Projection cursor mismatch");
    }
    Ok(updates)
}

impl Store {
    pub fn projects(&self) -> Result<Value> {
        let projects = if self.db.is_some() {
            shell::project_rows(&*self.connection()?, None)?
                .into_iter()
                .map(as_project)
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let updated = projects
            .iter()
            .filter_map(|p| p["updatedAt"].as_str())
            .max()
            .unwrap_or("1970-01-01T00:00:00.000Z");
        Ok(json!({"projects":projects,"updatedAt":updated}))
    }

    pub fn mutate_project(&self, input: &Value) -> Result<Value> {
        self.mutate_checked(input, false, |_| {
            anyhow::bail!("Thread removal requires a terminal check")
        })
    }

    pub(crate) fn mutate_checked(
        &self,
        input: &Value,
        allow_create_folder: bool,
        check: impl FnMut(&str) -> Result<()>,
    ) -> Result<Value> {
        let changes = self.changes.as_ref().context("Read-only workspace")?;
        let id = required(input, "projectId")?;
        let command = required(input, "commandId")?;
        // Resolve paths outside the transaction. A retry stays valid even if a directory has moved.
        let prepared = prepare(input);
        let mut db = self.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let old: Option<String> = tx
            .query_row(
                "SELECT request FROM cadre_commands WHERE command_id=?1",
                [command],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(old) = old {
            ensure!(
                serde_json::from_str::<Value>(&old)? == *input,
                "Command id was reused"
            );
            return Ok(as_project(if input["type"] == "project.delete" {
                removal_row(&tx, id)?
            } else {
                load(&tx, id)?
            }));
        }
        ensure!(!tx.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_v2_command_receipts WHERE command_id=?1)",
            [command],|r|r.get::<_,bool>(0))?,"Thread command id already exists");
        let now = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
        let prepared = prepared?;
        let removed = if prepared["type"] == "project.delete" {
            delete_threads(&tx, &prepared, id, &now, command, check)?
        } else {
            vec![]
        };
        let change = record(&tx, &prepared, input, &now)?;
        // Resolve retries and validate the full mutation before touching the filesystem.
        let mut created = Vec::new();
        let commit = (|| -> Result<()> {
            if prepared["type"] == "project.create"
                && prepared["createWorkspaceRootIfMissing"] == true
            {
                let path = Path::new(required(&prepared, "workspaceRoot")?);
                let home = managed::scratch(&tx)?;
                ensure!(
                    !path.starts_with(home.parent().context("Missing workspace home")?),
                    "Reserved project folder"
                );
                let missing: Vec<_> = path.ancestors().take_while(|p| !p.exists()).collect();
                ensure!(
                    missing.is_empty() || allow_create_folder,
                    "Creating a folder requires file write access"
                );
                for dir in missing.into_iter().rev() {
                    let parent = dir.parent().context("Missing parent")?;
                    ensure!(parent.canonicalize()? == parent, "Project folder moved");
                    std::fs::create_dir(dir)?;
                    created.push(dir);
                }
                ensure!(
                    path.is_dir() && path.canonicalize()? == path,
                    "Project folder moved"
                );
            }
            tx.commit()?;
            Ok(())
        })();
        if let Err(error) = commit {
            for dir in created.into_iter().rev() {
                let _ = std::fs::remove_dir(dir);
            }
            return Err(error);
        }
        if prepared["type"] == "project.create"
            && let Some(initialize) = &self.on_project_created
        {
            initialize(id, Path::new(required(&prepared, "workspaceRoot")?));
        }
        for thread in removed {
            let _ = changes.send(Arc::new(thread));
        }
        let result = as_project(change.shell.clone());
        let _ = changes.send(Arc::new(change));
        Ok(result)
    }
}

fn record(tx: &Connection, prepared: &Value, input: &Value, now: &str) -> Result<Change> {
    let id = required(input, "projectId")?;
    let command = required(input, "commandId")?;
    let (kind, event) = apply(tx, prepared, id, now)?;
    let sequence: u64 = tx.query_row(
        "INSERT INTO orchestration_events
            (event_id,aggregate_kind,stream_id,stream_version,event_type,occurred_at,command_id,
             correlation_id,actor_kind,payload_json,metadata_json,application_event_version)
            VALUES(?1,'project',?2,coalesce((SELECT max(stream_version)+1 FROM orchestration_events
                WHERE aggregate_kind='project' AND stream_id=?2),0),?3,?4,?5,?5,'user',?6,'{}',1)
            RETURNING sequence",
        params![
            Uuid::new_v4().to_string(),
            id,
            kind,
            now,
            command,
            event.to_string()
        ],
        |r| r.get(0),
    )?;
    let command_type = match kind {
        "project.created" => "project.create",
        "project.deleted" => "project.delete",
        _ => "project.meta.update",
    };
    tx.execute("INSERT INTO orchestration_command_receipts(command_id,aggregate_kind,aggregate_id,accepted_at,
            result_sequence,status,command_type) VALUES(?1,'project',?2,?3,?4,'accepted',?5)",
            params![command,id,now,sequence,command_type])?;
    tx.execute(
        "INSERT INTO cadre_commands(command_id,request) VALUES(?1,?2)",
        params![command, input.to_string()],
    )?;
    let shell = if kind == "project.deleted" {
        removal_row(tx, id)?
    } else {
        load(tx, id)?
    };
    Ok(Change {
        delta: None,
        sequence,
        event: None,
        shell,
    })
}
