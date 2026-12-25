//! Capture through a private Git index. Never move HEAD or stage a user's files.
use super::*;
mod diff;
mod rollback;
pub(super) use diff::diff;
use diff::range;

use crate::{command::Event, turn::Job};
pub(crate) use rollback::rollback;
use rusqlite::{Connection, params};
use uuid::Uuid;

pub(crate) struct Baseline(Vec<Snapshot>);

struct Snapshot {
    tree: Option<String>,
    root: PathBuf,
    repository: Option<(String, String)>,
}

fn repositories(db: &Connection, project: &str, cwd: &str) -> Result<Vec<Value>> {
    // An isolated task sees only its selected checkouts, never the project's original folders.
    let raw: Option<String> = db.query_row(
        "SELECT CASE WHEN p.workspace_root=?2 THEN p.tracked_folders_json ELSE json_extract(f.data,'$.repositories') END
         FROM projection_projects p LEFT JOIN cadre_task_folders f ON f.project_path=?2 AND json_extract(f.data,'$.projectId')=p.project_id
         WHERE p.project_id=?1 AND p.archived_at IS NULL AND p.deleted_at IS NULL",
        [project,cwd], |row|row.get(0))?;
    Ok(serde_json::from_str(raw.as_deref().unwrap_or("[]"))?)
}

impl Repo<'_> {
    async fn checkpoint_tree(&self) -> Result<String> {
        let dir = tempfile::tempdir()?;
        let index = dir.path().join("index");
        let base = if self
            .optional(&["rev-parse", "--verify", "HEAD"])
            .await?
            .is_some()
        {
            vec!["read-tree", "HEAD"]
        } else {
            vec!["read-tree", "--empty"]
        };
        for args in [base, vec!["add", "-A", "--", "."]] {
            ensure!(
                self.git
                    .run_index(self.cwd, &args, false, 1024, Some(&index))
                    .await?
                    .0,
                "Cannot build checkpoint index"
            );
        }
        let (ok, bytes) = self
            .git
            .run_index(self.cwd, &["write-tree"], false, 256, Some(&index))
            .await?;
        let tree = String::from_utf8(bytes)?.trim().to_owned();
        ensure!(
            ok && matches!(tree.len(), 40 | 64) && tree.bytes().all(|b| b.is_ascii_hexdigit()),
            "Checkpoint tree missing"
        );
        Ok(tree)
    }
}

pub(crate) async fn before(app: &App, job: &Job) -> Result<Baseline> {
    let git = app
        .git
        .as_ref()
        .filter(|g| g.checkpoints)
        .context("Checkpoints disabled")?;
    let (root, _) = registered(app, &job.cwd).await?;
    ensure!(root == Path::new(&job.cwd), "Workspace changed");
    let folders = {
        let owner = app.clone();
        let project = job.project.clone();
        let path = job.cwd.clone();
        tokio::task::spawn_blocking(move || {
            repositories(&*owner.store.connection()?, &project, &path)
        })
        .await??
    };
    let mut snapshots = vec![Snapshot {
        tree: None,
        root,
        repository: None,
    }];
    for folder in folders {
        let Some(path) = folder["worktreePath"]
            .as_str()
            .or_else(|| folder["path"].as_str())
        else {
            continue;
        };
        let Some(source) = folder["repositoryPath"]
            .as_str()
            .or_else(|| folder["path"].as_str())
        else {
            continue;
        };
        let Ok((root, _)) = registered(app, path).await else {
            continue;
        };
        if root != Path::new(path)
            || !root.join(".git").exists()
            || snapshots.iter().any(|s| s.root == root)
        {
            continue;
        }
        let Some(label) = folder["name"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| root.file_name()?.to_str())
        else {
            continue;
        };
        snapshots.push(Snapshot {
            tree: None,
            repository: Some((source.to_owned(), label.to_owned())),
            root,
        });
    }
    {
        let _access = git.access.read().await;
        for snapshot in &mut snapshots {
            let repo = Repo {
                git,
                cwd: &snapshot.root,
                base: None,
            };
            ensure!(
                snapshot.root.canonicalize()? == snapshot.root,
                "Workspace changed"
            );
            if repo.exists() {
                snapshot.tree = Some(repo.checkpoint_tree().await?);
            }
        }
    }
    ensure!(
        snapshots.iter().any(|s| s.tree.is_some()),
        "No Git workspace"
    );
    let owner = app.clone();
    let thread = job.thread.clone();
    let run = job.run.clone();
    let active = tokio::task::spawn_blocking(move || {
        owner
            .store
            .connection()?
            .execute(
                "INSERT INTO cadre_checkpoint_pending(thread_id,run_id)
         SELECT thread_id,run_id FROM cadre_acp_active WHERE thread_id=?1 AND run_id=?2",
                params![thread, run],
            )
            .map_err(anyhow::Error::from)
    })
    .await??;
    ensure!(active == 1, "Run already ended");
    Ok(Baseline(snapshots))
}

