//! Git for explicitly connected local projects. Only the launcher chooses executables.
mod action;
pub(crate) mod checkpoint;
pub mod clone;
mod discovery;
mod feed;
mod github;
pub(crate) mod handoff;
mod hosting;
pub(crate) mod identity;
mod launch;
pub(crate) mod setup;
pub(crate) mod sign_in;
pub(crate) mod task;
pub(crate) use github::{agent, change_link, issues, watch};
pub(crate) use launch::{handoff_base, launch_agent, layout_commands, retry};
mod refs;
mod review;

use crate::{App, auth, command::required, store::Store};
use anyhow::{Context, Result, bail, ensure};
use clap::Args;
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::AsyncReadExt,
    process::Command,
    sync::{RwLock, Semaphore, broadcast},
    time::timeout,
};

#[derive(Args)]
#[group(id = "GitOptions")]
pub struct Options {
    /// Enable Git reads for trusted project folders using this absolute Git executable.
    #[arg(long)]
    git_command: Option<PathBuf>,
    /// Permit local commits, branch and worktree changes, initialization and fast-forward pulls.
    #[arg(long,requires_all=["editable","git_command"])]
    git_write: bool,
    /// Save turn snapshots under refs/cadre using a private index in registered Git projects.
    #[arg(long, requires = "git_write")]
    checkpoints: bool,
    /// Also allow explicit non-force pushes to origin and GitHub pull request creation.
    #[arg(long, requires = "git_write")]
    git_publish: bool,
    /// Optional absolute path to a signed-in gh executable for GitHub.com pull requests.
    #[arg(long, requires = "git_command")]
    github_cli: Option<PathBuf>,
    /// Use an independent GitHub App with device flow in place of the gh profile.
    #[arg(long,requires_all=["editable","github_cli"])]
    github_app_client_id: Option<String>,
    /// Allow explicit GitHub issue edits, state changes and public comments using gh.
    #[arg(long,requires_all=["github_cli","git_write"])]
    github_issues_write: bool,
    /// Allow explicit GitHub pull request edits, comments and reviews through gh.
    #[arg(long,requires_all=["github_cli","git_write"])]
    github_reviews_write: bool,
    /// Allow creating private GitHub.com repositories and starring repositories.
    #[arg(long,requires_all=["github_cli","git_publish"])]
    github_repositories_write: bool,
    /// Permit GitHub clones into new subdirectories under this trusted local folder.
    #[arg(long, requires = "git_write")]
    clone_root: Option<PathBuf>,
}

pub struct Git {
    clone_root: Option<PathBuf>,
    binary: PathBuf,
    github: Option<PathBuf>,
    pub(crate) sign_in: Option<Arc<sign_in::SignIn>>,
    pub write: bool,
    pub checkpoints: bool,
    issues_write: bool,
    reviews_write: bool,
    repositories_write: bool,
    publish: bool,
    worktrees: PathBuf,
    commands: Semaphore,
    pub(crate) access: RwLock<()>,
    feeds: feed::Feeds,
    identities: identity::Cache,
    pull_requests: github::Cache,
}

impl Git {
    pub(crate) fn advertise(&self, caps: &mut Value) {
        caps["repositoryIdentity"] = json!(true);
        caps["vcsBranchStatus"] = json!(true);
        caps["ignoredFileListing"] = json!(true);
        caps["ignoredFileSearch"] = json!(true);
        caps["projectCloneTracking"] = json!(self.clone_root.is_some());
        if self.github.is_some() {
            for name in [
                "issues",
                "issueLinkedThreads",
                "pullRequests",
                "pullRequestChecks",
                "threadPullRequestLinking",
                "threadPullRequests",
                "linkedThreadRefreshes",
            ] {
                caps[name] = json!(true);
            }
        }
    }
}

