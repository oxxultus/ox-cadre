//! Server-owned folders live beside the preview DB. Only individual project roots are checkouts.
use super::*;
use crate::{
    App, auth,
    command::{self, Event},
    detail,
};
use std::{fs, io::Write, path::PathBuf};

fn outside_repository(dir: &Path) -> Result<()> {
    for parent in dir.ancestors() {
        match parent.join(".git").symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => anyhow::bail!("Managed folders require a home outside a checkout"),
        }
    }
    Ok(())
}

pub(crate) fn configure(config: &mut Value, dir: &Path, enabled: bool, named: bool) {
    if enabled && outside_repository(dir).is_ok() {
        config["scratchWorkspaceRoot"] = json!(dir.join("scratch"));
        if named {
            config["newProjectsRoot"] = json!(dir.join("projects"));
        }
    }
}

fn managed_dir(root: &Path) -> Result<()> {
    match fs::create_dir(root) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    ensure!(
        root.symlink_metadata()?.is_dir() && root.canonicalize()? == root,
        "Invalid managed directory"
    );
    Ok(())
}

pub(crate) fn scratch(db: &Connection) -> Result<PathBuf> {
    Ok(Path::new(db.path().context("Missing database")?)
        .parent()
        .context("Missing home")?
        .join("scratch"))
}

pub(crate) fn ensure_scratch(app: &App) -> Result<Value> {
    let root = Path::new(required(&app.config, "scratchWorkspaceRoot")?);
    let _guard = app
        .saves
        .lock()
        .map_err(|_| anyhow::anyhow!("Cannot lock folders"))?;
    outside_repository(root)?;
    managed_dir(root)?;
    let existing=app.store.connection()?.query_row(
        "SELECT project_id FROM projection_projects WHERE workspace_root=?1 AND deleted_at IS NULL",
        [root.to_str()], |row|row.get::<_,String>(0)).optional()?;
    let id = if let Some(id) = existing {
        id
    } else {
        let id = Uuid::new_v4().to_string();
        app.store.mutate_project(
            &json!({"type":"project.create","commandId":format!("scratch-project:{id}"),
            "projectId":id,"title":"No project","workspaceRoot":root}),
        )?;
        id
    };
    Ok(json!({"projectId":id}))
}

pub(crate) fn thread_folder(db: &Connection, root: &str, now: &str) -> Result<Option<PathBuf>> {
    let scratch = scratch(db)?;
    if Path::new(root) != scratch {
        return Ok(None);
    }
    outside_repository(&scratch)?;
    ensure!(
        scratch.is_dir() && scratch.canonicalize()? == scratch,
        "Invalid scratch root"
    );
    Ok(Some(scratch.join(format!(
        "{}-{}",
        &now[..10],
        Uuid::new_v4().simple()
    ))))
}

pub(crate) fn owned_worktree(db: &Connection, root: &str, path: &str) -> Result<bool> {
    let folder = Path::new(path);
    let home = scratch(db)?.with_file_name("worktrees");
    if !crate::git::task::managed_path(folder, &home)
        || !folder.is_dir()
        || folder.canonicalize()? != folder
    {
        return Ok(false);
    }
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM cadre_git_worktrees WHERE path=?1 AND source=?2)
        AND NOT EXISTS(SELECT 1 FROM temp.cadre_removing_worktrees WHERE path=?1)",
        params![path, root],
        |row| row.get(0),
    )? && folder.join(".git").symlink_metadata()?.is_file())
}

pub(crate) fn cwd(db: &Connection, thread: &Value, root: String, creating: bool) -> Result<String> {
    if thread["worktreePath"].is_null() {
        ensure!(Path::new(&root) != scratch(db)?, "Shared scratch directory");
        return Ok(root);
    }
    let path = required(thread, "worktreePath")?;
    if owned_worktree(db, &root, path)? {
        return Ok(path.to_owned());
    }
    let folder = Path::new(path);
    ensure!(
        (if Path::new(&root) == scratch(db)? {
            folder.parent() == Some(Path::new(&root))
        } else {
            folder.starts_with(&root)
                && folder != Path::new(&root)
                && !folder
                    .strip_prefix(&root)?
                    .iter()
                    .any(|p| p.eq_ignore_ascii_case(".git"))
        }) && (creating && Path::new(&root) == scratch(db)?
            || (folder.is_dir() && folder.canonicalize()? == folder)),
        "Unsupported worktree"
    );
    Ok(required(thread, "worktreePath")?.to_owned())
}

