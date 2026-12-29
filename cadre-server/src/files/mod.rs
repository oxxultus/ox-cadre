//! Project files and workspace discovery. Only explicitly registered roots can be edited.
mod search;
mod text;
use crate::{App, auth, command::required, git};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub fn handles(tag: &str) -> bool {
    matches!(
        tag,
        "threads.moveWorkspace"
            | "projects.ensureScratch"
            | "projects.createNew"
            | "projects.createFromThread"
            | "projects.listEntries"
            | "projects.searchEntries"
            | "projects.listIgnoredFiles"
            | "projects.searchContents"
            | "projects.readFile"
            | "projects.writeFile"
            | "filesystem.browse"
            | "filesystem.getMetadata"
            | "workspace.layoutCommands"
            | "workspace.approveLayoutCommands"
            | "workspace.taskFolder"
            | "workspace.listFolders"
            | "workspace.scanFolders"
    )
}

pub async fn call(
    app: &App,
    access: auth::Permissions,
    tag: &str,
    input: Value,
) -> Result<Value, Value> {
    if matches!(
        tag,
        "threads.moveWorkspace"
            | "projects.ensureScratch"
            | "projects.createNew"
            | "projects.createFromThread"
    ) {
        return crate::project::managed::call(app, access, tag, input).await;
    }
    let write = tag == "projects.writeFile";
    let approve = tag == "workspace.approveLayoutCommands";
    if approve && (!access.terminal_operate || !app.store.can_edit()) {
        return Err(
            json!({"_tag":"EnvironmentAuthorizationError","requiredScope":auth::TERMINAL_OPERATE,"message":"Layout approvals require terminal access."}),
        );
    }
    if !approve
        && (!app.files
            || if write {
                !access.file_write
            } else {
                !access.file_read
            })
    {
        return Err(
            json!({"_tag":"EnvironmentAuthorizationError","requiredScope":if write{auth::FILE_WRITE}else{auth::FILE_READ},
            "message":"File operations are not enabled for this session."}),
        );
    }
    execute(app, tag, &input).await.map_err(|e| {
        let message = "The requested path or operation is unavailable.";
        let kind = match tag {
            "projects.writeFile" => "ProjectWriteFileError",
            "projects.readFile" => "ProjectReadFileError",
            "projects.searchEntries" => "ProjectSearchEntriesError",
            "projects.searchContents" => "ProjectSearchContentsError",
            "filesystem.browse" => "FilesystemBrowseError",
            "workspace.approveLayoutCommands"=>return json!({"_tag":"TaskFolderError","operation":"approve","detail":"Reload the project layout before approving changed commands."}),
            "workspace.layoutCommands" | "workspace.taskFolder" => {
                return json!({"_tag":"TaskFolderError","operation":"read","detail":message});
            }
            "workspace.listFolders" | "workspace.scanFolders" => {
                return json!({"_tag":"WorkspaceFoldersError",
                "operation":if tag=="workspace.listFolders" {"list"}else{"scan"},"detail":message});
            }
            _ => "ProjectListEntriesError",
        };
        let mut error = json!({"_tag":kind,"message":message});
        if matches!(tag, "projects.writeFile" | "projects.readFile") {
            let reason = e.to_string();
            let failure = match reason.as_str() {
                "workspace_path_outside_root"
                | "binary_file"
                | "changed_on_disk"
                | "path_not_file" => reason.as_str(),
                _ => "operation_failed",
            };
            error["failure"] = json!(failure);
            if failure == "changed_on_disk" {
                error["message"] = json!("The file changed on disk. Reload it before saving.");
            }
        }
        error
    })
}

async fn execute(app: &App, tag: &str, input: &Value) -> Result<Value> {
    let slot = app.readers.clone().acquire_owned().await?;
    let root = if tag.starts_with("projects.") {
        Some(git::registered(app, required(input, "cwd")?).await?.0)
    } else {
        None
    };
    let _checkout = if let Some(git) = &app.git {
        Some(git.access.read().await)
    } else {
        None
    };
    let mut files = None;
    if let (Some(git), Some(root)) = (&app.git, &root)
        && root.join(".git").exists()
        && matches!(
            tag,
            "projects.listIgnoredFiles"
                | "projects.searchEntries"
                | "projects.searchContents"
                | "projects.listEntries"
        )
    {
        let mut args = vec!["ls-files", "-z", "--others", "--exclude-standard"];
        if tag.starts_with("projects.search") {
            args.push("--cached");
        } else {
            args.push("--ignored");
            if tag == "projects.listEntries" {
                args.push("--directory");
            }
        }
        let (ok, output) = git.run(root, &args, false, 8 * 1024 * 1024).await?;
        ensure!(ok, "Cannot enumerate files");
        files = Some(String::from_utf8(output)?);
    }
    let app = app.clone();
    let tag = tag.to_owned();
    let input = input.clone();
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let private = Path::new(required(&app.config, "cwd")?);
        let tag = tag.as_str();
        let Some(root) = root else {
            return folders(&app, tag, &input, private);
        };
        match tag {
            "projects.writeFile" | "projects.readFile" => {
                let raw = input["relativePath"].as_str().context("No path")?;
                if tag == "projects.readFile" {
                    text::read(&app, &root, raw, &input)
                } else {
                    let path = relative(raw)?;
                    let _save = app
                        .saves
                        .lock()
                        .map_err(|_| anyhow::anyhow!("Cannot lock workspace"))?;
                    text::write(&root, path, &input)
                }
            }
            _ => search::run(&root, tag, &input, files.as_deref()),
        }
    })
    .await?
}

