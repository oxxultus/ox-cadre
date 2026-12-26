// Keep Git outside SQLite transactions. The receipt records the requested strategy, not the generated path.
use super::*;
use crate::provider;
use std::io::Read;

fn declared(root: &Path) -> Result<Vec<Value>> {
    let file = match crate::files::open_asset(root, Path::new("cadre.json")) {
        Ok(file) => file,
        Err(err)
            if err
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            return Ok(vec![]);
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
    let Some(layout) = config.get("worktreeLayout") else {
        return Ok(vec![]);
    };
    let mut commands = vec![];
    for kind in ["create", "remove"] {
        if kind == "remove" && layout.get(kind).is_none() {
            continue;
        }
        let command = required(layout, kind)?;
        ensure!(command.len() <= 4096, "Invalid worktree layout");
        commands.push(json!({"kind":kind,"command":command,"approved":false}));
    }
    Ok(commands)
}

pub(super) async fn launch(
    app: &App,
    access: auth::Permissions,
    input: Value,
) -> Result<Reply, Value> {
    if !access.editable || !access.git_write {
        return Err(
            json!({"_tag":"EnvironmentAuthorizationError","requiredScope":if access.editable{auth::GIT_WRITE}else{"orchestration:operate"},
            "message":"Creating a worktree thread requires thread and source control access."}),
        );
    }
    let error = json!({"_tag":"OrchestrationV2ThreadLaunchError","commandId":input["commandId"],"projectId":input["projectId"],
        "message":"Could not create a worktree. Check the project, branch, base revision and agent configuration."});
    submit(
        app.clone(),
        input,
        provider::Launcher::Client,
        access.terminal_operate,
    )
    .await
    .map(|v| (v, None))
    .map_err(|_| error)
}

pub(crate) async fn launch_agent(
    owner: App,
    input: Value,
    launcher: provider::Launcher,
) -> Result<Value> {
    submit(owner, input, launcher, false).await
}

pub(crate) async fn retry(app: App, command: Value, access: auth::Permissions) -> Result<Value> {
    ensure!(
        access.editable && access.git_write,
        "Worktree access required"
    );
    let owner = app.clone();
    let request = command.clone();
    let plan = tokio::task::spawn_blocking(move || -> Result<Result<Value, u64>> {
        let db = owner.store.connection()?;
        let id = required(&request, "threadId")?;
        if db.query_row(
            "SELECT EXISTS(SELECT 1 FROM cadre_commands WHERE command_id=?1)",
            [required(&request, "commandId")?],
            |r| r.get::<_, bool>(0),
        )? {
            drop(db);
            let seq = owner
                .store
                .commit_thread(id, Some(&request), |_, _| bail!("Conflicting retry"))?;
            return Ok(Err(seq));
        }
        Ok(Ok(crate::turn::preparation::plan(&db, &request)?))
    })
    .await??;
    match plan {
        Err(sequence) => Ok(json!({"sequence":sequence})),
        Ok(input) => {
            submit(
                app,
                input,
                provider::Launcher::Retry(command),
                access.terminal_operate,
            )
            .await
        }
    }
}

async fn submit(
    owner: App,
    input: Value,
    launcher: provider::Launcher,
    terminal: bool,
) -> Result<Value> {
    // A disconnected caller must not drop cleanup halfway through a checkout.
    tokio::spawn(async move {
        let mut input = input;
        if input.get("threadId").is_none() {
            ensure!(input["reuseExistingThread"] != true, "Missing thread");
            input["threadId"] = json!(format!("thread-{}", required(&input, "commandId")?));
        }
        // A replay must not replace an in-flight setup or reset its retained progress.
        let db_owner = owner.clone();
        let command = required(&input, "commandId")?.to_string();
        let saved = tokio::task::spawn_blocking(move || -> Result<bool> {
            Ok(db_owner.store.connection()?.query_row(
                "SELECT EXISTS(SELECT 1 FROM cadre_commands WHERE command_id=?1)",
                [command],
                |r| r.get(0),
            )?)
        })
        .await??;
        if saved {
            return tokio::task::spawn_blocking(move || launcher.prepared(owner, input, None))
                .await?;
        }
        let progress = owner.setup.begin(required(&input, "threadId")?)?;
        let result = prepare(&owner, input, &progress, terminal, launcher).await;
        progress.finish(result.as_ref().is_ok_and(|v| {
            v["projection"]["runs"]
                .as_array()
                .and_then(|runs| runs.last())
                .is_none_or(|run| {
                    run["workspacePreparation"].is_null() || run["status"] != "failed"
                })
        }));
        result
    })
    .await?
}

async fn prepare(
    app: &App,
    input: Value,
    progress: &setup::Attempt,
    terminal: bool,
    launcher: provider::Launcher,
) -> Result<Value> {
    let git = app
        .git
        .as_ref()
        .filter(|g| g.write)
        .context("Git writes disabled")?;
    let _lock = tokio::select! {
        _=progress.interrupted()=>bail!("Worktree setup cancelled"),
        lock=git.access.write()=>lock,
    };
    progress.check()?;
    let request = input.clone();
    let verify = launcher.clone();
    let owner = app.clone();
    let project = tokio::task::spawn_blocking(move || -> Result<(String,Vec<Value>)> {
        let id = required(&request,"projectId")?;
        let db = owner.store.connection()?;
        let (root,tracked) = db.query_row("SELECT workspace_root, tracked_folders_json FROM projection_projects WHERE project_id=?1 AND deleted_at IS NULL AND archived_at IS NULL",
            [id], |r| Ok((r.get::<_,String>(0)?, r.get::<_,Option<String>>(1)?)))?;
        drop(db);
        let tracked = serde_json::from_str(tracked.as_deref().unwrap_or("[]"))?;
        provider::preflight(&owner, request,&verify)?;
        Ok((root,tracked))
    }).await??;
    let (project, tracked) = project;
    let strategy = &input["workspaceStrategy"];
    crate::command::allow_only(
        strategy,
        &[
            "baseRef",
            "branch",
            "startFromOrigin",
            "repositories",
            "discoveredOptional",
        ],
    )?;
    let selected = task::select(&tracked, strategy)?;
    ensure!(
        strategy
            .get("startFromOrigin")
            .is_none_or(Value::is_boolean),
        "Invalid base source"
    );
    let (cwd, _) = registered(app, &project).await?;
    ensure!(cwd == Path::new(&project), "Project path changed");
    let repo = Repo {
        git,
        cwd: &cwd,
        base: None,
    };
    ensure!(repo.exists(), "Not a Git project");
    let base = if strategy.get("baseRef").is_some() {
        required(strategy, "baseRef")?
    } else {
        "HEAD"
    };
    let branch = match strategy.get("branch") {
        None => format!("cadre/{}", uuid::Uuid::new_v4().simple()),
        Some(_) => required(strategy, "branch")?.to_owned(),
    };
    repo.validate_branch(&branch).await?;
    progress.refs(&branch, base, strategy["startFromOrigin"] == true)?;
    let commands = layout_commands(app, &cwd, required(&input, "projectId")?, None)?;
    let custom = commands
        .first()
        .map(|v| -> Result<String> {
            ensure!(
                terminal && v["approved"] == true,
                "Custom worktree layout requires approval"
            );
            Ok(required(v, "command")?.to_owned())
        })
        .transpose()?;
    if !selected.is_empty() || custom.is_some() {
        return task::launch(
            app,
            &repo,
            (input, launcher),
            selected,
            branch,
            progress,
            custom,
        )
        .await;
    }
    let resolved = async {
        let reference = base_ref(&repo, base, strategy["startFromOrigin"] == true).await?;
        let start = repo.resolve(&reference).await?;
        Ok::<_, anyhow::Error>((reference, start))
    }
    .await;
    let (reference, start) = match resolved {
        Ok(pair) => pair,
        Err(_)
            if matches!(launcher, provider::Launcher::Client)
                && input["initialMessage"].is_object()
                && strategy["baseRef"].is_string() =>
        {
            progress.check()?;
            let app = app.clone();
            return tokio::task::spawn_blocking(move || {
                crate::turn::preparation::failed(&app, input)
            })
            .await?;
        }
        Err(error) => return Err(error),
    };
    progress.checkout()?;
    let created = repo
        .mutate(
            app,
            "vcs.createWorktree",
            &json!({"refName":start,"newRefName":branch,"path":null,"baseRefName":reference}),
        )
        .await?;
    let path = required(&created["worktree"], "path")?.to_owned();
    let owner = app.clone();
    let strategy = json!({"type":"existing_worktree","worktreePath":path,"branch":branch});
    let result = match progress.dispatch(&path) {
        Ok(()) => {
            tokio::task::spawn_blocking(move || launcher.prepared(owner, input, Some(strategy)))
                .await?
        }
        Err(error) => Err(error),
    };
    if result.is_err()
        && repo
            .mutate(app, "vcs.removeWorktree", &json!({"path":path}))
            .await
            .is_ok()
    {
        // Only drop the just-created branch if no commit or new checkout has claimed it.
        let name = format!("refs/heads/{branch}");
        if repo
            .git(&["for-each-ref", "--format=%(worktreepath)", &name])
            .await
            .is_ok_and(|s| s.trim().is_empty())
        {
            let _ = repo
                .git(&["update-ref", "--no-deref", "-d", &name, &start])
                .await;
        }
    }
    git.feeds.invalidate(&cwd).await;
    result
}

pub(crate) async fn handoff_base(app: &App, root: &str, reference: &str) -> Result<String> {
    let git = app
        .git
        .as_ref()
        .filter(|git| git.write)
        .context("Git write required")?;
    let (cwd, _) = registered(app, root).await?;
    let repo = Repo {
        git,
        cwd: &cwd,
        base: None,
    };
    let reference = if reference == "HEAD" {
        repo.line(&["branch", "--show-current"]).await?
    } else {
        reference.into()
    };
    let source = base_ref(&repo, &reference, true).await?;
    repo.resolve(&source).await
}
pub(super) async fn base_ref(repo: &Repo<'_>, base: &str, origin: bool) -> Result<String> {
    let reference = if origin {
        let short = base.strip_prefix("origin/").unwrap_or(base);
        repo.validate_branch(short).await?;
        github::repository(&repo.line(&["remote", "get-url", "--all", "origin"]).await?)?;
        let reference = format!("refs/remotes/origin/{short}");
        repo.git(&[
            "fetch",
            "--no-tags",
            "--no-write-fetch-head",
            "--no-recurse-submodules",
            "origin",
            &format!("refs/heads/{short}:{reference}"),
        ])
        .await?;
        reference
    } else {
        base.to_owned()
    };
    Ok(reference)
}

pub(crate) fn layout_commands(
    app: &App,
    root: &Path,
    project: &str,
    approvals: Option<&Value>,
) -> Result<Vec<Value>> {
    let mut commands = declared(root)?;
    if !app.store.can_edit() {
        ensure!(approvals.is_none(), "Read only");
        return Ok(commands);
    }
    let path = root.to_str().context("Invalid project path")?;
    let mut db = app.store.connection()?;
    let tx = db.transaction()?;
    if let Some(values) = approvals {
        let items = values.as_array().context("Missing approvals")?;
        ensure!(items.len() <= 2, "Invalid approvals");
        let mut seen = std::collections::HashSet::new();
        for item in items {
            let kind = required(item, "kind")?;
            ensure!(
                matches!(kind, "create" | "remove") && seen.insert(kind),
                "Unknown layout operation"
            );
            if item.get("command") == Some(&Value::Null) {
                tx.execute("DELETE FROM cadre_layout_approvals WHERE project_id=?1 AND workspace_root=?2 AND kind=?3",[project,path,kind])?;
            } else {
                let text = required(item, "command")?;
                ensure!(
                    commands
                        .iter()
                        .any(|c| c["kind"] == kind && c["command"] == text),
                    "Command changed"
                );
                tx.execute("INSERT OR REPLACE INTO cadre_layout_approvals(project_id,workspace_root,kind,command) VALUES(?1,?2,?3,?4)",[project,path,kind,text])?;
            }
        }
    }
    for row in &mut commands {
        let approved=tx.query_row("SELECT EXISTS(SELECT 1 FROM cadre_layout_approvals WHERE project_id=?1 AND workspace_root=?2 AND kind=?3 AND command=?4)",
            [project,path,required(row,"kind")?,required(row,"command")?],|r|r.get::<_,bool>(0))?;
        row["approved"] = json!(approved)
    }
    tx.commit()?;
    Ok(commands)
}

pub(super) async fn run_layout(
    app: &App,
    folder: &Value,
    branch: &str,
    kind: &str,
    expected: &str,
    progress: Option<&setup::Attempt>,
) -> Result<()> {
    let project = required(folder, "projectId")?;
    let root = Path::new(required(folder, "projectRoot")?);
    let shell = &app
        .terminals
        .as_ref()
        .context("Terminal unavailable")?
        .shell;
    let repos = folder["repositories"]
        .as_array()
        .context("Missing repositories")?
        .iter()
        .map(|r| required(r, "repositoryPath"))
        .collect::<Result<Vec<_>>>()?;
    ensure!(
        repos.iter().all(|v| !v.contains(['\n', '\r'])) && root.canonicalize()? == root,
        "Invalid project"
    );
    let mut cmd = Command::new(shell);
    #[cfg(unix)]
    cmd.process_group(0);
    cmd.current_dir(root)
        .arg("-c")
        .arg(expected)
        .env_clear()
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for name in [
        "HOME",
        "PATH",
        "TMPDIR",
        "USER",
        "LANG",
        "SystemRoot",
        "USERPROFILE",
    ] {
        if let Some(value) = std::env::var_os(name) {
            cmd.env(name, value);
        }
    }
    cmd.env("T3_PROJECT_ROOT", root)
        .env("T3_WORKTREE_ROOT", required(folder, "root")?)
        .env("T3_WORKTREE_PROJECT_PATH", required(folder, "projectPath")?)
        .env("T3_WORKTREE_BRANCH", branch)
        .env(
            "T3_WORKTREE_BASE",
            if kind == "create" {
                folder["baseBranch"].as_str().unwrap_or("")
            } else {
                ""
            },
        )
        .env("T3_WORKTREE_REPOSITORIES", repos.join("\n"));
    // Git's write lock serializes app launches. Recheck on disk immediately before spawning.
    ensure!(
        layout_commands(app, root, project, None)?
            .iter()
            .any(|c| c["kind"] == kind && c["command"] == expected && c["approved"] == true),
        "Layout approval changed"
    );
    if let Some(attempt) = progress {
        attempt.check()?
    }
    let mut child = cmd.spawn()?;
    let interrupted = async {
        if let Some(attempt) = progress {
            attempt.interrupted().await
        } else {
            std::future::pending::<()>().await
        }
    };
    tokio::select! {
        result=child.wait()=>{ensure!(result?.success(),"Layout command failed");return Ok(())},
        _=tokio::time::sleep(Duration::from_secs(120))=>(),
        _=interrupted=>()
    }
    #[cfg(unix)]
    if let Some(pid) = child
        .id()
        .and_then(|id| rustix::process::Pid::from_raw(id as i32))
    {
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
    }
    let _ = child.kill().await;
    bail!("Layout command cancelled")
}
