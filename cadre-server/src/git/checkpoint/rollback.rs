use super::*;
use crate::command::{self, required};
use crate::{detail, turn::provider_session};

struct Restore {
    path: PathBuf,
    patch: tempfile::NamedTempFile,
}

impl Restore {
    async fn apply(&self, git: &Git, reverse: bool) -> Result<()> {
        ensure!(self.path.canonicalize()? == self.path, "Checkout moved");
        let file = self.patch.path().to_str().context("Invalid patch path")?;
        let mut args = vec!["apply", "--binary", "--whitespace=nowarn"];
        if reverse {
            args.push("--reverse")
        }
        args.extend(["--", file]);
        ensure!(
            git.run(&self.path, &args, false, 1024).await?.0,
            "Cannot apply checkpoint"
        );
        Ok(())
    }
}

fn isolated(db: &Connection, thread: &Value, cwd: &str) -> Result<()> {
    let id = required(thread, "id")?;
    let root: String = db.query_row(
        "SELECT workspace_root FROM projection_projects WHERE project_id=?1 AND deleted_at IS NULL",
        [required(thread, "projectId")?],
        |r| r.get(0),
    )?;
    ensure!(
        thread["worktreePath"] == cwd && crate::project::managed::owned_worktree(db, &root, cwd)?,
        "File restore requires an isolated managed checkout"
    );
    let mut q=db.prepare("SELECT coalesce(json_extract(t.payload_json,'$.worktreePath'),p.workspace_root)
        FROM orchestration_v2_projection_threads t JOIN projection_projects p USING(project_id)
        WHERE t.thread_id<>?1 AND t.deleted_at IS NULL
        UNION SELECT json_extract(payload_json,'$.cwd') FROM orchestration_v2_projection_checkpoint_scopes WHERE thread_id<>?1
        UNION SELECT workspace_root FROM projection_projects WHERE deleted_at IS NULL")?;
    let path = Path::new(cwd);
    for peer in q.query_map([id], |r| r.get::<_, Option<String>>(0))? {
        let Some(other) = peer? else { continue };
        let other = PathBuf::from(other);
        let other = other.canonicalize().unwrap_or(other);
        ensure!(
            !path.starts_with(&other) && !other.starts_with(path),
            "Shared workspace"
        );
    }
    ensure!(
        !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_subagents
        WHERE thread_id=?1 AND status NOT IN ('completed','interrupted','cancelled')) OR
        EXISTS(SELECT 1 FROM orchestration_v2_projection_checkpoint_scopes WHERE thread_id=?1
        AND json_extract(payload_json,'$.repositoryPath') IS NOT NULL)",
            [id],
            |r| r.get::<_, bool>(0)
        )?,
        "Unsafe checkout"
    );
    Ok(())
}