// Resolve absolute links once. Keep the canonical location for the lifetime of a
// signed URL, then open each component without following replacement symlinks.
pub(crate) fn preview_path(
    app: &App,
    root: &Path,
    raw: &str,
    host: bool,
) -> Result<(PathBuf, PathBuf)> {
    use std::path::Component;
    let requested = Path::new(raw);
    if !requested.is_absolute() {
        return Ok((root.to_owned(), relative(raw)?.to_owned()));
    }
    ensure!(
        raw.len() <= 4096
            && !raw.contains('\0')
            && !requested
                .components()
                .any(|p| matches!(p, Component::ParentDir)
                    || p.as_os_str().eq_ignore_ascii_case(".git")),
        "workspace_path_outside_root"
    );
    #[cfg(windows)]
    ensure!(
        matches!(requested.components().next(),Some(Component::Prefix(p)) if matches!(p.kind(),std::path::Prefix::Disk(_)|std::path::Prefix::VerbatimDisk(_))),
        "Expected local drive"
    );
    let resolved = requested.canonicalize()?;
    let base = if resolved.starts_with(root) {
        root
    } else {
        ensure!(host, "workspace_path_outside_root");
        let private = Path::new(required(&app.config, "cwd")?);
        if resolved.starts_with(private) {
            // A managed project may be a sibling under Cadre home. Never expose
            // the server's database, provider homes or another thread's scratch.
            let projects = private.join("projects");
            ensure!(
                resolved.starts_with(&projects)
                    && app.store.projects()?["projects"]
                        .as_array()
                        .is_some_and(|rows| rows.iter().any(|p| p["archivedAt"].is_null()
                            && p["workspaceRoot"].as_str().is_some_and(|s| {
                                let path = Path::new(s);
                                path.parent() == Some(projects.as_path())
                                    && resolved.starts_with(path)
                            }))),
                "workspace_path_outside_root"
            );
        }
        #[cfg(unix)]
        ensure!(
            !["/dev", "/proc", "/sys"]
                .iter()
                .any(|p| resolved.starts_with(p)),
            "path_not_file"
        );
        resolved
            .ancestors()
            .last()
            .context("Missing filesystem root")?
    };
    let path = resolved
        .strip_prefix(base)?
        .to_str()
        .context("Invalid path")?;
    #[cfg(windows)]
    let normalized = path.replace('\\', "/");
    #[cfg(windows)]
    let path = normalized.as_str();
    ensure!(resolved.is_file(), "path_not_file");
    Ok((base.to_owned(), relative(path)?.to_owned()))
}

pub(crate) fn open_asset(root: &Path, path: &Path) -> Result<fs::File> {
    let path = relative(path.to_str().context("Invalid path")?)?;
    Ok(text::open(root, path)?)
}

fn relative(raw: &str) -> Result<&Path> {
    let path = Path::new(raw);
    ensure!(
        !path.is_absolute()
            && raw.len() <= 4096
            && !raw.contains(['\0', '\\'])
            && !raw
                .split('/')
                .any(|s| matches!(s, "" | "." | "..") || s.eq_ignore_ascii_case(".git")),
        "workspace_path_outside_root"
    );
    Ok(path)
}

fn absolute(input: &str) -> Result<PathBuf> {
    ensure!(input.len() <= 4096 && !input.contains('\0'), "Invalid path");
    if input == "~" || input.starts_with("~/") {
        return Ok(
            PathBuf::from(std::env::var_os("HOME").context("Missing home")?)
                .join(input.trim_start_matches('~').trim_start_matches('/')),
        );
    }
    ensure!(Path::new(input).is_absolute(), "Expected absolute path");
    Ok(PathBuf::from(input))
}

fn children(parent: &Path, private: &Path) -> Result<Vec<PathBuf>> {
    let mut result = Vec::new();
    for row in fs::read_dir(parent)?.take(20_000) {
        let row = row?;
        if !row.file_type()?.is_dir()
            || row.path().starts_with(private)
            || row.file_name().eq_ignore_ascii_case(".git")
        {
            continue;
        }
        result.push(row.path());
    }
    result.sort();
    Ok(result)
}