impl Options {
    pub fn build(self, dir: &Path) -> Result<Option<Git>> {
        let Some(binary) = self.git_command else {
            return Ok(None);
        };
        for file in std::iter::once(&binary).chain(self.github_cli.iter()) {
            ensure!(
                file.is_absolute() && file.is_file(),
                "Expected an absolute Git or gh executable path"
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                ensure!(
                    file.metadata()?.permissions().mode() & 0o111 != 0,
                    "Git or gh is not executable"
                );
            }
        }
        let worktrees = dir.join("worktrees");
        if self.git_write {
            std::fs::create_dir_all(&worktrees)?;
            ensure!(
                worktrees.symlink_metadata()?.is_dir(),
                "Invalid worktree directory"
            );
        }
        let clone_root = if let Some(root) = self.clone_root {
            ensure!(
                root.is_absolute() && root.symlink_metadata()?.is_dir(),
                "Expected an absolute clone directory"
            );
            let root = root.canonicalize()?;
            ensure!(
                !root.starts_with(dir) || root == dir.join("projects"),
                "Keep clones separate from server state"
            );
            Some(root)
        } else {
            None
        };
        Ok(Some(Git {
            clone_root,
            binary,
            github: self.github_cli,
            sign_in: self
                .github_app_client_id
                .map(sign_in::SignIn::new)
                .transpose()?,
            write: self.git_write,
            checkpoints: self.checkpoints,
            issues_write: self.github_issues_write,
            reviews_write: self.github_reviews_write,
            repositories_write: self.github_repositories_write,
            publish: self.git_publish,
            worktrees,
            commands: Semaphore::new(6),
            access: RwLock::new(()),
            feeds: Default::default(),
            identities: Default::default(),
            pull_requests: Default::default(),
        }))
    }
}

pub struct Refreshes {
    pub(crate) sync_links: Arc<tokio::sync::Notify>,
    pub(crate) check_watches: Arc<tokio::sync::Notify>,
    sequence: std::sync::Mutex<u64>,
    reported: std::sync::Mutex<std::collections::HashMap<String, Value>>,
    events: broadcast::Sender<Arc<Value>>,
}
impl Default for Refreshes {
    fn default() -> Self {
        Self {
            sync_links: Default::default(),
            check_watches: Default::default(),
            sequence: Default::default(),
            reported: Default::default(),
            events: broadcast::channel(16).0,
        }
    }
}

impl Refreshes {
    pub fn subscribe(&self) -> Reply {
        let revision = self.sequence.lock().unwrap_or_else(|e| e.into_inner());
        (json!(*revision), Some(self.events.subscribe()))
    }
    pub async fn invalidate(&self, git: Option<&Git>) {
        if let Some(git) = git {
            git.pull_requests.lock().await.clear();
        }
        let mut revision = self.sequence.lock().unwrap_or_else(|e| e.into_inner());
        *revision += 1;
        let _ = self.events.send(Arc::new(json!(*revision)));
    }
}

pub fn handles(method: &str) -> bool {
    github::reviews::handles(method)
        || method == "workspace.addTaskFolderRepository"
        || method == "server.discoverSourceControl"
        || method.starts_with("vcs.")
        || matches!(
            method,
            "subscribeVcsBranch"
                | "subscribeVcsStatus"
                | "orchestration.getTurnDiff"
                | "orchestration.getFullThreadDiff"
                | "review.getBranchCommits"
                | "review.getDiffPreview"
                | "review.getDiffFileContents"
                | "git.runStackedAction"
                | "git.resolvePullRequest"
                | "git.preparePullRequestThread"
                | "pullRequests.list"
                | "pullRequests.reviewGuide"
                | "pullRequests.generateReviewGuide"
                | "pullRequests.summary"
                | "pullRequests.detail"
                | "pullRequests.preview"
                | "pullRequests.checks"
                | "pullRequests.routing"
                | "pullRequests.routingIdentity"
                | "pullRequests.linkedThreads"
                | "pullRequests.listStats"
                | "pullRequests.filterOptions"
                | "pullRequests.artifacts"
                | "pullRequests.stack"
                | "pullRequests.changeBreakdown"
                | "pullRequests.reportState"
                | "pullRequests.labelCandidates"
        )
}

type Reply = (Value, Option<broadcast::Receiver<Arc<Value>>>);

pub async fn pull_request_diff(
    axum::extract::State(app): axum::extract::State<App>,
    headers: axum::http::HeaderMap,
    axum::Json(input): axum::Json<Value>,
) -> axum::response::Response {
    use axum::{Json, http::StatusCode, response::IntoResponse};
    if !app.auth.is_authenticated(&headers) {
        return auth::invalid();
    }
    if let Some(git) = &app.git
        && let Ok(data) = github::request(&app, git, "pullRequests.diff", &input, false).await
    {
        return Json(data).into_response();
    }
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(
            json!({"_tag":"PullRequestOperationError","operation":"diff",
        "detail":"The pull request diff is unavailable, changed, or exceeds the size limit."}),
        ),
    )
        .into_response()
}

