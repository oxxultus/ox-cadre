// A task folder preserves sibling repositories' relative paths. Only registered
// checkouts below its UUID directory are addressable as workspaces.
use super::*;
use crate::{detail, provider};
use rusqlite::params;
use uuid::Uuid;

pub(crate) fn managed_path(path: &Path, home: &Path) -> bool {
    let Ok(tail) = path.strip_prefix(home) else {
        return false;
    };
    let mut parts = tail.iter();
    parts
        .next()
        .and_then(|id| id.to_str())
        .is_some_and(|id| Uuid::parse_str(id).is_ok())
        && parts.count() <= 1
}

pub(crate) fn lookup(app: &App, private: &Path, path: &Path) -> Result<Option<Value>> {
    if !app.store.can_edit() {
        return Ok(None);
    }
    let home = private.join("worktrees");
    let Some(id) = path
        .strip_prefix(&home)
        .ok()
        .and_then(|tail| tail.iter().next())
    else {
        return Ok(None);
    };
    let root = home.join(id);
    let db = app.store.connection()?;
    let raw: Option<String> = db
        .query_row(
            "SELECT data FROM cadre_task_folders WHERE root=?1",
            [root.to_str()],
            |r| r.get(0),
        )
        .optional()?;
    Ok(raw.map(|s| serde_json::from_str(&s)).transpose()?)
}

fn canonical_source(input: &Value, key: &str) -> Result<String> {
    let source = Path::new(required(input, key)?);
    ensure!(source.is_absolute(), "Expected absolute repository path");
    source
        .canonicalize()?
        .to_str()
        .map(str::to_owned)
        .context("Invalid repository path")
}

pub(super) fn select(tracked: &[Value], strategy: &Value) -> Result<Vec<Value>> {
    let Some(selected) = strategy.get("repositories") else {
        ensure!(tracked.len() <= 8, "Choose repositories explicitly");
        return Ok(tracked.to_vec());
    };
    let selected = selected
        .as_array()
        .context("Invalid repository selection")?;
    ensure!(selected.len() <= 8, "Too many repositories");
    let mut result = vec![];
    for entry in selected {
        let path = canonical_source(entry, "path")?;
        let row = tracked
            .iter()
            .find(|r| r["path"] == path)
            .context("Untracked repository")?;
        ensure!(!result.contains(row), "Repeated repository");
        result.push(row.clone());
    }
    Ok(result)
}

struct Checkout {
    source: PathBuf,
    target: PathBuf,
    base: String,
    start: String,
}

impl Checkout {
    async fn plan(
        app: &App,
        git: &Git,
        folder: &Value,
        path: &str,
        branch: &str,
        origin: bool,
    ) -> Result<Self> {
        let (source, _) = registered(app, path).await?;
        ensure!(
            source == Path::new(path)
                && source.parent() == Some(Path::new(required(folder, "anchor")?))
                && !source.starts_with(&git.worktrees),
            "Expected a sibling repository"
        );
        let target = Path::new(required(folder, "root")?)
            .join(source.file_name().context("No project name")?);
        ensure!(
            !target.try_exists()? && target.symlink_metadata().is_err(),
            "Folder exists"
        );
        let repo = Repo {
            git,
            cwd: &source,
            base: None,
        };
        ensure!(
            repo.exists() && repo.line(&["rev-parse", "--show-toplevel"]).await? == path,
            "Expected repository root"
        );
        repo.validate_branch(branch).await?;
        ensure!(
            repo.optional(&[
                "show-ref",
                "--verify",
                "--quiet",
                &format!("refs/heads/{branch}")
            ])
            .await?
            .is_none(),
            "Branch already exists"
        );
        let base = launch::base_ref(&repo, required(folder, "baseBranch")?, origin).await?;
        let start = repo.resolve(&base).await?;
        Ok(Self {
            source,
            target,
            base,
            start,
        })
    }

    fn member(&self, name: &Value) -> Value {
        json!({"repositoryPath":self.source,"worktreePath":self.target,"name":name})
    }