struct Capture {
    scope: String,
    from: String,
    to: String,
    end: Option<String>,
    files: Vec<Value>,
}

async fn capture(app: &App, base: &Snapshot) -> Result<Option<Capture>> {
    let git = app.git.as_ref().context("Git unavailable")?;
    let _access = git.access.read().await;
    ensure!(base.root.canonicalize()? == base.root, "Workspace changed");
    let repo = Repo {
        git,
        cwd: &base.root,
        base: None,
    };
    let scope = Uuid::new_v4().to_string();
    let from = format!("refs/cadre/checkpoints/{scope}/ordinal/0");
    let to = format!("refs/cadre/checkpoints/{scope}/ordinal/1");
    let Some(start) = &base.tree else {
        return Ok(base.repository.is_none().then_some(Capture {
            scope,
            from,
            to,
            end: None,
            files: vec![],
        }));
    };
    ensure!(repo.exists(), "Missing repository");
    let end = repo.checkpoint_tree().await?;
    if base.repository.is_some() && start == &end {
        return Ok(None);
    }
    let files = repo
        .stats(start, Some(&end), false, false)
        .await?
        .into_iter()
        .map(|row| {
            json!({
                "path":row["path"],
                "kind":row["changeType"].as_str().unwrap_or("modified"),
                "additions":row["additions"],
                "deletions":row["deletions"]
            })
        })
        .collect();
    repo.git(&["update-ref", "--no-deref", &from, start, ""])
        .await?;
    if let Err(e) = repo.git(&["update-ref", "--no-deref", &to, &end, ""]).await {
        let _ = repo
            .git(&["update-ref", "--no-deref", "-d", &from, start])
            .await;
        return Err(e);
    }
    Ok(Some(Capture {
        scope,
        from,
        to,
        end: Some(end),
        files,
    }))
}