// The worktree and SQLite have separate commit points. Restrict the patch to a continuous
// chain of snapshots so neither an intervening edit nor a later edit can be discarded.
async fn restore(
    git: &Git,
    db: &Connection,
    thread: &Value,
    cwd: &str,
    through: i64,
    target: &str,
) -> Result<Option<Restore>> {
    use std::io::Write;
    isolated(db, thread, cwd)?;
    let repo = Repo {
        git,
        cwd: Path::new(cwd),
        base: None,
    };
    let resolve = async |reference: &str| -> Result<String> {
        let Some(name) = reference.strip_prefix("refs/cadre/checkpoints/") else {
            bail!("Foreign checkpoint")
        };
        let (scope, n) = name.split_once("/ordinal/").context("Invalid checkpoint")?;
        ensure!(
            Uuid::parse_str(scope).is_ok() && matches!(n, "0" | "1"),
            "Invalid checkpoint"
        );
        let tree = repo
            .git(&["rev-parse", "--verify", &format!("{reference}^{{tree}}")])
            .await?;
        let tree = tree.trim();
        ensure!(
            matches!(tree.len(), 40 | 64) && tree.bytes().all(|b| b.is_ascii_hexdigit()),
            "Missing checkpoint"
        );
        Ok(tree.to_owned())
    };
    let target = resolve(target).await?;
    let mut expected = target.clone();
    let mut stmt=db.prepare("SELECT ordinal FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND ordinal>?2 AND status!='rolled_back' ORDER BY ordinal")?;
    let id = required(thread, "id")?;
    let ordinals = stmt
        .query_map(params![id, through], |r| r.get::<_, u64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for n in ordinals {
        let (workspace, start, end) = range(db, id, n - 1, n)?;
        ensure!(
            workspace == cwd && resolve(&start).await? == expected,
            "Unrelated changes between checkpoints"
        );
        expected = resolve(&end).await?;
    }
    ensure!(
        repo.checkpoint_tree().await? == expected,
        "Checkout changed since the last checkpoint"
    );
    if target == expected {
        return Ok(None);
    }
    let (ok, delta) = git
        .run(
            repo.cwd,
            &[
                "diff",
                "--binary",
                "--full-index",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "--no-renames",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                &expected,
                &target,
                "--",
            ],
            false,
            32 * 1024 * 1024,
        )
        .await?;
    ensure!(ok && !delta.is_empty(), "Checkpoint diff unavailable");
    let mut patch = tempfile::NamedTempFile::new()?;
    patch.write_all(&delta)?;
    let restore = Restore {
        path: cwd.into(),
        patch,
    };
    restore.apply(git, false).await?;
    match repo.checkpoint_tree().await {
        Ok(tree) if tree == target => Ok(Some(restore)),
        _ => {
            restore.apply(git, true).await?;
            bail!("Checkpoint verification failed")
        }
    }
}

pub(crate) fn rollback(app: &App, id: &str, input: &Value) -> Result<(u64, bool)> {
    command::allow_only(input, &["scopeId", "checkpointId", "restoreFiles"])?;
    let files = input
        .get("restoreFiles")
        .map(|v| v.as_bool().context("Invalid restore option"))
        .transpose()?
        .unwrap_or(true);
    let scope = required(input, "scopeId")?;
    let checkpoint = required(input, "checkpointId")?;
    let git = if files {
        Some(
            app.git
                .as_ref()
                .filter(|g| g.write && g.checkpoints)
                .context("File restore disabled")?,
        )
    } else {
        None
    };
    let _lock = git.map(|g| g.access.try_write()).transpose()?;
    let mut patch = None;
    let mut changed = false;
    let result=app.store.commit_thread(id,Some(input),|db,now|{
        let mut thread=detail::thread(db,id)?;
        ensure!(crate::peers::handoff::writable(&thread) && thread["archivedAt"].is_null()
            && thread["guestShare"].is_null() && thread["rollbackRequestId"].is_null()
            && thread["delegatedFrom"].is_null(),"Thread cannot be rewound");
        command::ensure_idle(db,id)?;
        let (through,cwd,reference):(i64,String,String)=db.query_row("SELECT
            CASE WHEN c.ordinal_within_scope=0 THEN r.ordinal-1 ELSE c.app_run_ordinal END,
            json_extract(s.payload_json,'$.cwd'),json_extract(c.payload_json,'$.ref')
            FROM orchestration_v2_projection_checkpoints c JOIN orchestration_v2_projection_checkpoint_scopes s USING(thread_id,scope_id)
            JOIN orchestration_v2_projection_runs r ON r.thread_id=s.thread_id AND r.run_id=s.run_id
            WHERE c.thread_id=?1 AND c.scope_id=?2 AND c.checkpoint_id=?3 AND s.kind='root_run'
            AND c.status='ready' AND r.status!='rolled_back' AND json_extract(s.payload_json,'$.repositoryPath') IS NULL",
            [id,scope,checkpoint],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
        ensure!(through>=0,"Invalid ordinal");
        let mut events=vec![Event::new("checkpoint.rollback-requested",json!({"scopeId":scope,"checkpointId":checkpoint,"requestedAt":now}),None)];
        let mut q=db.prepare("SELECT payload_json FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND ordinal>?2
            AND status!='rolled_back' ORDER BY ordinal")?;
        let runs=q.query_map(params![id,through],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        ensure!(!runs.is_empty(),"No turns after this checkpoint");
        if let Some(g)=git{
            patch=tokio::runtime::Handle::current().block_on(restore(g,db,&thread,&cwd,through,&reference))?;
        }
        for raw in runs{
            let mut row:Value=serde_json::from_str(&raw)?;
            let run=required(&row,"id")?.to_owned();
            row["status"]=json!("rolled_back");
            row["completedAt"]=json!(now);
            db.execute("UPDATE orchestration_v2_projection_runs SET status='rolled_back',completed_at=?3,payload_json=?4 WHERE thread_id=?1 AND run_id=?2",
                params![id,run,now,row.to_string()])?;
            if let Some(node)=row["rootNodeId"].as_str(){
                let raw:Option<String>=db.query_row("UPDATE orchestration_v2_projection_nodes SET status='rolled_back',completed_at=?4,
                    payload_json=json_set(payload_json,'$.status','rolled_back','$.completedAt',?4)
                    WHERE thread_id=?1 AND run_id=?2 AND node_id=?3 RETURNING payload_json",
                    [id,&run,node,now],|r|r.get(0)).optional()?;
                if let Some(raw)=raw{events.push(Event::new("node.updated",serde_json::from_str(&raw)?,Some(&run)))}
            }
            events.push(Event::new("run.updated",row,Some(&run)));
        }
        if let Some(active)=thread["activeProviderThreadId"].as_str(){
            let raw:String=db.query_row("SELECT payload_json FROM orchestration_v2_projection_provider_threads WHERE thread_id=?1 AND provider_thread_id=?2",
                [id,active],|r|r.get(0))?;
            let mut row:Value=serde_json::from_str(&raw)?;
            if let Some(key)=row["providerSessionId"].as_str(){provider_session::unbind(db,id,key,now,Some("rollback"),&mut events)?}
            row["providerSessionId"]=Value::Null;
            row["status"]=json!("closed");
            row["updatedAt"]=json!(now);
            db.execute("UPDATE orchestration_v2_projection_provider_threads SET status='closed',updated_at=?3,payload_json=?4 WHERE thread_id=?1 AND provider_thread_id=?2",
                params![id,active,now,row.to_string()])?;
            events.push(Event::new("provider-thread.updated",row,None));
        }
        db.execute("DELETE FROM cadre_acp_sessions WHERE thread_id=?1",[id])?;
        db.execute("DELETE FROM cadre_acp_resets WHERE thread_id=?1",[id])?;
        db.execute("INSERT OR IGNORE INTO cadre_portable_threads(thread_id) VALUES(?1)",[id])?;
        thread["activeProviderThreadId"]=Value::Null;
        thread["updatedAt"]=json!(now);
        db.execute("UPDATE orchestration_v2_projection_threads SET active_provider_thread_id=NULL,updated_at=?2,payload_json=?3 WHERE thread_id=?1",
            params![id,now,thread.to_string()])?;
        events.push(Event::new("thread.metadata-updated",thread,None));
        changed=true;
        Ok(events)
    });
    if result.is_err()
        && let (Some(restore), Some(g)) = (patch, git)
    {
        tokio::runtime::Handle::current().block_on(restore.apply(g, true))?;
    }
    Ok((result?, changed))
}