    async fn create(&self, git: &Git, branch: &str) -> Result<()> {
        let repo = Repo {
            git,
            cwd: &self.source,
            base: None,
        };
        let path = self.target.to_str().context("Invalid checkout")?;
        ensure!(
            self.target
                .parent()
                .is_some_and(|p| p.canonicalize().is_ok_and(|real| real == p))
                && self.target.symlink_metadata().is_err(),
            "Invalid task folder"
        );
        repo.git(&["worktree", "add", "-b", branch, "--", path, &self.start])
            .await?;
        Ok(())
    }

    fn record(&self, tx: &rusqlite::Transaction<'_>) -> Result<()> {
        tx.execute(
            "INSERT INTO cadre_git_worktrees(path,source,base_ref) VALUES(?1,?2,?3)",
            params![self.target.to_str(), self.source.to_str(), self.base],
        )?;
        Ok(())
    }

    async fn undo(&self, git: &Git, branch: &str) -> Result<()> {
        let repo = Repo {
            git,
            cwd: &self.source,
            base: None,
        };
        let checkout = Repo {
            git,
            cwd: &self.target,
            base: None,
        };
        let path = self.target.to_str().context("Invalid checkout")?;
        ensure!(
            self.target.canonicalize()? == self.target
                && checkout.resolve("HEAD").await? == self.start
                && checkout.branch().await?["refName"] == branch
                && checkout
                    .git(&[
                        "status",
                        "--porcelain=v1",
                        "-z",
                        "--ignored=matching",
                        "--ignore-submodules=none"
                    ])
                    .await?
                    .is_empty(),
            "Checkout changed"
        );
        repo.git(&["worktree", "remove", "--", path]).await?;
        let name = format!("refs/heads/{branch}");
        if repo
            .git(&["for-each-ref", "--format=%(worktreepath)", &name])
            .await?
            .trim()
            .is_empty()
        {
            repo.git(&["update-ref", "--no-deref", "-d", &name, &self.start])
                .await?;
        }
        Ok(())
    }
}