fn record(
    db: &Connection,
    job: &Job,
    now: &str,
    captures: &[(Snapshot, Capture)],
) -> Result<Vec<Event>> {
    let id = &job.thread;
    let run = &job.run;
    let (ordinal,raw):(u64,String)=db.query_row("SELECT ordinal,payload_json FROM orchestration_v2_projection_runs
        WHERE thread_id=?1 AND run_id=?2 AND status IN ('completed','interrupted','failed','cancelled')",
        params![id,run],|r|Ok((r.get(0)?,r.get(1)?)))?;
    let mut run_data: Value = serde_json::from_str(&raw)?;
    let root_scope = &captures.first().context("Missing root snapshot")?.1.scope;
    let node = format!("checkpoint-{root_scope}");
    let mut events = Vec::new();
    for (snapshot, checkpoint) in captures {
        let scope = &checkpoint.scope;
        let child = snapshot.repository.is_some();
        let parent_scope = child.then_some(root_scope);
        let kind = if child { "manual" } else { "root_run" };
        let status = if checkpoint.end.is_some() {
            "ready"
        } else {
            "missing"
        };
        let mut data = json!({"id":scope,"threadId":id,"runId":run,"nodeId":node,"parentScopeId":parent_scope,"providerThreadId":null,
            "kind":kind,"ordinalWithinParent":ordinal,"advancesAppRunCount":!child,"cwd":snapshot.root,"createdAt":now});
        if let Some((path, label)) = &snapshot.repository {
            data["repositoryPath"] = json!(path);
            data["label"] = json!(label);
        }
        db.execute("INSERT INTO orchestration_v2_projection_checkpoint_scopes
            (scope_id,thread_id,run_id,node_id,kind,ordinal_within_parent,advances_app_run_count,created_at,payload_json,parent_scope_id)
            VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",params![scope,id,run,node,kind,ordinal,!child,now,data.to_string(),parent_scope])?;
        events.push(Event::new("checkpoint-scope.created", data, Some(run)));
        let mut parent = None::<String>;
        for (number, reference) in [&checkpoint.from, &checkpoint.to].into_iter().enumerate() {
            let key = Uuid::new_v4().to_string();
            let counted = (number == 1 && !child).then_some(ordinal);
            let run_id = (number == 1).then_some(run);
            let position = if child {
                ordinal.checked_sub(1).context("Invalid run ordinal")? + number as u64
            } else {
                number as u64
            };
            let mut data = json!({"id":key,"threadId":id,"scopeId":scope,"runId":run_id,"nodeId":node,
                "parentCheckpointId":parent,"ordinalWithinScope":position,"appRunOrdinal":counted,
                "ref":reference,"status":status,"files":[],"capturedAt":now});
            if number == 1 {
                data["files"] = json!(checkpoint.files);
                if !child {
                    run_data["checkpointId"] = json!(key);
                }
            }
            db.execute("INSERT INTO orchestration_v2_projection_checkpoints
                (checkpoint_id,thread_id,scope_id,run_id,node_id,parent_checkpoint_id,ordinal_within_scope,app_run_ordinal,status,captured_at,payload_json)
                VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",params![key,id,scope,run_id,node,parent,position,counted,status,now,data.to_string()])?;
            if checkpoint.files.len() > 200 && number == 1 {
                let (adds, deletes) = review::totals(&checkpoint.files);
                data["filesTotal"] =
                    json!({"count":checkpoint.files.len(),"additions":adds,"deletions":deletes});
                data["files"] = json!(&checkpoint.files[..200]);
            }
            events.push(Event::new("checkpoint.captured", data, Some(run)));
            parent = Some(key);
        }
    }
    db.execute(
        "UPDATE orchestration_v2_projection_runs SET payload_json=?2 WHERE run_id=?1",
        params![run, run_data.to_string()],
    )?;
    db.execute(
        "DELETE FROM cadre_checkpoint_pending WHERE run_id=?1",
        [run],
    )?;
    events.push(Event::new("run.updated", run_data, Some(run)));
    Ok(events)
}

pub(crate) async fn after(app: App, job: Arc<Job>, baseline: Baseline) {
    let mut captures = Vec::new();
    let mut complete = true;
    for snapshot in baseline.0 {
        match capture(&app, &snapshot).await {
            Ok(Some(data)) => captures.push((snapshot, data)),
            Ok(None) => (),
            Err(_) => {
                complete = false;
                break;
            }
        }
    }
    let owner = app.clone();
    let Ok(failed) = tokio::task::spawn_blocking(move || {
        if complete
            && owner
                .store
                .commit_thread(&job.thread, None, |db, now| {
                    record(db, &job, now, &captures)
                })
                .is_ok()
        {
            return Vec::new();
        }
        if let Ok(db) = owner.store.connection() {
            let _ = db.execute(
                "DELETE FROM cadre_checkpoint_pending WHERE run_id=?1",
                [&job.run],
            );
        }
        eprintln!("Checkpoint capture failed. The saved conversation is still available.");
        captures
    })
    .await
    else {
        return;
    };
    let Some(git) = &app.git else { return };
    for (base, data) in failed {
        let (Some(start), Some(end)) = (base.tree, data.end) else {
            continue;
        };
        let _access = git.access.read().await;
        if base.root.canonicalize().ok().as_ref() != Some(&base.root) {
            continue;
        }
        let repo = Repo {
            git,
            cwd: &base.root,
            base: None,
        };
        for (name, tree) in [(&data.from, &start), (&data.to, &end)] {
            let _ = repo
                .git(&["update-ref", "--no-deref", "-d", name, tree])
                .await;
        }
    }
}
