//! Stage privately and publish with exclusive rename. Cancel and retry never clear user folders.
use super::*;
use crate::{auth::Permissions, rpc::ServiceReply};
use chrono::Utc;
use std::{collections::BTreeMap, sync::Mutex};
use tokio::sync::oneshot;
use uuid::Uuid;

type Stop = oneshot::Sender<()>;
struct Job {
    input: Value,
    snapshot: Value,
    cancel: Option<Stop>,
}
type Jobs = BTreeMap<String, Job>;
pub struct Registry {
    jobs: Mutex<Jobs>,
    events: broadcast::Sender<Arc<Value>>,
}

impl Default for Registry {
    fn default() -> Self {
        Self {
            jobs: Mutex::default(),
            events: broadcast::channel(32).0,
        }
    }
}
fn list(jobs: &Jobs) -> Value {
    Value::Array(jobs.values().map(|v| v.snapshot.clone()).collect())
}
impl Registry {
    fn notify(&self, jobs: &Jobs) {
        if self.events.receiver_count() > 0 {
            let _ = self.events.send(Arc::new(list(jobs)));
        }
    }
    fn lock(&self) -> std::sync::MutexGuard<'_, Jobs> {
        self.jobs.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn update(&self, id: &str, phase: &str, stage: &str, percent: Option<u8>) {
        let mut jobs = self.lock();
        let Some(job) = jobs.get_mut(id) else { return };
        let s = &mut job.snapshot;
        if s["phase"] != "running" {
            return;
        }
        if phase == "running" && s["stage"] == stage && s["percent"] == json!(percent) {
            return;
        }
        s["stage"] = json!(stage);
        s["percent"] = json!(percent);
        s["sequence"] = json!(s["sequence"].as_u64().unwrap_or_default() + 1);
        if phase != "running" {
            job.cancel = None;
            s["phase"] = json!(phase);
            s["endedAt"] = json!(Utc::now());
            if phase == "failed" {
                s["error"] =
                    json!("Clone failed. Check the repository, credentials and destination.");
            }
        }
        self.notify(&jobs);
    }
    fn progress(&self, id: &str, line: &[u8]) {
        let line = String::from_utf8_lossy(line);
        let Some((prefix, _)) = line.split_once('%') else {
            return;
        };
        let stage = if prefix.contains("Receiving objects") {
            "receiving"
        } else if prefix.contains("Resolving deltas") {
            "resolving"
        } else if prefix.contains("Updating files") {
            "checkout"
        } else if prefix.contains("Counting objects") {
            "counting"
        } else {
            return;
        };
        let Some(n) = prefix
            .split_whitespace()
            .last()
            .and_then(|n| n.parse::<u8>().ok())
            .filter(|n| *n <= 100)
        else {
            return;
        };
        if n.is_multiple_of(5) {
            self.update(id, "running", stage, Some(n));
        }
    }
}

fn name(input: &Value) -> Result<String> {
    ensure!(
        input.get("provider").is_none_or(|v| v == "github"),
        "Only GitHub is enabled"
    );
    let raw = if let Some(v) = input.get("remoteUrl") {
        v.as_str().context("Missing remote")?
    } else {
        required(input, "repository")?
    };
    ensure!(raw.len() <= 512, "Invalid repository");
    let repo = if input.get("remoteUrl").is_none() && raw.split('/').count() == 2 {
        github::repository(&format!("https://github.com/{raw}"))?
    } else {
        github::repository(raw)?
    };
    ensure!(!repo.starts_with('-'), "Invalid repository");
    Ok(repo)
}

pub(super) fn info(repo: &str) -> Value {
    json!({"provider":"github","nameWithOwner":repo,"url":format!("https://github.com/{repo}"),"sshUrl":format!("git@github.com:{repo}.git")})
}

async fn lookup(git: &Git, input: &Value) -> Result<Value> {
    let repo = name(input)?;
    let (ok, bytes) = git
        .run(
            git.worktrees.parent().context("Server directory")?,
            &[
                "repo",
                "view",
                &format!("github.com/{repo}"),
                "--json",
                "nameWithOwner",
            ],
            true,
            65536,
        )
        .await?;
    ensure!(ok, "GitHub lookup failed");
    let result: Value = serde_json::from_slice(&bytes)?;
    let actual = required(&result, "nameWithOwner")?;
    ensure!(
        actual.eq_ignore_ascii_case(&repo),
        "Unexpected repository identity"
    );
    Ok(info(actual))
}