pub(super) async fn launch(
    app: &App,
    repo: &Repo<'_>,
    (input, launcher): (Value, provider::Launcher),
    selected: Vec<Value>,
    branch: String,
    progress: &super::setup::Attempt,
    custom: Option<String>,
) -> Result<Value> {
    let git = repo.git;
    ensure!(
        git.worktrees.canonicalize()? == git.worktrees,
        "Invalid worktree root"
    );
    let anchor = repo.cwd.parent().context("Invalid project")?;
    let root = git.worktrees.join(Uuid::new_v4().to_string());
    let project = root.join(repo.cwd.file_name().context("Invalid project")?);
    let strategy = &input["workspaceStrategy"];
    let origin = strategy["startFromOrigin"] == true;
    let mut folder = json!({"root":root,"projectId":input["projectId"],"projectRoot":repo.cwd,"anchor":anchor,
        "projectPath":project,"projectIsWorktree":true,"repositories":[],
        "baseBranch":strategy["baseRef"].as_str().unwrap_or("HEAD")});
    let mut plans = vec![
        Checkout::plan(
            app,
            git,
            &folder,
            repo.cwd.to_str().context("Invalid project")?,
            &branch,
            origin,
        )
        .await?,
    ];
    let mut members = vec![];
    for entry in selected {
        progress.check()?;
        let plan = Checkout::plan(
            app,
            git,
            &folder,
            required(&entry, "path")?,
            &branch,
            origin,
        )
        .await?;
        ensure!(plan.source != repo.cwd, "Project is already included");
        members.push(plan.member(&entry["name"]));
        plans.push(plan);
    }
    folder["repositories"] = json!(members);
    progress.checkout()?;
    std::fs::create_dir(&root)?;
    let mut created = 0;
    let result = async {
        if let Some(command) = custom {
            progress.check()?;
            let outcome =
                launch::run_layout(app, &folder, &branch, "create", &command, Some(progress)).await;
            // A script may have stopped halfway. Adopt only verified linked worktrees.
            for plan in &plans {
                if !linked(git, &plan.target, &plan.source, &branch)
                    .await
                    .unwrap_or(false)
                {
                    break;
                }
                created += 1;
            }
            outcome?;
            ensure!(
                created == plans.len(),
                "Layout did not create all requested worktrees"
            );
            progress.check()?;
        } else {
            for plan in &plans {
                progress.check()?;
                plan.create(git, &branch).await?;
                created += 1;
            }
        }
        {
            let mut db = app.store.connection()?;
            let tx = db.transaction()?;
            for plan in &plans {
                plan.record(&tx)?;
            }
            tx.execute(
                "INSERT INTO cadre_task_folders(root,project_path,branch,data) VALUES(?1,?2,?3,?4)",
                params![root.to_str(), project.to_str(), branch, folder.to_string()],
            )?;
            tx.commit()?;
        }
        let owner = app.clone();
        progress.dispatch(project.to_str().context("Invalid checkout path")?)?;
        let prepared = json!({"type":"existing_worktree","worktreePath":project,"branch":branch});
        tokio::task::spawn_blocking(move || launcher.prepared(owner, input, Some(prepared))).await?
    }
    .await;
    if result.is_err() {
        let clean = {
            let mut db = app.store.connection()?;
            let tx = db.transaction()?;
            let used=tx.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_threads WHERE deleted_at IS NULL AND json_extract(payload_json,'$.worktreePath')=?1)",[project.to_str()],|r|r.get::<_,bool>(0))?;
            if !used {
                tx.execute(
                    "DELETE FROM cadre_task_folders WHERE root=?1",
                    [root.to_str()],
                )?;
                for plan in &plans {
                    tx.execute(
                        "DELETE FROM cadre_git_worktrees WHERE path=?1",
                        [plan.target.to_str()],
                    )?;
                }
                tx.commit()?;
            }
            !used
        };
        if clean {
            for plan in plans[..created].iter().rev() {
                let _ = plan.undo(git, &branch).await;
            }
            let _ = std::fs::remove_dir(&root);
        }
    }
    for plan in plans {
        git.feeds.invalidate(&plan.source).await;
    }
    result
}

pub(super) async fn add(
    app: &App,
    access: auth::Permissions,
    input: Value,
) -> Result<Reply, Value> {
    if !access.git_write {
        return Err(
            json!({"_tag":"EnvironmentAuthorizationError","requiredScope":auth::GIT_WRITE,"message":"Source control access required."}),
        );
    }
    let owner = app.clone();
    tokio::spawn(async move{add_repository(&owner,&input).await}).await.ok().and_then(Result::ok).map(|v|(v,None)).ok_or_else(||json!({"_tag":"TaskFolderError","operation":"add-repository","detail":"Choose a tracked sibling repository with the same base revision and an unused task branch."}))
}

