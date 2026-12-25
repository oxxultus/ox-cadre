use super::*;
use std::{collections::BTreeSet, path::PathBuf, process::Stdio};
use tokio::{process::Command, time::timeout};

pub(super) type Active = BTreeSet<String>;
pub(super) const LIMIT: usize = 4;

pub(super) fn configure(input: &Value, task: &mut Value) -> Result<()> {
    if let Some(script) = input.get("gateScript") {
        if script.is_null() {
            task.as_object_mut().unwrap().remove("gateScript");
        } else {
            ensure!(
                required(input, "gateScript")?.len() <= 16 * 1024,
                TaskError("Gate script exceeds 16 KiB.")
            );
            task["gateScript"] = script.clone();
        }
    }
    ensure!(
        task["gateScript"].is_null() || task["schedule"]["type"] != "webhook",
        TaskError("Webhook schedules cannot have a gate script.")
    );
    Ok(())
}

fn directory(db: &Connection, task: &Value) -> Result<PathBuf> {
    validate_target(db, task)?;
    let cwd: String = db.query_row(
        "SELECT workspace_root FROM projection_projects WHERE project_id=?1",
        [required(task, "projectId")?],
        |r| r.get(0),
    )?;
    let path = PathBuf::from(cwd);
    ensure!(
        path.is_absolute() && path.is_dir() && path.canonicalize()? == path,
        "Invalid project directory"
    );
    Ok(path)
}

async fn evaluate(
    shell: Option<PathBuf>,
    cwd: Option<&PathBuf>,
    script: &str,
) -> Result<bool, &'static str> {
    let shell = shell.ok_or("Gate scripts require terminal access on this server.")?;
    let mut command = Command::new(shell);
    command
        .current_dir(cwd.ok_or("Project folder unavailable for the gate script.")?)
        .arg("-c")
        .arg(script)
        .env_clear()
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for key in [
        "HOME",
        "PATH",
        "TMPDIR",
        "USER",
        "LANG",
        "SystemRoot",
        "USERPROFILE",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command
        .spawn()
        .map_err(|_| "Gate script could not start.")?;
    match timeout(Duration::from_secs(60), child.wait()).await {
        Ok(Ok(exit)) => Ok(exit.success()),
        Ok(Err(_)) => Err("Gate script did not exit normally."),
        Err(_) => {
            #[cfg(unix)]
            if let Some(pid) = child
                .id()
                .and_then(|id| rustix::process::Pid::from_raw(id as i32))
            {
                let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
            }
            let _ = child.kill().await;
            Err("Gate script timed out after 60 seconds.")
        }
    }
}

pub(super) fn launch(app: &App, active: &mut Active, id: String, task: Value) -> Result<()> {
    let cwd = directory(&*app.store.connection()?, &task).ok();
    let shell = app.terminals.as_ref().map(|manager| manager.shell.clone());
    active.insert(id.clone());
    let owner = Arc::downgrade(app);
    tokio::spawn(async move {
        let result = match task["gateScript"].as_str() {
            Some(script) if !script.is_empty() && script.len() <= 16 * 1024 => {
                evaluate(shell, cwd.as_ref(), script).await
            }
            _ => Err("Invalid gate script."),
        };
        let Some(app) = owner.upgrade() else { return };
        let signal = app.scheduled.changed.clone();
        if !matches!(
            tokio::task::spawn_blocking(move || finish(&app, id, task, cwd, result)).await,
            Ok(Ok(()))
        ) {
            eprintln!("Could not record scheduled task gate result.");
        }
        signal.notify_one();
    });
    Ok(())
}

fn finish(
    app: &App,
    id: String,
    mut task: Value,
    cwd: Option<PathBuf>,
    result: Result<bool, &'static str>,
) -> Result<()> {
    let service = &app.scheduled;
    let mut active = service
        .serial
        .lock()
        .map_err(|_| TaskError("Scheduler unavailable."))?;
    active.remove(&id);
    let db = app.store.connection()?;
    // A manual run, pause, rebind or edit during the child process supersedes this check.
    if load(&db, &id)?.as_ref() != Some(&task) {
        return Ok(());
    }
    let slot = due(&task)?.context("Missing gate slot")?;
    let now = Utc::now();
    if result == Ok(true) && directory(&db, &task).ok() == cwd && cwd.is_some() {
        drop(db);
        execute(app, &id, true, None)?;
        return service.publish(&*app.store.connection()?);
    }
    set_due(
        &mut task,
        now.max(DateTime::from_timestamp_millis(slot).context("Invalid gate slot")?),
        Some(slot),
    )?;
    task["updatedAt"] = json!(time::iso(now));
    if result != Ok(false) {
        task["lastRunStatus"] = json!("failed");
        task["lastRunError"] = json!(
            result
                .err()
                .unwrap_or("Project folder changed during the gate script.")
        );
    }
    db.execute(
        "UPDATE cadre_tasks SET data=?1,due=?2 WHERE id=?3",
        params![task.to_string(), due(&task)?, id],
    )?;
    service.publish(&db)
}