fn promote(
    app: &App,
    id: &str,
    agent: Option<(&crate::provider::Provider, &str)>,
) -> Result<Value> {
    let root = Path::new(required(&app.config, "scratchWorkspaceRoot")?);
    let mut project_id = Uuid::new_v4().to_string();
    let folder = {
        let db = app.store.connection()?;
        let thread = detail::thread(&db, id)?;
        let old = load(&db, required(&thread, "projectId")?)?;
        let source = Path::new(required(&old, "workspaceRoot")?);
        if thread["worktreePath"].is_null() && source.parent() == Some(root) {
            return Ok(json!({"projectId":thread["projectId"]}));
        }
        ensure!(source == root, "Not a scratch thread");
        PathBuf::from(required(&thread, "worktreePath")?)
    };
    ensure!(
        folder.parent() == Some(root) && folder.is_dir() && folder.canonicalize()? == folder,
        "Invalid scratch folder"
    );
    app.store.commit_thread(id,None,|tx,now|{
        let mut thread=detail::thread(tx,id)?;
        command::ensure_idle(tx,id)?;
        let current=load(tx,required(&thread,"projectId")?)?;
        ensure!(thread["lineage"]["sideChat"]!=true && thread["forkedFrom"].is_null()
            && current["workspaceRoot"]==json!(root) && thread["worktreePath"]==json!(folder), "Folder changed");
        let existing=tx.query_row("SELECT project_id FROM projection_projects WHERE workspace_root=?1 AND deleted_at IS NULL AND archived_at IS NULL",
            [folder.to_str()],|row|row.get::<_,String>(0)).optional()?;
        let project=if let Some(existing)=existing {
            project_id=existing;
            None
        } else {
            let request=json!({"type":"project.create","projectId":project_id,"commandId":format!("promote:{project_id}"),
                "workspaceRoot":folder,"title":thread["title"]});
            Some(record(tx,&request,&request,now)?)
        };
        let mut event=relocate(tx,agent,&mut thread,now,&project_id,None,required(&current,"workspaceRoot")?)?;
        event.project=project;
        Ok(vec![event])
    })?;
    Ok(json!({"projectId":project_id}))
}