async fn add_repository(app: &App, input: &Value) -> Result<Value> {
    let git = app
        .git
        .as_ref()
        .filter(|g| g.write)
        .context("Git writes disabled")?;
    let _lock = git.access.write().await;
    let id = required(input, "threadId")?;
    let source = canonical_source(input, "repositoryPath")?;
    let (mut folder, branch, name) = {
        let db = app.store.connection()?;
        let thread = detail::thread(&db, id)?;
        ensure!(thread["archivedAt"].is_null(), "Archived thread");
        let (raw,branch,tracked):(String,String,String)=db.query_row(
            "SELECT f.data, f.branch, p.tracked_folders_json FROM cadre_task_folders f JOIN projection_projects p
             ON p.project_id=json_extract(f.data,'$.projectId') AND p.workspace_root=json_extract(f.data,'$.projectRoot')
             WHERE f.project_path=?1 AND p.project_id=?2 AND p.archived_at IS NULL AND p.deleted_at IS NULL",
             params![required(&thread,"worktreePath")?,required(&thread,"projectId")?],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
        let tracked: Vec<Value> = serde_json::from_str(&tracked)?;
        let entry = tracked
            .iter()
            .find(|r| r["path"] == source)
            .context("Untracked repository")?;
        (
            serde_json::from_str::<Value>(&raw)?,
            branch,
            entry["name"].clone(),
        )
    };
    let members = folder["repositories"]
        .as_array()
        .context("Invalid task folder")?;
    if members.iter().any(|r| r["repositoryPath"] == source) {
        return Ok(folder);
    }
    ensure!(
        members.len() < 8 && git.worktrees.canonicalize()? == git.worktrees,
        "Invalid task folder"
    );
    let project = Path::new(required(&folder, "projectPath")?);
    let checkout = Repo {
        git,
        cwd: project,
        base: None,
    };
    ensure!(
        project.canonicalize()? == project && checkout.branch().await?["refName"] == branch,
        "Task branch changed"
    );
    let plan = Checkout::plan(app, git, &folder, &source, &branch, false).await?;
    plan.create(git, &branch).await?;
    let recorded = (|| -> Result<()> {
        folder["repositories"]
            .as_array_mut()
            .context("Missing repositories")?
            .push(plan.member(&name));
        let mut db = app.store.connection()?;
        let tx = db.transaction()?;
        plan.record(&tx)?;
        ensure!(
            tx.execute(
                "UPDATE cadre_task_folders SET data=?1 WHERE project_path=?2",
                params![folder.to_string(), required(&folder, "projectPath")?]
            )? == 1,
            "Missing task"
        );
        tx.commit()?;
        Ok(())
    })();
    if let Err(err) = recorded {
        let _ = plan.undo(git, &branch).await;
        return Err(err);
    }
    git.feeds.invalidate(&plan.source).await;
    Ok(folder)
}

async fn linked(git: &Git, folder: &Path, project: &Path, branch: &str) -> Result<bool> {
    if folder.canonicalize()? != folder || !folder.join(".git").symlink_metadata()?.is_file() {
        return Ok(false);
    }
    let source = Repo {
        git,
        cwd: project,
        base: None,
    };
    let target = Repo {
        git,
        cwd: folder,
        base: None,
    };
    let common = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
    if Path::new(&target.line(&["rev-parse", "--show-toplevel"]).await?) != folder
        || source.line(&common).await? != target.line(&common).await?
        || target.branch().await?["refName"] != branch
    {
        return Ok(false);
    }
    let registered = source
        .line(&[
            "for-each-ref",
            "--format=%(worktreepath)",
            &format!("refs/heads/{branch}"),
        ])
        .await?;
    let registered = Path::new(&registered);
    // On macOS Git can store a composed spelling of the same decomposed volume name.
    Ok(registered == folder
        || (cfg!(target_os = "macos")
            && registered.is_absolute()
            && registered.canonicalize().is_ok_and(|path| path == folder)))
}

// Do not hold SQLite while running a shell command. Prevent new threads from binding to
// any member until the operation finishes, including on cancellation or a failed hook.
struct Removal<'a>(&'a App, String);
pub(super) fn reserve<'a>(app: &'a App, path: &str) -> Result<impl Drop + 'a> {
    ensure!(app.store.connection()?.execute("INSERT INTO temp.cadre_removing_worktrees(path,task)
        SELECT ?1,?1 WHERE NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_threads WHERE deleted_at IS NULL AND json_extract(payload_json,'$.worktreePath')=?1)",[path])?==1,"Worktree is in use");
    Ok(Removal(app, path.to_string()))
}

impl Drop for Removal<'_> {
    fn drop(&mut self) {
        if let Ok(db) = self.0.store.connection() {
            let _ = db.execute(
                "DELETE FROM temp.cadre_removing_worktrees WHERE task=?1",
                [&self.1],
            );
        }
    }
}

async fn removable(git: &Git, folder: &Path, project: &Path, branch: &str) -> Result<()> {
    ensure!(
        linked(git, folder, project, branch).await?,
        "Foreign or changed worktree"
    );
    let checkout = Repo {
        git,
        cwd: folder,
        base: None,
    };
    ensure!(
        checkout
            .git(&[
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
                "--ignored=matching",
                "--ignore-submodules=none"
            ])
            .await?
            .is_empty(),
        "Worktree has changes"
    );
    Ok(())
}

