use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags, params_from_iter};
use serde_json::{Map, Value, json};
use std::{collections::HashMap, path::Path, sync::Mutex};

use crate::command::Change;
use std::sync::Arc;
use tokio::sync::broadcast;

type ProjectInitializer = Box<dyn Fn(&str, &Path) + Send + Sync>;

pub struct Store {
    pub(crate) on_project_created: Option<ProjectInitializer>,
    pub(crate) db: Option<Mutex<Connection>>,
    pub(crate) changes: Option<broadcast::Sender<Arc<Change>>>,
}

impl Store {
    pub fn open(dir: &Path) -> Result<Self> {
        let file = dir.join("statev2.sqlite");
        if !file.try_exists()? {
            return Ok(Self {
                on_project_created: None,
                db: None,
                changes: None,
            });
        }
        ensure!(
            file.symlink_metadata()?.is_file(),
            "Expected a regular SQLite backup"
        );
        for suffix in ["-wal", "-shm", "-journal"] {
            ensure!(
                !dir.join(format!("statev2.sqlite{suffix}")).try_exists()?,
                "Use a standalone SQLite backup without journal files"
            );
        }
        // A WAL-mode backup can otherwise create -wal/-shm sidecars even when opened read-only.
        let mut uri = url::Url::from_file_path(&file)
            .map_err(|_| anyhow::anyhow!("Invalid snapshot path"))?;
        uri.set_query(Some("immutable=1"));
        let db = Connection::open_with_flags(
            uri.as_str(),
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_URI
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;

        db.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF; BEGIN;")?;
        // Refuse a legacy database instead of presenting an empty environment.
        db.prepare(
            "SELECT thread_id, title, project_id, deleted_at, payload_json
            FROM orchestration_v2_projection_threads LIMIT 0",
        )
        .context("Expected a Cadre v2 projection database")?;
        Ok(Self {
            on_project_created: None,
            db: Some(Mutex::new(db)),
            changes: None,
        })
    }

    pub fn import(dir: &Path, source: &Path) -> Result<()> {
        ensure!(
            !dir.join("statev2.sqlite").try_exists()?,
            "Import requires an empty Cadre workspace"
        );
        Self::copy_snapshot(dir, source)
    }

    fn copy_snapshot(dir: &Path, source: &Path) -> Result<()> {
        let workspace = dir.join("workspace.sqlite");
        ensure!(
            !workspace.try_exists()?,
            "Import requires an empty Cadre workspace"
        );
        ensure!(
            source
                .file_name()
                .is_some_and(|name| name == "statev2.sqlite")
                && source.symlink_metadata()?.is_file(),
            "Expected a standalone statev2.sqlite backup"
        );
        let source = source.canonicalize()?;
        let parent = source.parent().context("Invalid snapshot directory")?;
        let snapshot = Self::open(parent)?;
        let db = snapshot.connection()?;
        ensure!(
            db.query_row("PRAGMA quick_check", [], |row| row.get::<_, String>(0))? == "ok",
            "SQLite snapshot failed integrity check"
        );
        let mut uri = url::Url::from_file_path(&source)
            .map_err(|_| anyhow::anyhow!("Invalid snapshot path"))?;
        uri.set_query(Some("mode=ro&immutable=1"));
        let tmp = tempfile::NamedTempFile::new_in(dir)?;
        {
            let mut target = Connection::open(tmp.path())?;
            target.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA synchronous=FULL;")?;
            target.execute("ATTACH DATABASE ?1 AS snapshot", [uri.as_str()])?;
            let tx = target.transaction()?;
            tx.execute_batch(include_str!("schema.sql"))?;
            tx.execute_batch("DELETE FROM orchestration_v2_projection_metadata;")?;
            // Select only our own data tables and columns. Never inherit source triggers,
            // server credentials, paired devices, scheduled work or extension tables.
            let tables = tx.prepare("SELECT name FROM main.sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%'")?
                .query_map([], |row| row.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            for table in tables {
                ensure!(tx.query_row("SELECT EXISTS(SELECT 1 FROM snapshot.sqlite_schema WHERE type='table' AND name=?1)",
                    [&table], |row| row.get::<_,bool>(0))?, "Missing v2 table {table}");
                let columns = tx
                    .prepare(&format!("SELECT * FROM main.{table} LIMIT 0"))?
                    .column_names()
                    .join(",");
                tx.execute(&format!("INSERT INTO main.{table} ({columns}) SELECT {columns} FROM snapshot.{table}"), [])
                    .with_context(||format!("Incompatible v2 data in {table}"))?;
            }
            tx.execute_batch(
                "CREATE TABLE cadre_commands(command_id TEXT PRIMARY KEY, request TEXT NOT NULL);",
            )?;
            if db.table_exists(None, "home_widgets")? {
                tx.execute_batch("CREATE TABLE home_widgets(widget_id TEXT PRIMARY KEY,title TEXT NOT NULL,
                    elements_json TEXT NOT NULL,thread_id TEXT,created_at TEXT NOT NULL,updated_at TEXT NOT NULL);
                    INSERT INTO main.home_widgets SELECT widget_id,title,elements_json,thread_id,created_at,updated_at
                    FROM snapshot.home_widgets;")?;
            }
            if db.table_exists(None, "workflow_runs")? {
                // Retain history without importing webhook credentials, wait tokens or runnable input.
                tx.execute_batch("CREATE TABLE workflow_runs AS SELECT run_id,workflow,version,title,status,detail,result_json,
                    pauses,started_at,updated_at,ended_at,parent_run_id,parent_wait,tags_json,subject_json,subject_url,
                    subject_key,subject_kind FROM snapshot.workflow_runs ORDER BY rowid;
                    CREATE UNIQUE INDEX snapshot_run ON workflow_runs(run_id);
                    CREATE TABLE workflow_steps AS SELECT run_id,name,kind,status,attempts,detail,thread_id,environment_id,
                    result_json,said,started_at,ended_at FROM snapshot.workflow_steps ORDER BY rowid;
                    CREATE INDEX snapshot_step ON workflow_steps(run_id);
                    CREATE TABLE workflow_waits AS SELECT run_id,name,request_json,opened_at,signalled_at
                    FROM snapshot.workflow_waits ORDER BY rowid;
                    CREATE TABLE workflow_run_references AS SELECT run_id,kind,key,address_json,title,url,state,steps_json,origin
                    FROM snapshot.workflow_run_references ORDER BY rowid;
                    CREATE INDEX snapshot_reference ON workflow_run_references(run_id);")?;
                if db.table_exists(None, "workflow_run_result_previews")? {
                    tx.execute_batch("CREATE TABLE workflow_run_result_previews AS
                        SELECT run_id,preview_json FROM snapshot.workflow_run_result_previews;
                        CREATE UNIQUE INDEX snapshot_preview ON workflow_run_result_previews(run_id);")?;
                }
            }
            register_snapshot_threads(&tx)?;
            validate_workspace(&tx)?;
            tx.commit()?;
        }
        tmp.as_file().sync_all()?;
        tmp.persist_noclobber(workspace)?;
        Ok(())
    }

    pub fn can_edit(&self) -> bool {
        self.changes.is_some()
    }

    pub fn editable(dir: &Path) -> Result<Self> {
        let file = dir.join("workspace.sqlite");
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        if !file.try_exists()? {
            let snapshot = dir.join("statev2.sqlite");
            if snapshot.try_exists()? {
                Self::copy_snapshot(dir, &snapshot)?;
            } else {
                let tmp = tempfile::NamedTempFile::new_in(dir)?;
                {
                    let target = Connection::open_with_flags(tmp.path(), flags)?;
                    target.execute_batch(include_str!("schema.sql"))?;
                    target.execute_batch("PRAGMA trusted_schema=OFF;
                        CREATE TABLE cadre_commands(command_id TEXT PRIMARY KEY, request TEXT NOT NULL);")?;
                    validate_workspace(&target)?;
                }
                tmp.persist_noclobber(&file)?;
            }
        }
        ensure!(
            file.symlink_metadata()?.is_file(),
            "Expected a preview workspace"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ensure!(
                file.metadata()?.nlink() == 1,
                "Refusing a hard-linked workspace"
            );
        }
        let db = Connection::open_with_flags(file, flags)?;
        db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON;")?;
        validate_workspace(&db)?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS cadre_portable_threads(thread_id TEXT PRIMARY KEY);
            CREATE TABLE IF NOT EXISTS cadre_connect_replay(digest BLOB PRIMARY KEY,until_s INTEGER NOT NULL) WITHOUT ROWID;
            CREATE INDEX IF NOT EXISTS cadre_connect_until ON cadre_connect_replay(until_s);
            CREATE TABLE IF NOT EXISTS cadre_connect_activity (
                link_id TEXT NOT NULL,thread_id TEXT NOT NULL,fingerprint TEXT,PRIMARY KEY(link_id,thread_id)
            ) WITHOUT ROWID;
            CREATE TABLE IF NOT EXISTS cadre_connect_preferences(id INTEGER PRIMARY KEY CHECK(id=1),publish_activity INTEGER NOT NULL CHECK(publish_activity IN(0,1)));
            CREATE TABLE IF NOT EXISTS cadre_acp_active (
                thread_id TEXT PRIMARY KEY, run_id TEXT UNIQUE NOT NULL, reply_id TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS cadre_pr_watches (
              thread_id TEXT, repository TEXT, number INTEGER, generation TEXT NOT NULL, PRIMARY KEY(thread_id,repository,number)
            );
            CREATE TABLE IF NOT EXISTS cadre_review_guides (
                target TEXT PRIMARY KEY, owner TEXT, guide TEXT, run TEXT
            );
            UPDATE cadre_review_guides SET owner=NULL,run=NULL WHERE owner IS NOT NULL;
            CREATE TABLE IF NOT EXISTS cadre_checkpoint_pending (
                thread_id TEXT PRIMARY KEY, run_id TEXT UNIQUE NOT NULL
            );
            CREATE TABLE IF NOT EXISTS cadre_guest_sessions(thread_id TEXT PRIMARY KEY, share_id TEXT UNIQUE NOT NULL,invite BLOB,cookie BLOB);
            CREATE TABLE IF NOT EXISTS cadre_agent_feedback(report_id TEXT PRIMARY KEY,submitted_at TEXT NOT NULL,preview TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS cadre_peer_moves(thread_id TEXT PRIMARY KEY,body TEXT);
            CREATE TABLE IF NOT EXISTS cadre_peer_imports(thread_id TEXT PRIMARY KEY,digest TEXT NOT NULL,history TEXT NOT NULL);
            CREATE INDEX IF NOT EXISTS cadre_pending_transfers ON orchestration_v2_projection_context_transfers(target_thread_id,status);
            CREATE TABLE IF NOT EXISTS cadre_remote_tasks (
                task_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, generation TEXT NOT NULL, stop_requested INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE IF NOT EXISTS cadre_acp_resets (thread_id TEXT PRIMARY KEY);
            CREATE TABLE IF NOT EXISTS cadre_acp_queue (
                thread_id TEXT NOT NULL, run_id TEXT PRIMARY KEY
            );
            CREATE INDEX IF NOT EXISTS cadre_delegated_delivery ON orchestration_v2_projection_subagents(completion_delivery_state,completed_at) WHERE origin='app_owned';
            CREATE INDEX IF NOT EXISTS cadre_items_run_order ON orchestration_v2_projection_turn_items(run_id,thread_id,ordinal,type,status);
            CREATE INDEX IF NOT EXISTS cadre_latest_prompt ON orchestration_v2_projection_messages(thread_id,updated_at,message_id) WHERE role='user';
            CREATE INDEX IF NOT EXISTS cadre_subagent_status ON orchestration_v2_projection_subagents(thread_id,status,run_id);
            CREATE INDEX IF NOT EXISTS cadre_queue_thread ON cadre_acp_queue(thread_id);
            CREATE TABLE IF NOT EXISTS cadre_attachments (
                id TEXT PRIMARY KEY, metadata TEXT NOT NULL, digest BLOB NOT NULL,
                pending_since INTEGER
            );
            CREATE INDEX IF NOT EXISTS cadre_pending_attachments ON cadre_attachments(pending_since) WHERE pending_since IS NOT NULL;
            CREATE TABLE IF NOT EXISTS cadre_git_actions (
                action_id TEXT PRIMARY KEY, fingerprint BLOB NOT NULL, result TEXT
            );
            CREATE TEMP TABLE IF NOT EXISTS cadre_removing_worktrees (path TEXT PRIMARY KEY, task TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS cadre_layout_approvals (
                project_id TEXT NOT NULL, workspace_root TEXT NOT NULL, kind TEXT NOT NULL, command TEXT NOT NULL,
                PRIMARY KEY(project_id, workspace_root, kind)
            );
            CREATE TABLE IF NOT EXISTS cadre_git_worktrees (
                path TEXT PRIMARY KEY, source TEXT NOT NULL, base_ref TEXT
            );
            CREATE TABLE IF NOT EXISTS home_widgets (
                widget_id TEXT PRIMARY KEY, title TEXT NOT NULL, elements_json TEXT NOT NULL,
                thread_id TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS cadre_task_folders (
                root TEXT PRIMARY KEY, project_path TEXT UNIQUE NOT NULL, branch TEXT NOT NULL, data TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS cadre_flow_definitions (
                name TEXT PRIMARY KEY, source TEXT NOT NULL, version INTEGER NOT NULL, due INTEGER, hook TEXT UNIQUE, token TEXT
            );
            CREATE TABLE IF NOT EXISTS cadre_flow_runs (
                id TEXT PRIMARY KEY, name TEXT NOT NULL, status TEXT NOT NULL, started TEXT NOT NULL,
                summary TEXT NOT NULL, state TEXT NOT NULL, delivery TEXT UNIQUE
            );
            CREATE INDEX IF NOT EXISTS cadre_flow_active ON cadre_flow_runs(status);
            CREATE INDEX IF NOT EXISTS cadre_flow_recent ON cadre_flow_runs(started DESC);
            CREATE VIEW IF NOT EXISTS cadre_agent_runs AS
              SELECT rowid AS sequence,* FROM cadre_flow_runs
              WHERE (name GLOB 'cadre-agent-*' OR name GLOB 'cadre-room-*')
              AND json_type(state,'$.agentMessage')='text';
            CREATE TABLE IF NOT EXISTS cadre_web_apps (
                id TEXT PRIMARY KEY, title TEXT NOT NULL, author TEXT NOT NULL, updated_at TEXT NOT NULL,
                workflow_run TEXT NOT NULL, revision INTEGER NOT NULL, version INTEGER NOT NULL,
                html TEXT NOT NULL, data TEXT NOT NULL, previous_html TEXT, previous_title TEXT
            );
            CREATE TABLE IF NOT EXISTS cadre_web_app_writes (
                thread_id TEXT PRIMARY KEY, app_id TEXT NOT NULL REFERENCES cadre_web_apps(id) ON DELETE CASCADE
            );
            CREATE TABLE IF NOT EXISTS cadre_mini_apps (project TEXT NOT NULL,kind TEXT NOT NULL,body TEXT NOT NULL,revision INTEGER NOT NULL,PRIMARY KEY(project,kind));
            CREATE TABLE IF NOT EXISTS cadre_flow_revision (id INTEGER PRIMARY KEY CHECK(id=1), version INTEGER NOT NULL);
            INSERT OR IGNORE INTO cadre_flow_revision VALUES (1,0);
            CREATE TABLE IF NOT EXISTS cadre_tasks (
                id TEXT PRIMARY KEY, data TEXT NOT NULL, due INTEGER, message_id TEXT
            );
            CREATE INDEX IF NOT EXISTS cadre_tasks_due ON cadre_tasks(due);
            CREATE TABLE IF NOT EXISTS cadre_hooks (
                id TEXT PRIMARY KEY,token TEXT NOT NULL,secret TEXT
            );
            CREATE TABLE IF NOT EXISTS cadre_relay_deliveries (
                id TEXT PRIMARY KEY, seen_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS cadre_relay_expiry ON cadre_relay_deliveries(seen_at);
            CREATE TABLE IF NOT EXISTS cadre_deliveries (
                id TEXT PRIMARY KEY,task_id TEXT NOT NULL,received INTEGER NOT NULL,replay TEXT,cohort TEXT,data TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS cadre_deliveries_task ON cadre_deliveries(task_id,received);
            CREATE TABLE IF NOT EXISTS cadre_task_receipts (
                command_id TEXT PRIMARY KEY, task_id TEXT NOT NULL, request TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS cadre_codex_usage (
                thread_id TEXT NOT NULL, run_id TEXT NOT NULL, total INTEGER NOT NULL,
                at_ms INTEGER NOT NULL, model TEXT NOT NULL, input INTEGER NOT NULL,
                cached INTEGER NOT NULL, output INTEGER NOT NULL, reasoning INTEGER NOT NULL,
                PRIMARY KEY (run_id, total)
            );
            CREATE INDEX IF NOT EXISTS cadre_codex_usage_time ON cadre_codex_usage(at_ms);
            CREATE TABLE IF NOT EXISTS cadre_mcp_apps (
                thread_id TEXT NOT NULL, item_id TEXT NOT NULL, native_id TEXT NOT NULL,
                binding TEXT NOT NULL, attachment_id TEXT NOT NULL UNIQUE, server TEXT NOT NULL,
                tool TEXT NOT NULL, document BLOB NOT NULL, policy TEXT NOT NULL, note TEXT, updated_at TEXT,
                PRIMARY KEY(thread_id,item_id)
            );
            CREATE TABLE IF NOT EXISTS cadre_acp_sessions (
                thread_id TEXT PRIMARY KEY, binding TEXT NOT NULL, native_id TEXT NOT NULL
            );",
        )?;
        crate::workflows::repair_rooms(&db)?;
        let pending = db.prepare(
            "SELECT thread_id FROM orchestration_v2_projection_threads WHERE deleted_at IS NULL AND archived_at IS NULL
             AND json_extract(payload_json, '$.settledOverride') = 'settled'"
        )?.query_map([], |row| row.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        let store = Self {
            on_project_created: None,
            db: Some(Mutex::new(db)),
            changes: Some(broadcast::channel(128).0),
        };
        // Publish legacy rows through normal archive events so reconnecting clients drop their cached copies.
        for thread in pending {
            let command = json!({"type":"thread.archive","threadId":thread,"commandId":uuid::Uuid::new_v4().to_string()});
            if let Err(error) = store.dispatch(&command) {
                eprintln!(
                    "Cadre kept a protected thread in place during archive migration: {error}"
                );
            }
        }
        Ok(store)
    }

    pub(crate) fn connection(&self) -> Result<std::sync::MutexGuard<'_, Connection>> {
        self.db
            .as_ref()
            .context("A v2 snapshot is required")?
            .lock()
            .map_err(|_| anyhow::anyhow!("Database unavailable"))
    }

    pub fn snapshot(&self, archived: bool) -> Result<Value> {
        let db = self
            .db
            .as_ref()
            .map(|db| db.lock())
            .transpose()
            .map_err(|_| anyhow::anyhow!("Database unavailable"))?;
        crate::shell::snapshot(db.as_deref(), archived)
    }

    pub fn thread_info(&self, ids: &[String], include_project: bool) -> Result<Value> {
        let mut result = Map::new();
        if let Some(db) = &self.db {
            let db = db
                .lock()
                .map_err(|_| anyhow::anyhow!("Database unavailable"))?;
            for chunk in ids.chunks(500) {
                let placeholders = std::iter::repeat_n("?", chunk.len())
                    .collect::<Vec<_>>()
                    .join(",");
                let mut query = db.prepare(&format!(
                    "SELECT thread_id, title, project_id
                    FROM orchestration_v2_projection_threads
                    WHERE deleted_at IS NULL AND thread_id IN ({placeholders})"
                ))?;
                let mut rows = query.query(params_from_iter(chunk))?;
                while let Some(row) = rows.next()? {
                    let title: String = row.get(1)?;
                    let value = if include_project {
                        json!({"title": title, "projectId": row.get::<_, Option<String>>(2)?})
                    } else {
                        Value::String(title)
                    };
                    result.insert(row.get(0)?, value);
                }
            }
        }
        Ok(Value::Object(result))
    }

    pub fn worktree_threads(&self, root: &str) -> Result<Value> {
        let Some(db) = &self.db else {
            return Ok(json!({"threadIds": []}));
        };
        let bindings = {
            let db = db
                .lock()
                .map_err(|_| anyhow::anyhow!("Database unavailable"))?;
            let mut query = db.prepare("SELECT thread_id,
                    CASE WHEN json_valid(payload_json) THEN json_extract(payload_json, '$.worktreePath') END AS path
                FROM orchestration_v2_projection_threads WHERE deleted_at IS NULL AND path IS NOT NULL")?;
            query
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let resolved_root = real_path(root);
        let mut paths = HashMap::new();
        let mut ids = vec![];
        for (id, path) in &bindings {
            if *paths
                .entry(path.as_str())
                .or_insert_with(|| inside(root, path) || inside(&resolved_root, &real_path(path)))
            {
                ids.push(id);
            }
        }
        Ok(json!({"threadIds": ids}))
    }
}

fn register_snapshot_threads(db: &Connection) -> Result<()> {
    db.execute_batch("CREATE TABLE cadre_portable_threads(thread_id TEXT PRIMARY KEY);
        INSERT INTO cadre_portable_threads SELECT thread_id FROM orchestration_v2_projection_threads WHERE deleted_at IS NULL;")?;
    Ok(())
}

fn validate_workspace(db: &Connection) -> Result<()> {
    db.prepare("SELECT command_id, request FROM cadre_commands LIMIT 0")?;
    db.prepare(
        "SELECT command_id, result_sequence FROM orchestration_v2_command_receipts LIMIT 0",
    )?;
    db.prepare("SELECT stream_version, event_id, sequence FROM orchestration_events LIMIT 0")?;
    let version: i64 = db.query_row(
        "SELECT schema_version FROM orchestration_v2_projection_metadata
         WHERE projection_name='thread-projections'",
        [],
        |row| row.get(0),
    )?;
    ensure!(version == 1, "Unsupported thread projection schema");
    Ok(())
}

fn real_path(path: &str) -> String {
    // Never probe a UNC or device path, even when the slashes are mixed.
    let network = path
        .as_bytes()
        .get(..2)
        .is_some_and(|s| s.iter().all(|b| matches!(b, b'/' | b'\\')));
    if !network
        && Path::new(path).is_absolute()
        && let Ok(real) = Path::new(path).canonicalize()
    {
        return real.to_string_lossy().into_owned();
    }
    path.to_owned()
}

fn path_key(value: &str) -> String {
    let input = value.trim();
    let bytes = input.as_bytes();
    let drive = bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == 2 || matches!(bytes[2], b'/' | b'\\'));
    if drive || input.starts_with(r"\\") {
        let normalized = input.replace('/', r"\").to_lowercase();
        let key = normalized.trim_end_matches('\\');
        return if drive && key.len() == 2 && normalized.len() > 2 {
            format!("{key}\\")
        } else {
            key.to_string()
        };
    }
    let key = input.trim_end_matches('/');
    if key.is_empty() {
        input.to_string()
    } else {
        key.to_string()
    }
}

fn inside(root: &str, path: &str) -> bool {
    let root = path_key(root);
    let path = path_key(path);
    let separator = if root.starts_with(r"\\") || root.as_bytes().get(1..3) == Some(b":\\") {
        '\\'
    } else {
        '/'
    };
    path.strip_prefix(&root).is_some_and(|tail| {
        tail.is_empty() || root.ends_with(separator) || tail.starts_with(separator)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn never_creates_or_repairs_the_user_database() -> Result<()> {
        let home = tempfile::tempdir()?;
        let dir = home.path().canonicalize()?;
        let path = dir.join("statev2.sqlite");
        assert_eq!(Store::open(&dir)?.snapshot(false)?["projects"], json!([]));
        assert!(!path.exists());
        let db = Connection::open(&path)?;
        db.execute_batch("CREATE TABLE legacy(id TEXT);")?;
        drop(db);
        let before = fs::read(&path)?;
        assert!(Store::open(&dir).is_err());
        assert_eq!(fs::read(&path)?, before);
        fs::write(dir.join("statev2.sqlite-wal"), b"unfinished")?;
        assert!(Store::open(&dir).is_err());
        assert_eq!(fs::read(dir.join("statev2.sqlite-wal"))?, b"unfinished");
        Ok(())
    }

    #[test]
    fn imports_only_v2_data_and_never_replaces_a_workspace() -> Result<()> {
        let home = tempfile::tempdir()?;
        let backup = tempfile::tempdir()?;
        let source = backup.path().join("statev2.sqlite");
        let db = Connection::open(&source)?;
        db.execute_batch(include_str!("schema.sql"))?;
        db.execute_batch("INSERT INTO projection_projects(project_id,title,workspace_root,scripts_json,created_at,updated_at)
            VALUES('p','original','/tmp','[]','2026-01-01','2026-01-01');
            CREATE TABLE private_credentials(token TEXT);
            CREATE TRIGGER rewrite AFTER UPDATE ON projection_projects BEGIN DELETE FROM projection_projects; END;
            UPDATE orchestration_v2_projection_metadata SET schema_version=999;")?;
        drop(db);
        assert!(Store::import(home.path(), &source).is_err());
        assert!(!home.path().join("workspace.sqlite").exists());
        Connection::open(&source)?.execute(
            "UPDATE orchestration_v2_projection_metadata SET schema_version=1",
            [],
        )?;
        let original = fs::read(&source)?;
        Store::import(home.path(), &source)?;
        let store = Store::editable(&home.path().canonicalize()?)?;
        let db = store.connection()?;
        assert!(db.prepare("SELECT * FROM private_credentials").is_err());
        assert_eq!(
            db.execute(
                "UPDATE projection_projects SET title='changed' WHERE title='original'",
                []
            )?,
            1
        );
        assert!(Store::import(home.path(), &source).is_err());
        assert_eq!(
            db.query_row("SELECT title FROM projection_projects", [], |r| r
                .get::<_, String>(0))?,
            "changed"
        );
        assert_eq!(fs::read(source)?, original);
        Ok(())
    }

    #[test]
    fn handles_worktree_boundaries_and_foreign_paths() {
        assert!(inside("/tree/a/", "/tree/a/pkg"));
        assert!(!inside("/tree/a", "/tree/aa"));
        assert!(inside("C:/Work", r"c:\WORK\sub"));
        assert!(!inside("C:/Work", r"c:\WORKING"));
        assert!(inside(r"\\host\share", r"\\HOST\share\dir"));
        assert_eq!(real_path(r"/\host\share"), r"/\host\share");
    }
}