pub(crate) fn relocate(
    db: &Connection,
    agent: Option<(&crate::provider::Provider, &str)>,
    thread: &mut Value,
    now: &str,
    project: &str,
    folder: Option<&Path>,
    old_root: &str,
) -> Result<Event> {
    let id = required(thread, "id")?.to_owned();
    command::ensure_idle(db, &id)?;
    command::ensure_no_open_tasks(db, &id)?;
    ensure!(
        thread["archivedAt"].is_null()
            && thread["forkedFrom"].is_null()
            && thread["lineage"]["sideChat"] != true
            && thread["lineage"]["relationshipToParent"] != "subagent"
            && thread["handoff"].is_null(),
        "Thread cannot move"
    );
    let previous: Option<String> = db
        .query_row(
            "SELECT binding FROM cadre_acp_sessions WHERE thread_id=?1",
            [&id],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(binding) = previous {
        let (provider, epoch) = agent.context("Provider unavailable")?;
        let model = required(&thread["modelSelection"], "model")?;
        let prior = cwd(db, thread, old_root.to_owned(), false)?;
        let target = load(db, project)?;
        let destination = match folder {
            Some(p) => p.to_str().context("Invalid path")?,
            None => required(&target, "workspaceRoot")?,
        };
        ensure!(
            provider.workspace_binding(required(thread, "projectId")?, model, &prior, epoch)?
                == binding,
            "Provider binding changed"
        );
        let next = provider.workspace_binding(project, model, destination, epoch)?;
        db.execute(
            "UPDATE cadre_acp_sessions SET binding=?2 WHERE thread_id=?1",
            params![id, next],
        )?;
    }
    thread["branch"] = Value::Null;
    thread["worktreePath"] = json!(folder);
    thread["projectId"] = json!(project);
    thread["updatedAt"] = json!(now);
    ensure!(db.execute("UPDATE orchestration_v2_projection_threads SET project_id=?1,updated_at=?2,payload_json=?3
        WHERE thread_id=?4 AND deleted_at IS NULL",params![project,now,thread.to_string(),id])?==1,"Missing thread");
    Ok(Event::new("thread.metadata-updated", thread.take(), None))
}

fn move_workspace(
    app: &App,
    id: &str,
    target: &Value,
    agent: Option<(&crate::provider::Provider, &str)>,
) -> Result<Value> {
    let kind = required(target, "type")?;
    let scratch = if kind == "scratch" {
        Some(ensure_scratch(app)?)
    } else {
        None
    };
    let mut created = None;
    let mut result = Value::Null;
    app.store.commit_thread(id, None, |tx, now| {
        let mut thread = detail::thread(tx, id)?;
        let current = required(&thread, "projectId")?.to_owned();
        let old = load(tx, &current)?;
        let project = match kind {
            "scratch" => required(scratch.as_ref().unwrap(), "projectId")?,
            "project" => required(target, "projectId")?,
            "directory" => &current,
            _ => anyhow::bail!("Unsupported destination"),
        };
        let next = load(tx, project)?;
        ensure!(next["archivedAt"].is_null(), "Archived project");
        let root = Path::new(required(&next, "workspaceRoot")?);
        ensure!(
            root.is_dir() && root.canonicalize()? == root,
            "Missing workspace"
        );
        let folder = if root == self::scratch(tx)? {
            ensure!(kind != "directory", "Scratch folders are managed");
            if current == project && thread["worktreePath"].is_string() {
                Some(PathBuf::from(cwd(
                    tx,
                    &thread,
                    required(&next, "workspaceRoot")?.to_owned(),
                    false,
                )?))
            } else {
                outside_repository(root)?;
                let dir = tempfile::Builder::new()
                    .prefix(&format!("{}-", &now[..10]))
                    .tempdir_in(root)?;
                let path = dir.path().to_path_buf();
                created = Some(dir);
                Some(path)
            }
        } else if kind == "directory" {
            let path = PathBuf::from(directory(target, "path")?);
            ensure!(
                path.starts_with(root)
                    && !path
                        .strip_prefix(root)?
                        .iter()
                        .any(|p| p.eq_ignore_ascii_case(".git")),
                "Outside the project"
            );
            (path != root).then_some(path)
        } else {
            None
        };
        result = json!({"projectId":project,"cwd":folder.as_deref().unwrap_or(root)});
        let event = relocate(
            tx,
            agent,
            &mut thread,
            now,
            project,
            folder.as_deref(),
            required(&old, "workspaceRoot")?,
        )?;
        Ok(vec![event])
    })?;
    if let Some(dir) = created {
        let _ = dir.keep();
    }
    Ok(result)
}

fn write_new(path: &Path, contents: &str) -> Result<()> {
    fs::File::create_new(path)?.write_all(contents.as_bytes())?;
    Ok(())
}

fn scaffold(root: &Path, name: &str) -> Result<tempfile::TempDir> {
    outside_repository(root)?;
    managed_dir(root)?;
    ensure!(
        name.encode_utf16().count() <= 200 && !name.chars().any(char::is_control),
        "Invalid name"
    );
    let slug = name
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join("-")
        .to_lowercase();
    let slug = slug.chars().take(48).collect::<String>();
    let slug = if slug.is_empty() { "project" } else { &slug };
    let dir = tempfile::Builder::new()
        .prefix(&format!("{slug}-"))
        .tempdir_in(root)?;
    let initials = name
        .split(|c: char| !c.is_alphanumeric())
        .filter_map(|w| w.chars().next())
        .take(2)
        .collect::<String>()
        .to_uppercase();
    let initials = if initials.is_empty() { "C" } else { &initials };
    fs::create_dir(dir.path().join("assets"))?;
    write_new(
        &dir.path().join("assets/icon.svg"),
        &format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><rect width="64" height="64" rx="14" fill="#2563eb"/><text x="32" y="32" dy="0.35em" text-anchor="middle" font-family="system-ui,sans-serif" font-size="26" font-weight="600" fill="#ffffff">{initials}</text></svg>"##
        ),
    )?;
    let title = name
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    write_new(
        &dir.path().join("README.md"),
        &format!(
            "<img src=\"assets/icon.svg\" width=\"64\" height=\"64\" alt=\"\">\n\n# {title}\n\nCreated in Cadre.\n"
        ),
    )?;
    Ok(dir)
}

async fn create(app: &App, input: Value) -> Result<Value> {
    let git = app.git.as_ref().context("Git disabled")?;
    let root = PathBuf::from(required(&app.config, "newProjectsRoot")?);
    let name = required(&input, "name")?.to_owned();
    let folder =
        tokio::task::spawn_blocking(move || scaffold(&root, required(&input, "name")?)).await??;
    let cwd = folder.path();
    for args in [
        &["init", "--initial-branch=main", "--template="][..],
        &["add", "--force", "--", "README.md", "assets/icon.svg"],
    ] {
        ensure!(
            git.run(cwd, args, false, 65536).await?.0,
            "Could not initialize project"
        );
    }
    // Global Git config stays disabled. Seed only newly created repositories with
    // the identity explicitly passed to this server.
    if let (Ok(author), Ok(email)) = (
        std::env::var("GIT_AUTHOR_NAME"),
        std::env::var("GIT_AUTHOR_EMAIL"),
    ) && [&author, &email]
        .iter()
        .all(|v| !v.trim().is_empty() && v.len() <= 512 && !v.chars().any(char::is_control))
    {
        for (key, value) in [("user.name", author), ("user.email", email)] {
            ensure!(
                git.run(cwd, &["config", "--local", "--", key, &value], false, 65536)
                    .await?
                    .0,
                "Cannot set project author"
            );
        }
    }
    let committed = matches!(
        git.run(
            cwd,
            &[
                "-c",
                "user.useConfigOnly=true",
                "commit",
                "--message",
                "Initial commit"
            ],
            false,
            65536
        )
        .await,
        Ok((true, _))
    );
    let app = app.clone();
    tokio::task::spawn_blocking(move||{
        let id=Uuid::new_v4().to_string();
        app.store.mutate_project(&json!({"type":"project.create","projectId":id,"commandId":format!("new-project:{id}"),
            "title":name,"workspaceRoot":folder.path()}))?;
        let mut result=json!({"projectId":id,"workspaceRoot":folder.keep()});
        if !committed {
            result["commitError"]=json!("The project files are staged. Check the repository's user.name and user.email, then commit.");
        }
        Ok(result)
    }).await?
}

pub(crate) async fn call(
    app: &App,
    access: auth::Permissions,
    tag: &str,
    input: Value,
) -> Result<Value, Value> {
    let scope = if !access.editable {
        Some("orchestration:operate")
    } else if tag == "projects.createNew" && !access.git_write {
        Some(auth::GIT_WRITE)
    } else if tag == "projects.createNew" && !access.file_write {
        Some(auth::FILE_WRITE)
    } else {
        None
    };
    if let Some(scope) = scope {
        return Err(
            json!({"_tag":"EnvironmentAuthorizationError","requiredScope":scope,"message":"This session cannot create managed projects."}),
        );
    }
    let failure = || json!({"_tag":"OrchestrationDispatchCommandError","message":"Could not prepare this workspace. Check the folder, finish active runs and close this thread’s terminals."});
    let result = if tag == "projects.createNew" {
        create(app, input).await
    } else {
        let app = app.clone();
        let promote_thread = tag == "projects.createFromThread";
        let moving = tag == "threads.moveWorkspace";
        tokio::task::spawn_blocking(move || {
            if !promote_thread && !moving {
                return ensure_scratch(&app);
            }
            let id = required(&input, "threadId")?;
            let action = || {
                crate::provider::with_workspace_change(&app, id, |agent| {
                    if promote_thread {
                        promote(&app, id, agent)
                    } else {
                        move_workspace(&app, id, &input["target"], agent)
                    }
                })
            };
            if let Some(manager) = &app.terminals {
                manager.with_closed_thread(id, action)
            } else {
                action()
            }
        })
        .await
        .map_err(|_| failure())?
    };
    result.map_err(|_| failure())
}