#[derive(Clone)]
struct Target {
    repo: String,
    remote: String,
    path: PathBuf,
    subdir: PathBuf,
}

impl Target {
    fn new(git: &Git, input: &Value) -> Result<Self> {
        let root = git.clone_root.as_deref().context("No clone root")?;
        let path = PathBuf::from(required(input, "destinationPath")?);
        let parent = path.parent().context("Missing parent")?;
        let folder = path
            .file_name()
            .and_then(|s| s.to_str())
            .context("Invalid folder")?;
        ensure!(
            path.is_absolute()
                && parent.canonicalize()? == root
                && !folder.starts_with('.')
                && !folder.contains(char::is_control)
                && folder.trim() == folder,
            "Invalid clone destination"
        );
        let path = root.join(folder);
        ensure!(
            matches!(path.symlink_metadata(),Err(ref e) if e.kind()==std::io::ErrorKind::NotFound),
            "Destination already exists"
        );
        let subdir =
            match input.get("subdirectory") {
                None => PathBuf::new(),
                Some(v) => {
                    let raw = v.as_str().context("Invalid subdirectory")?;
                    ensure!(
                        raw.len() < 1024
                            && !raw.contains(['\\', '\0', ':'])
                            && raw.split('/').all(|s| !matches!(s, "" | ".." | ".")
                                && !s.eq_ignore_ascii_case(".git")),
                        "Invalid subdirectory"
                    );
                    PathBuf::from(raw)
                }
            };
        let repo = name(input)?;
        ensure!(
            input
                .get("protocol")
                .is_none_or(|v| v == "auto" || v == "https"),
            "Select HTTPS"
        );
        let remote = format!("https://github.com/{repo}.git");
        Ok(Self {
            repo,
            remote,
            path,
            subdir,
        })
    }
    fn result(&self) -> Value {
        let cwd = if self.subdir.as_os_str().is_empty() {
            self.path.clone()
        } else {
            self.path.join(&self.subdir)
        };
        json!({"remoteUrl":self.remote,"repository":info(&self.repo),"cwd":cwd})
    }
    fn publish(&self, tmp: tempfile::TempDir) -> Result<()> {
        let repo = tmp.path().join("repo");
        let folder = repo.join(&self.subdir);
        ensure!(
            folder.is_dir() && folder.canonicalize()? == folder,
            "Subdirectory unavailable"
        );
        #[cfg(any(target_os = "linux", target_vendor = "apple"))]
        {
            use rustix::fs::{CWD, RenameFlags, renameat_with};
            renameat_with(CWD, &repo, CWD, &self.path, RenameFlags::NOREPLACE)?;
        }
        #[cfg(windows)]
        std::fs::rename(repo, &self.path)?;
        #[cfg(not(any(windows, target_os = "linux", target_vendor = "apple")))]
        bail!("Exclusive directory rename unavailable");
        Ok(())
    }
}