pub async fn call(
    app: &App,
    access: auth::Permissions,
    method: &str,
    input: Value,
) -> Result<Reply, Value> {
    if method == "workspace.addTaskFolderRepository" {
        return task::add(app, access, input).await;
    }
    if method == "orchestration.launchThread" {
        return launch::launch(app, access, input).await;
    }
    if matches!(
        method,
        "orchestration.getTurnDiff" | "orchestration.getFullThreadDiff"
    ) {
        return checkpoint::diff(app,method,&input).await.map(|value|(value,None)).map_err(|_|json!({
            "_tag":if method=="orchestration.getTurnDiff"{"OrchestrationGetTurnDiffError"}else{"OrchestrationGetFullThreadDiffError"},
            "message":"The requested checkpoints are unavailable, too large or from different repositories."
        }));
    }
    if method == "server.discoverSourceControl" {
        return Ok((discovery::discover(app).await, None));
    }
    let write = matches!(
        method,
        "git.runStackedAction"
            | "git.preparePullRequestThread"
            | "vcs.createRef"
            | "vcs.switchRef"
            | "vcs.createWorktree"
            | "vcs.removeWorktree"
            | "vcs.init"
            | "vcs.pull"
    );
    let review_write = github::reviews::writes(method);
    let denied = if method == "pullRequests.generateReviewGuide" && !access.editable {
        Some("orchestration:operate")
    } else if (write || review_write) && !access.git_write {
        Some(auth::GIT_WRITE)
    } else if method == "git.preparePullRequestThread"
        && input["mode"] == "worktree"
        && input.get("threadId").is_some()
        && !access.editable
    {
        Some("orchestration:operate")
    } else if method.starts_with("review.") && !access.file_read {
        Some(auth::FILE_READ)
    } else {
        None
    };
    if let Some(scope) = denied {
        return Err(
            json!({"_tag":"EnvironmentAuthorizationError","requiredScope":scope,
            "message":"This session does not grant the requested repository access."}),
        );
    }
    let result = match &app.git {
        Some(git) if method.starts_with("pullRequests.") => {
            let writable = access.git_write && git.reviews_write;
            if review_write && !writable {
                Err(anyhow::anyhow!("PR writes disabled"))
            } else {
                let response = github::request(app, git, method, &input, writable).await;
                if review_write && response.is_ok() {
                    app.pr_refreshes.invalidate(Some(git)).await;
                }
                response.map(|v| (v, None))
            }
        }
        Some(git) => {
            git.dispatch(app, method, &input, write, access.terminal_operate)
                .await
        }
        None => Err(anyhow::anyhow!("Git disabled")),
    };
    // Neither git stderr nor argv (including remote URLs) may reach the wire.
    result.map_err(|_| {
        let cwd=input["cwd"].as_str().unwrap_or("");
        let detail="Repository unavailable, invalid request, or Git operation refused.";
        if method.starts_with("pullRequests.") {
            json!({"_tag":"PullRequestOperationError","operation":method,"detail":"GitHub CLI unavailable or the request did not match a connected project."})
        } else if method=="vcs.init" {
            json!({"_tag":"VcsRepositoryDetectionError","operation":method,"cwd":cwd,"detail":detail})
        } else {
            json!({"_tag":"GitCommandError","operation":method,"command":"git","cwd":cwd,"detail":detail})
        }
    })
}

impl Git {
    async fn dispatch(
        &self,
        app: &App,
        method: &str,
        input: &Value,
        write: bool,
        terminal: bool,
    ) -> Result<Reply> {
        let (cwd, base) = registered(app, required(input, "cwd")?).await?;
        let repo = Repo {
            git: self,
            cwd: &cwd,
            base: base.as_deref(),
        };
        if method == "git.runStackedAction" {
            ensure!(self.write, "Writes disabled");
            return action::start(app, cwd, base, input);
        }
        if write {
            ensure!(self.write, "Writes disabled");
            let _lock = self.access.write().await;
            let result = if method == "git.preparePullRequestThread" {
                repo.prepare_pr(app, input).await
            } else if method == "vcs.removeWorktree"
                && Path::new(required(input, "path")?)
                    .parent()
                    .and_then(Path::parent)
                    == Some(self.worktrees.as_path())
            {
                task::remove(app, &repo, input, terminal).await
            } else {
                repo.mutate(app, method, input).await
            };
            self.feeds.invalidate(&cwd).await;
            return Ok((result?, None));
        }
        if method == "git.resolvePullRequest" {
            return Ok((repo.resolve_pr(input).await?, None));
        }
        let _lock = self.access.read().await;
        let value = match method {
            "subscribeVcsStatus" | "subscribeVcsBranch" => {
                return self.feeds.subscribe(app, &repo, method, input).await;
            }
            "vcs.refreshBranch" => {
                self.feeds.invalidate(&cwd).await;
                Value::Null
            }
            "vcs.refreshStatus" => {
                let mut status = repo.status(false).await?;
                drop(_lock);
                if input["localOnly"] != true && self.github.is_some() {
                    repo.refresh_pr(&mut status).await;
                }
                self.feeds.invalidate(&cwd).await;
                if input["omitResult"] == true {
                    let mut omitted = json!({"omitted":true});
                    if let Some(digest) = status.get("refsDigest") {
                        omitted["refsDigest"] = digest.clone();
                    }
                    omitted
                } else {
                    status
                }
            }
            "vcs.listRefs" => repo.list_refs(input).await?,
            "review.getDiffPreview" => repo.preview(input).await?,
            "review.getBranchCommits" => repo.commits(input).await?,
            "review.getDiffFileContents" => repo.contents(input).await?,
            _ => bail!("Unknown Git operation"),
        };
        Ok((value, None))
    }