pub(super) async fn remove(
    app: &App,
    repo: &Repo<'_>,
    input: &Value,
    terminal: bool,
) -> Result<Value> {
    let target = required(input, "path")?;
    let path = Path::new(target);
    let git = repo.git;
    ensure!(
        input["force"] != true
            && managed_path(path, &git.worktrees)
            && path.canonicalize()? == path,
        "Invalid task folder"
    );
    let (raw, branch): (String, String) = app.store.connection()?.query_row(
        "SELECT data,branch FROM cadre_task_folders WHERE project_path=?1",
        [target],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let folder: Value = serde_json::from_str(&raw)?;
    let root = Path::new(required(&folder, "root")?);
    let project = required(&folder, "projectRoot")?;
    let id = required(&folder, "projectId")?;
    ensure!(
        repo.cwd == Path::new(project)
            && path.parent() == Some(root)
            && required(&folder, "projectPath")? == target,
        "Not this project's task"
    );
    repo.ensure_idle(app)?;
    let mut members = vec![(project, target)];
    for child in folder["repositories"]
        .as_array()
        .context("Missing repositories")?
    {
        members.push((
            required(child, "repositoryPath")?,
            required(child, "worktreePath")?,
        ));
    }
    {
        let mut db = app.store.connection()?;
        let tx = db.transaction()?;
        ensure!(tx.query_row("SELECT EXISTS(SELECT 1 FROM projection_projects WHERE project_id=?1 AND workspace_root=?2 AND deleted_at IS NULL)",[id,project],|r|r.get::<_,bool>(0))?,"Project changed");
        for &(source, location) in &members {
            let dir = Path::new(location);
            ensure!(
                dir.parent() == Some(root) && dir.file_name() == Path::new(source).file_name(),
                "Foreign task member"
            );
            ensure!(tx.execute("INSERT INTO temp.cadre_removing_worktrees(path,task)
                SELECT path,?3 FROM cadre_git_worktrees WHERE path=?1 AND source=?2
                AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_threads WHERE deleted_at IS NULL AND json_extract(payload_json,'$.worktreePath')=?1)",
                [location,source,target])?==1,"Worktree is in use or has a different owner");
        }
        tx.commit()?;
    }
    let _claim = Removal(app, target.to_owned());
    for &(source, location) in &members {
        removable(git, Path::new(location), Path::new(source), &branch).await?;
    }
    let commands = launch::layout_commands(app, repo.cwd, id, None)?;
    if let Some(hook) = commands.iter().find(|c| c["kind"] == "remove") {
        ensure!(
            terminal && hook["approved"] == true,
            "Removal command has not been approved"
        );
        launch::run_layout(
            app,
            &folder,
            &branch,
            "remove",
            required(hook, "command")?,
            None,
        )
        .await?;
    }
    for &(source, location) in members.iter().rev() {
        let dir = Path::new(location);
        let original = Repo {
            git,
            cwd: Path::new(source),
            base: None,
        };
        if dir.try_exists()? {
            removable(git, dir, original.cwd, &branch).await?;
            original
                .git(&["worktree", "remove", "--", location])
                .await?;
        }
        ensure!(
            !original
                .git(&["worktree", "list", "--porcelain", "-z"])
                .await?
                .split('\0')
                .any(|s| s.strip_prefix("worktree ") == Some(location)),
            "Worktree remains registered"
        );
        git.feeds.invalidate(original.cwd).await;
    }
    let mut db = app.store.connection()?;
    let tx = db.transaction()?;
    tx.execute("DELETE FROM cadre_git_worktrees WHERE path IN (SELECT path FROM temp.cadre_removing_worktrees WHERE task=?1)",[target])?;
    tx.execute(
        "DELETE FROM cadre_task_folders WHERE project_path=?1",
        [target],
    )?;
    tx.commit()?;
    drop(db);
    let _ = std::fs::remove_dir(root);
    Ok(Value::Null)
}
