use crate::{App, auth::Permissions, command::required, git};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

pub type Editors = BTreeMap<String, PathBuf>;

pub fn configure(entries: Vec<String>) -> Result<Editors> {
    let mut result = Editors::new();
    for entry in entries {
        let (id, file) = entry
            .split_once('=')
            .context("Expected editor=executable")?;
        let program = PathBuf::from(file);
        ensure!(
            matches!(id, "vscode" | "vscode-insiders" | "cursor" | "zed")
                && program.is_absolute()
                && program.is_file()
                && !result.contains_key(id),
            "Invalid editor configuration"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            ensure!(
                program.metadata()?.permissions().mode() & 0o111 != 0,
                "Editor is not executable"
            );
        }
        result.insert(id.to_owned(), program);
    }
    Ok(result)
}

async fn launch(app: &App, input: &Value) -> Result<()> {
    let editor = required(input, "editor")?;
    let executable = app.editors.get(editor).context("Editor disabled")?;
    let raw = required(input, "cwd")?;
    ensure!(
        Path::new(raw).is_absolute() && !raw.contains(['\n', '\r', '"']) && input["reveal"] != true,
        "Invalid editor target"
    );
    let copy = app.clone();
    let target = PathBuf::from(raw);
    let explicit = input
        .get("projectRoot")
        .map(|_| required(input, "projectRoot").map(PathBuf::from))
        .transpose()?;
    let (path, root) = tokio::task::spawn_blocking(move || -> Result<_> {
        let path = target.canonicalize()?;
        ensure!(
            path.is_file() || path.is_dir(),
            "Expected a regular file or directory"
        );
        let root = if let Some(root) = explicit {
            ensure!(root.is_absolute(), "Expected project path");
            root.canonicalize()?
        } else {
            let projects = copy.store.projects()?;
            projects["projects"]
                .as_array()
                .context("No projects")?
                .iter()
                .filter(|p| p["archivedAt"].is_null())
                .flat_map(|p| {
                    std::iter::once(&p["workspaceRoot"]).chain(
                        p["trackedFolders"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|f| &f["path"]),
                    )
                })
                .filter_map(|p| p.as_str().map(Path::new))
                .filter(|p| path.starts_with(p))
                .max_by_key(|p| p.components().count())
                .context("Unregistered folder")?
                .to_owned()
        };
        Ok((path, root))
    })
    .await??;
    let (root, _) = git::registered(app, root.to_str().context("Invalid workspace")?).await?;
    ensure!(
        path.starts_with(&root)
            && !path
                .strip_prefix(&root)?
                .iter()
                .any(|p| p.eq_ignore_ascii_case(".git")),
        "Outside workspace"
    );
    let mut cmd = tokio::process::Command::new(executable);
    cmd.current_dir(&root)
        .env_remove("ELECTRON_RUN_AS_NODE")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(line) = input["position"].get("line") {
        let pos = |n: &Value| {
            n.as_u64()
                .filter(|n| (1..=u32::MAX as u64).contains(n))
                .context("Invalid editor position")
        };
        let col = input["position"]
            .get("column")
            .map(pos)
            .transpose()?
            .unwrap_or(1);
        ensure!(path.is_file(), "Expected file");
        if editor != "zed" {
            cmd.arg("--goto");
        }
        cmd.arg(format!("{}:{}:{}", path.display(), pos(line)?, col));
    } else {
        cmd.arg(path);
    }
    let mut child = cmd.spawn()?;
    // Some editor CLIs stay attached to the user's window for its lifetime.
    match tokio::time::timeout(Duration::from_secs(2), child.wait()).await {
        Ok(status) => ensure!(status?.success(), "Editor launch failed"),
        Err(_) => {
            tokio::spawn(async move {
                let _ = child.wait().await;
            });
        }
    }
    Ok(())
}

pub async fn call(app: &App, access: Permissions, input: &Value) -> Result<Value, Value> {
    if !access.editable {
        return Err(
            json!({"_tag":"EnvironmentAuthorizationError","message":"Read-only session.","requiredScope":"orchestration:operate"}),
        );
    }
    launch(app,input).await.map(|_|Value::Null).map_err(|_|json!({"_tag":"ExternalLauncherEditorSpawnError","editor":input["editor"],
        "target":input["cwd"],"command":input["editor"],"args":[],"cause":"Unable to open this registered workspace target."}))
}
