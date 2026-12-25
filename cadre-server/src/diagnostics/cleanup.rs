//! Cleanup only targets Cadre-owned checkouts left by deleted conversations.
//! Reuse the explicit Git removal checks, with layout scripts disabled.
use super::{App, Feed, Permissions, ServiceReply};
use anyhow::Result;
use chrono::Utc;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

pub(super) struct Cleanup {
    running: tokio::sync::Mutex<()>,
    report: Mutex<Value>,
    events: Feed,
}

impl Default for Cleanup {
    fn default() -> Self {
        Self {
            running: Default::default(),
            report: Default::default(),
            events: tokio::sync::broadcast::channel(2).0,
        }
    }
}
struct Candidate {
    path: String,
    source: String,
    id: String,
    title: String,
    used: bool,
}

fn candidates(app: &App, id: Option<&str>) -> Result<(Vec<Candidate>, usize)> {
    if !app.store.can_edit() {
        return Ok((vec![], 0));
    }
    let db = app.store.connection()?;
    let mut query=db.prepare("WITH refs AS (
        SELECT thread_id,deleted_at,json_extract(payload_json,'$.worktreePath') AS path,
               json_extract(payload_json,'$.title') AS title
        FROM orchestration_v2_projection_threads
    ), removed AS (
        SELECT path,thread_id,title,row_number() OVER(PARTITION BY path ORDER BY deleted_at DESC,thread_id) AS n
        FROM refs WHERE path IS NOT NULL AND deleted_at IS NOT NULL AND (?1 IS NULL OR thread_id=?1)
    ) SELECT w.path,w.source,d.thread_id,d.title,
             EXISTS(SELECT 1 FROM refs WHERE path=w.path AND deleted_at IS NULL),count(*) OVER()
        FROM cadre_git_worktrees w JOIN removed d ON d.path=w.path AND d.n=1 ORDER BY w.path LIMIT 256")?;
    let mut rows = query.query([id])?;
    let mut total = 0;
    let mut items = Vec::new();
    while let Some(r) = rows.next()? {
        total = r.get::<_, usize>(5)?;
        items.push(Candidate {
            path: r.get(0)?,
            source: r.get(1)?,
            id: r.get(2)?,
            title: r.get(3)?,
            used: r.get(4)?,
        });
    }
    Ok((items, total))
}

impl Cleanup {
    pub fn subscribe(&self) -> ServiceReply {
        let last = self.report.lock().unwrap_or_else(|e| e.into_inner());
        (last.clone(), Some(self.events.subscribe()))
    }

    pub async fn run(
        &self,
        app: &App,
        mut access: Permissions,
        id: Option<String>,
    ) -> Result<Value, Value> {
        let _guard = self.running.lock().await;
        let started = Utc::now();
        let auto = id.is_some();
        let error = || json!({"_tag":"ServerSettingsError","settingsPath":"settings.json","operation":"read-file"});
        let owner = app.clone();
        let (items, total) = tokio::task::spawn_blocking(move || candidates(&owner, id.as_deref()))
            .await
            .map_err(|_| error())?
            .map_err(|_| error())?;
        access.terminal_operate = false;
        let mut entries = Vec::new();
        let mut removed = 0;
        for item in items {
            let reason = if item.used {
                Some("Another conversation uses this worktree.")
            } else if !app.settings.cleanup_deleted() {
                Some("Cleanup on deletion is disabled.")
            } else if !access.git_write {
                Some("Git write access is required.")
            } else {
                let input = json!({"cwd":item.source,"path":item.path});
                if crate::git::call(app, access, "vcs.removeWorktree", input)
                    .await
                    .is_ok()
                {
                    removed += 1;
                    None
                } else {
                    Some(
                        "The worktree has local changes, needs a layout command or could not be removed safely.",
                    )
                }
            };
            entries.push(json!({"kind":"worktree","outcome":if reason.is_none(){"removed"}else{"kept"},
                "reason":reason.unwrap_or("Conversation deleted."),"path":item.path,"projectPath":item.source,
                "threadId":item.id,"threadTitle":item.title,"bytes":null,"files":null}));
        }
        let result = json!({"trigger":if auto{"automatic"}else{"manual"},"startedAt":started,"finishedAt":Utc::now(),
            "counts":{"removed":removed,"kept":entries.len()-removed,"failed":0},"entries":entries,
            "omittedCount":total-entries.len(),"bytesFreed":0});
        if !auto || total > 0 {
            let mut last = self.report.lock().unwrap_or_else(|e| e.into_inner());
            *last = result.clone();
            let _ = self.events.send(Arc::new(result.clone()));
        }
        Ok(result)
    }
}

pub(crate) fn after_delete(app: App, access: Permissions, id: String) {
    tokio::spawn(async move {
        let _ = app.diagnostics.cleanup.run(&app, access, Some(id)).await;
    });
}