fn folders(app: &App, tag: &str, input: &Value, private: &Path) -> Result<Value> {
    if tag == "workspace.taskFolder" {
        let path = absolute(required(input, "worktreePath")?)?;
        return Ok(json!({"taskFolder":git::task::lookup(app,private,&path)?}));
    }
    if tag == "filesystem.getMetadata" {
        let paths = input["paths"].as_array().context("No paths")?;
        ensure!(paths.len() <= 64, "Too many paths");
        let entries = paths
            .iter()
            .map(|p| {
                let Some((path, m)) = p
                    .as_str()
                    .and_then(|s| absolute(s).ok())
                    .and_then(|p| p.canonicalize().ok())
                    .filter(|p| !p.starts_with(private))
                    .and_then(|p| Some((p.clone(), p.metadata().ok()?)))
                else {
                    return Value::Null;
                };
                if m.is_file() {
                    let mut row = json!({"kind":"file","byteLength":m.len()});
                    if let Some(mime) = image_type(&path) {
                        row["mimeType"] = json!(mime);
                    }
                    row
                } else {
                    json!({"kind":if m.is_dir(){"directory"}else{"other"}})
                }
            })
            .collect::<Vec<_>>();
        return Ok(json!({"entries":entries}));
    }
    if tag == "filesystem.browse" {
        let partial = required(input, "partialPath")?;
        let path = if partial.starts_with('~') || Path::new(partial).is_absolute() {
            absolute(partial)?
        } else {
            absolute(required(input, "cwd")?)?.join(partial)
        };
        let (parent, prefix) = if partial.ends_with('/') || partial == "~" {
            (path, String::new())
        } else {
            (
                path.parent().context("Invalid path")?.to_owned(),
                name(&path).to_lowercase(),
            )
        };
        let parent = parent.canonicalize()?;
        ensure!(!parent.starts_with(private), "Private path");
        let entries = children(&parent, private)?
            .into_iter()
            .filter(|p| name(p).to_lowercase().starts_with(&prefix))
            .take(128)
            .map(|p| json!({"name":name(&p),"fullPath":p}))
            .collect::<Vec<_>>();
        return Ok(json!({"parentPath":parent,"entries":entries}));
    }
    if tag == "workspace.scanFolders" {
        let root = absolute(required(input, "workspaceRoot")?)?.canonicalize()?;
        ensure!(!root.starts_with(private), "Private path");
        let list=children(&root,private)?.into_iter().filter(|p|!name(p).starts_with('.'))
            .take(128).map(|p|json!({"path":p,"name":name(&p),"source":"child","isGitRepository":p.join(".git").exists()})).collect::<Vec<_>>();
        return Ok(
            json!({"workspaceRoot":root,"isGitRepository":root.join(".git").exists(),"codeWorkspaceFile":null,"folders":list}),
        );
    }
    let projects = app.store.projects()?;
    let proj = projects["projects"]
        .as_array()
        .context("No projects")?
        .iter()
        .find(|p| p["id"] == input["projectId"] && p["archivedAt"].is_null())
        .context("Missing project")?;
    let root = Path::new(required(proj, "workspaceRoot")?);
    if matches!(
        tag,
        "workspace.layoutCommands" | "workspace.approveLayoutCommands"
    ) {
        let path = root.canonicalize()?;
        ensure!(
            path == root
                && (!path.starts_with(private) || path.parent() == Some(&private.join("projects"))),
            "Invalid project"
        );
        return Ok(
            json!({"commands":git::layout_commands(app,&path,required(input,"projectId")?,(tag=="workspace.approveLayoutCommands").then_some(&input["approvals"]))?}),
        );
    }
    let tracked = proj["trackedFolders"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let used = crate::project::used_folders(
        &*app.store.connection()?,
        required(proj, "id")?,
        root,
        tracked,
    )?;
    let mut added = Vec::new();
    for folder in tracked {
        let path = Path::new(required(folder, "path")?);
        let state = if !path.is_dir() {
            "missing"
        } else if path.join(".git").exists() {
            "git"
        } else {
            "plain"
        };
        let mut row = json!({"path":path,"name":folder["name"],"state":state});
        if used.contains(required(folder, "path")?) {
            row["inUse"] = json!(true);
        }
        added.push(row);
    }
    let mut all = Vec::new();
    if let Ok(path) = root.canonicalize()
        && !path.starts_with(private)
        && !path.join(".git").exists()
    {
        for sub in children(&path, private)? {
            if all.len() + added.len() >= 128 {
                break;
            }
            if sub.join(".git").exists()
                && !name(&sub).starts_with('.')
                && !added.iter().any(|f| f["path"].as_str() == sub.to_str())
            {
                all.push(json!({"name":name(&sub),"path":sub,"state":"git","discovered":true}));
            }
        }
    }
    all.extend(added);
    Ok(json!({"folders":all}))
}

fn name(path: &Path) -> &str {
    path.file_name()
        .and_then(|v| v.to_str())
        .unwrap_or_default()
}

pub(crate) fn image_type(path: &Path) -> Option<&'static str> {
    Some(
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "jpg" | "jpeg" => "image/jpeg",
            "png" => "image/png",
            "webp" => "image/webp",
            "avif" => "image/avif",
            "gif" => "image/gif",
            "svg" => "image/svg+xml",
            "bmp" => "image/bmp",
            "ico" => "image/x-icon",
            _ => return None,
        },
    )
}