    pub(crate) async fn run(
        &self,
        cwd: &Path,
        args: &[&str],
        gh: bool,
        cap: usize,
    ) -> Result<(bool, Vec<u8>)> {
        self.run_index(cwd, args, gh, cap, None).await
    }

    fn command(&self, cwd: &Path, gh: bool, index: Option<&Path>) -> Result<Command> {
        let mut cmd = Command::new(if gh {
            self.github.as_ref().context("Missing gh")?
        } else {
            &self.binary
        });
        cmd.current_dir(cwd)
            .env_clear()
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .kill_on_drop(true);
        for key in [
            "PATH",
            "HOME",
            "SystemRoot",
            "USERPROFILE",
            "TMPDIR",
            "LANG",
        ] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
        if gh {
            cmd.env("GH_PROMPT_DISABLED", "1")
                .env("GH_HOST", "github.com")
                .env("GH_NO_UPDATE_NOTIFIER", "1")
                .env("GH_NO_EXTENSION_UPDATE_NOTIFIER", "1");
            if let Some(config) = std::env::var_os("GH_CONFIG_DIR") {
                cmd.env("GH_CONFIG_DIR", config);
            }
        } else {
            if let Some(index) = index {
                cmd.env("GIT_INDEX_FILE", index);
            }
            let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
            cmd.env("GIT_TERMINAL_PROMPT", "0")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", null)
                .env("GIT_NO_LAZY_FETCH", "1")
                .env("GIT_OPTIONAL_LOCKS", "0")
                .env("GIT_LITERAL_PATHSPECS", "1")
                .env("LC_ALL", "C")
                .args([
                    "--no-pager",
                    "-c",
                    "core.fsmonitor=false",
                    "-c",
                    "core.quotePath=false",
                    "-c",
                    &format!("core.hooksPath={null}"),
                    "-c",
                    "color.ui=false",
                    "-c",
                    "protocol.allow=never",
                    "-c",
                    "protocol.https.allow=always",
                    "-c",
                    "protocol.ssh.allow=always",
                ]);
            if let Some(parent) = cwd.parent() {
                cmd.env("GIT_CEILING_DIRECTORIES", parent);
            }
        }
        Ok(cmd)
    }

    async fn run_index(
        &self,
        cwd: &Path,
        args: &[&str],
        gh: bool,
        cap: usize,
        index: Option<&Path>,
    ) -> Result<(bool, Vec<u8>)> {
        self.read_output(cwd, args, gh, cap, index, false).await
    }

    async fn read_output(
        &self,
        cwd: &Path,
        args: &[&str],
        gh: bool,
        cap: usize,
        index: Option<&Path>,
        partial: bool,
    ) -> Result<(bool, Vec<u8>)> {
        let _slot = self.commands.acquire().await?;
        let mut cmd = self.command(cwd, gh, index)?;
        if gh && args != ["--version"] {
            self.github_auth(&mut cmd)?;
        }
        let mut child = cmd.args(args).spawn()?;
        timeout(
            Duration::from_secs(if gh || matches!(args.first(), Some(&"pull" | &"push")) {
                25
            } else {
                12
            }),
            async {
                let mut bytes = Vec::new();
                child
                    .stdout
                    .take()
                    .context("Missing pipe")?
                    .take(cap as u64 + 1)
                    .read_to_end(&mut bytes)
                    .await?;
                if partial && bytes.len() > cap {
                    return Ok((true, bytes));
                }
                ensure!(bytes.len() <= cap, "Output limit exceeded");
                Ok((child.wait().await?.success(), bytes))
            },
        )
        .await?
    }
}