async fn download(app: &App, target: &Target, id: Option<&str>) -> Result<tempfile::TempDir> {
    let git = app.git.as_ref().context("Git disabled")?;
    let _slot = git.commands.acquire().await?;
    let root = git.clone_root.as_deref().context("Missing root")?;
    ensure!(root.canonicalize()? == root, "Clone root changed");
    let stage = tempfile::Builder::new()
        .prefix(".cadre-clone-")
        .tempdir_in(root)?;
    let mut cmd = git.command(stage.path(), false, None)?;
    cmd.env("GIT_ALLOW_PROTOCOL", "https").args([
        "-c",
        "http.followRedirects=false",
        "-c",
        "credential.helper=",
    ]);
    if let Some(gh) = &git.github {
        git.github_auth(&mut cmd)?;
        let quoted = gh
            .to_str()
            .context("Invalid GitHub executable")?
            .replace('\'', "'\"'\"'");
        cmd.env("GH_HOST", "github.com")
            .env("GH_PROMPT_DISABLED", "1");
        if let Some(config) = std::env::var_os("GH_CONFIG_DIR") {
            cmd.env("GH_CONFIG_DIR", config);
        }
        cmd.args([
            "-c",
            &format!(
                "credential.https://github.com.helper=!'{}' auth git-credential",
                quoted
            ),
        ]);
    }
    let mut child = cmd
        .args([
            "clone",
            "--progress",
            "--no-local",
            "--",
            &target.remote,
            "repo",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stderr = child.stderr.take().context("No progress stream")?;
    timeout(Duration::from_secs(900), async {
        let mut chunk = [0; 4096];
        let mut line = Vec::new();
        loop {
            let n = stderr.read(&mut chunk).await?;
            if n == 0 {
                break;
            }
            for byte in &chunk[..n] {
                if matches!(byte, b'\r' | b'\n') {
                    if let Some(id) = id {
                        app.clones.progress(id, &line);
                    }
                    line.clear();
                } else if line.len() < 512 {
                    line.push(*byte);
                }
            }
        }
        ensure!(child.wait().await?.success(), "Git clone failed");
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    Ok(stage)
}

async fn run(
    app: App,
    target: Target,
    id: String,
    title: String,
    mut cancelled: oneshot::Receiver<()>,
) {
    let stage = tokio::select! {
        biased;
        _=&mut cancelled=>None,
        result=download(&app,&target,Some(&id))=>Some(result)
    };
    let accepted = app
        .clones
        .lock()
        .get_mut(&id)
        .and_then(|j| j.cancel.take())
        .is_some();
    let phase = match stage {
        None => "cancelled",
        _ if !accepted => "cancelled",
        Some(Err(_)) => "failed",
        Some(Ok(stage)) => {
            app.clones.update(&id, "running", "checkout", None);
            let owner = app.clone();
            let project = json!({"type":"project.create","commandId":format!("clone:{}",Uuid::new_v4()),
                "projectId":id,"workspaceRoot":target.result()["cwd"],"title":title});
            let saved = tokio::task::spawn_blocking(move || {
                target.publish(stage)?;
                owner.store.mutate_project(&project)
            })
            .await;
            if matches!(saved, Ok(Ok(_))) {
                "done"
            } else {
                "failed"
            }
        }
    };
    app.clones.update(
        &id,
        phase,
        if phase == "done" {
            "checkout"
        } else {
            "connecting"
        },
        (phase == "done").then_some(100),
    );
}

fn start(app: &App, input: Value, retry: bool) -> Result<Value> {
    let git = app.git.as_ref().context("Git disabled")?;
    let id = required(&input, "projectId")?.to_owned();
    let input = if retry {
        let jobs = app.clones.lock();
        let Some(job) = jobs
            .get(&id)
            .filter(|j| matches!(j.snapshot["phase"].as_str(), Some("failed" | "cancelled")))
        else {
            return Ok(json!({"applied":false}));
        };
        job.input.clone()
    } else {
        input
    };
    let title = required(&input, "title")?.to_owned();
    ensure!(
        id.len() <= 256 && title.len() <= 1024 && input.to_string().len() <= 8192,
        "Invalid project"
    );
    let target = Target::new(git, &input)?;
    let mut result = target.result();
    result["projectId"] = json!(id);
    let db = app.store.connection()?;
    let exists:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM projection_projects WHERE project_id=?1 OR (workspace_root=?2 AND deleted_at IS NULL))",
        rusqlite::params![id,result["cwd"].as_str()],|row|row.get(0))?;
    ensure!(!exists, "Duplicate project");
    drop(db);
    let mut jobs = app.clones.lock();
    let running = jobs
        .values()
        .filter(|j| j.snapshot["phase"] == "running")
        .collect::<Vec<_>>();
    ensure!(
        running.len() < 4
            && !running.iter().any(|job| job.snapshot["projectId"] == id
                || job.snapshot["destinationPath"] == json!(target.path)),
        "Clone already running"
    );
    let sequence = jobs
        .get(&id)
        .and_then(|j| j.snapshot["sequence"].as_u64())
        .map_or(0, |n| n + 1);
    if jobs.len() >= 32
        && !jobs.contains_key(&id)
        && let Some(key) = jobs
            .iter()
            .filter(|(_, j)| j.snapshot["phase"] != "running")
            .min_by_key(|(_, j)| j.snapshot["endedAt"].as_str())
            .map(|(k, _)| k.to_owned())
    {
        jobs.remove(&key);
    }
    let snapshot = json!({"projectId":id,"remoteUrl":target.remote,"destinationPath":target.path,"repository":result["repository"],
        "phase":"running","stage":"connecting","percent":null,"detail":null,"error":null,
        "startedAt":Utc::now(),"endedAt":null,"sequence":sequence});
    let (cancel, wait) = oneshot::channel();
    jobs.insert(
        id.clone(),
        Job {
            input,
            snapshot,
            cancel: Some(cancel),
        },
    );
    app.clones.notify(&jobs);
    tokio::spawn(run(app.clone(), target, id, title, wait));
    Ok(if retry {
        json!({"applied":true})
    } else {
        result
    })
}

pub fn handles(tag: &str) -> bool {
    matches!(
        tag,
        "sourceControl.lookupRepository"
            | "sourceControl.cloneRepository"
            | "sourceControl.publishHost"
            | "sourceControl.publishRepository"
            | "sourceControl.signInStart"
            | "sourceControl.signInWait"
            | "sourceControl.signInCancel"
            | "sourceControl.appAccess"
            | "sourceControl.star"
            | "sourceControl.starred"
            | "projectClone.start"
            | "projectClone.cancel"
            | "projectClone.retry"
            | "subscribeProjectClones"
    )
}

pub async fn call(
    app: &App,
    access: Permissions,
    owner: Uuid,
    tag: &str,
    input: Value,
) -> Result<ServiceReply, Value> {
    if tag == "subscribeProjectClones" {
        let jobs = app.clones.lock();
        return Ok((list(&jobs), Some(app.clones.events.subscribe())));
    }
    match tag {
        "sourceControl.publishHost" => {
            return Ok((
                json!({"host":if input["provider"]=="github"{Some("github.com")}else{None}}),
                None,
            ));
        }
        "sourceControl.appAccess"
        | "sourceControl.signInStart"
        | "sourceControl.signInWait"
        | "sourceControl.signInCancel" => {
            return sign_in::call(app, access, owner, tag, &input)
                .await
                .map(|v| (v, None));
        }
        _ => {}
    }
    let lookup_only = matches!(
        tag,
        "sourceControl.lookupRepository" | "sourceControl.starred"
    );
    if !lookup_only && !access.git_write {
        return Err(
            json!({"_tag":"EnvironmentAuthorizationError","requiredScope":auth::GIT_WRITE,"message":"This operation requires source control access."}),
        );
    }
    if tag == "sourceControl.star" || tag == "sourceControl.starred" {
        let result = if let Some(git) = &app.git {
            hosting::star(git, &input, tag == "sourceControl.star")
                .await
                .unwrap_or(false)
        } else {
            false
        };
        return Ok((json!(result), None));
    }
    if tag == "projectClone.cancel" {
        let mut jobs = app.clones.lock();
        let cancelled = input["projectId"]
            .as_str()
            .and_then(|id| jobs.get_mut(id))
            .and_then(|job| job.cancel.take())
            .is_some_and(|cancel| cancel.send(()).is_ok());
        return Ok((json!({"applied":cancelled}), None));
    }
    let result = async {
        let git = app.git.as_ref().context("Git disabled")?;
        if tag == "sourceControl.publishRepository" {
            return hosting::publish(app, git, &input).await;
        }
        if lookup_only {
            return lookup(git, &input).await;
        }
        if tag == "sourceControl.cloneRepository" {
            let target = Target::new(git, &input)?;
            let stage = download(app, &target, None).await?;
            target.publish(stage)?;
            return Ok(target.result());
        }
        let retry = tag == "projectClone.retry";
        let app = app.clone();
        tokio::task::spawn_blocking(move || start(&app, input, retry)).await?
    }
    .await;
    result.map(|v|(v,None)).map_err(|_:anyhow::Error|json!({"_tag":"SourceControlRepositoryError","provider":"github","operation":tag,
        "detail":if tag=="sourceControl.publishRepository"{"Only new private GitHub.com repositories and local checkouts without remotes are supported. Check GitHub and origin before retrying."}else{"Check the GitHub repository, credentials and clone root. Choose a new folder directly inside the configured root."}}))
}