struct Repo<'a> {
    git: &'a Git,
    cwd: &'a Path,
    base: Option<&'a str>,
}

impl Repo<'_> {
    fn exists(&self) -> bool {
        self.cwd.join(".git").exists()
    }

    async fn optional(&self, args: &[&str]) -> Result<Option<String>> {
        let (ok, bytes) = self
            .git
            .run(self.cwd, args, false, cadre_review_numstat::MAX_INPUT)
            .await?;
        if !ok {
            return Ok(None);
        }
        Ok(Some(String::from_utf8(bytes)?))
    }

    async fn git(&self, args: &[&str]) -> Result<String> {
        self.optional(args).await?.context("Git command failed")
    }

    async fn line(&self, args: &[&str]) -> Result<String> {
        Ok(self
            .git(args)
            .await?
            .trim_end_matches(['\r', '\n'])
            .to_owned())
    }
}

fn project_paths(store: &Store) -> Result<Vec<(String, String, PathBuf)>> {
    let db = store.connection()?;
    let mut stmt = db.prepare(
        "SELECT project_id,title,workspace_root FROM projection_projects
        WHERE archived_at IS NULL AND deleted_at IS NULL ORDER BY project_id",
    )?;
    Ok(stmt
        .query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, PathBuf::from(r.get::<_, String>(2)?)))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

pub(crate) async fn registered(app: &App, path: &str) -> Result<(PathBuf, Option<String>)> {
    resolve_registered(app, path, false).await
}

pub(crate) async fn preview_root(app: &App, path: &str) -> Result<PathBuf> {
    Ok(resolve_registered(app, path, true).await?.0)
}

async fn resolve_registered(
    app: &App,
    path: &str,
    file_preview: bool,
) -> Result<(PathBuf, Option<String>)> {
    let app = app.clone();
    let path = PathBuf::from(path);
    tokio::task::spawn_blocking(move || {
        ensure!(path.is_absolute(), "Expected absolute path");
        let cwd = path.canonicalize()?;
        ensure!(cwd.is_dir(), "Not a directory");
        let managed = if app.store.can_edit() {
            app.store
                .connection()?
                .query_row(
                    "SELECT source, base_ref FROM cadre_git_worktrees WHERE path=?1",
                    [cwd.to_str().context("Not UTF-8")?],
                    |row| {
                        Ok((
                            PathBuf::from(row.get::<_, String>(0)?),
                            row.get::<_, Option<String>>(1)?,
                        ))
                    },
                )
                .optional()?
        } else {
            None
        };
        // An isolated checkout may live inside the Cadre home. A project must never
        // make the server database, credentials, or other worktrees accessible.
        let private = Path::new(required(&app.config, "cwd")?);
        if managed.is_some() {
            ensure!(
                task::managed_path(&cwd, &private.join("worktrees")),
                "Invalid managed checkout"
            );
        }
        let (root, base) = managed.unwrap_or_else(|| (cwd.clone(), None));
        let scratch=private.join("scratch");
        if root.parent()==Some(scratch.as_path()) && app.store.can_edit() {
            let owned:bool=app.store.connection()?.query_row(
                "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_threads t JOIN projection_projects p ON t.project_id=p.project_id
                WHERE p.workspace_root=?1 AND p.deleted_at IS NULL AND p.archived_at IS NULL AND t.deleted_at IS NULL
                AND json_extract(t.payload_json,'$.worktreePath')=?2)",
                [scratch.to_str(),root.to_str()],|row|row.get(0))?;
            if owned {return Ok((cwd,base));}
        }
        // A home-folder project can preview individual files outside the Cadre directory.
        // It must never become a checkout or a root for searches and writes.
        let home_preview = file_preview && cwd == root && private.parent() == Some(root.as_path());
        ensure!((home_preview || !private.starts_with(&root)) && (!root.starts_with(private)
            || root.parent()==Some(scratch.as_path()) || root.parent()==Some(&private.join("projects"))),
            "Project overlaps Cadre home");
        let projects = app.store.projects()?;
        for project in projects["projects"].as_array().context("No projects")? {
            if !project["archivedAt"].is_null() {
                continue;
            }
            let dirs = std::iter::once(&project["workspaceRoot"]).chain(
                project["trackedFolders"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|f| &f["path"]),
            );
            if dirs.filter_map(Value::as_str).any(|p| {
                Path::new(p) == root || Path::new(p).canonicalize().is_ok_and(|d| d == root)
            }) {
                return Ok((cwd, base));
            }
        }
        bail!("Unregistered repository")
    })
    .await?
}
