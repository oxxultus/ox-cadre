//! Explicit client Git actions. Never return command output or remote URLs as diagnostics.
mod commit;
use super::*;
use sha2::{Digest, Sha256};
use uuid::Uuid;

struct Action {
    input: Value,
    events: broadcast::Sender<Arc<Value>>,
    phase: Option<&'static str>,
    created: Option<String>,
    message: &'static str,
}

impl Action {
    fn event(&self, mut event: Value) -> Value {
        for field in ["actionId", "action", "cwd"] {
            event[field] = self.input[field].clone();
        }
        if let Some(branch) = &self.created
            && event["kind"] != "action_finished"
        {
            event["createdBranch"] = json!(branch);
        }
        event
    }

    fn step(&mut self, phase: &'static str, label: &str, failure: &'static str) -> Result<()> {
        self.phase = Some(phase);
        self.message = failure;
        let event = self.event(json!({"kind":"phase_started","phase":phase,"label":label}));
        self.events
            .send(Arc::new(event))
            .map_err(|_| anyhow::anyhow!("Disconnected"))?;
        Ok(())
    }
}

pub(super) fn start(app: &App, cwd: PathBuf, base: Option<String>, input: &Value) -> Result<Reply> {
    let kind = required(input, "action")?;
    let id = required(input, "actionId")?;
    ensure!(
        id.len() <= 512
            && matches!(
                kind,
                "commit" | "push" | "create_pr" | "commit_push" | "commit_push_pr"
            ),
        "Invalid action"
    );
    let commit = matches!(kind, "commit" | "commit_push" | "commit_push_pr");
    let push = kind != "commit";
    let pr = matches!(kind, "create_pr" | "commit_push_pr");
    let feature = input["featureBranch"] == true;
    ensure!(
        !push || app.git.as_ref().is_some_and(|git| git.publish),
        "Remote writes disabled"
    );
    ensure!(
        !pr || app.git.as_ref().is_some_and(|git| git.github.is_some()),
        "GitHub CLI required"
    );
    ensure!(
        input.get("featureBranch").is_none_or(Value::is_boolean) && (!feature || commit),
        "Invalid branch request"
    );
    ensure!(
        commit || input.get("filePaths").is_none() && input.get("commitMessage").is_none(),
        "Invalid commit request"
    );
    for key in ["expectedBranch", "commitMessage", "threadId", "projectId"] {
        if input.get(key).is_some() {
            ensure!(
                required(input, key)?.chars().count() <= 10_000,
                "Invalid field"
            );
        }
    }
    ensure!(
        input
            .as_object()
            .context("Invalid request")?
            .keys()
            .all(|k| matches!(
                k.as_str(),
                "actionId"
                    | "action"
                    | "cwd"
                    | "expectedBranch"
                    | "featureBranch"
                    | "filePaths"
                    | "commitMessage"
                    | "threadId"
                    | "projectId"
            )),
        "Invalid fields"
    );
    commit::paths(input)?;
    let phases: Vec<_> = [
        (feature, "branch"),
        (commit, "commit"),
        (push, "push"),
        (pr, "pr"),
    ]
    .into_iter()
    .filter_map(|(on, phase)| on.then_some(phase))
    .collect();
    let (events, rx) = broadcast::channel(8);
    let mut action = Action {
        input: input.clone(),
        events,
        phase: None,
        created: None,
        message: "Check the repository and currently checked out branch.",
    };
    let started = action.event(json!({"kind":"action_started","phases":phases}));
    let app = app.clone();
    tokio::spawn(async move {
        let git = app.git.as_ref().unwrap();
        let repo = Repo {
            git,
            cwd: &cwd,
            base: base.as_deref(),
        };
        let result = repo.perform(&app, &mut action).await;
        let event = result.unwrap_or_else(|_| {
            action.event(
                json!({"kind":"action_failed","phase":action.phase,"message":action.message}),
            )
        });
        let _ = action.events.send(Arc::new(event));
    });
    Ok((started, Some(rx)))
}

impl Repo<'_> {
    async fn perform(&self, app: &App, action: &mut Action) -> Result<Value> {
        let _lock = self.git.access.write().await;
        ensure!(
            action.events.receiver_count() > 0 && self.exists(),
            "Checkout unavailable"
        );
        let key = required(&action.input, "actionId")?.to_owned();
        let hash = Sha256::digest(serde_json::to_vec(&action.input)?);
        // Reserve before touching Git. A disconnect or crash cannot authorize a second push.
        let prior = {
            let db = app.store.connection()?;
            if db.execute(
                "INSERT OR IGNORE INTO cadre_git_actions(action_id,fingerprint) VALUES(?1,?2)",
                rusqlite::params![key, &hash[..]],
            )? == 0
            {
                action.message = "This action ID is already in use. Check the repository before submitting a new action.";
                Some(db.query_row(
                    "SELECT result FROM cadre_git_actions WHERE action_id=?1 AND fingerprint=?2",
                    rusqlite::params![key, &hash[..]],
                    |r| r.get::<_, String>(0),
                )?)
            } else {
                None
            }
        };
        if let Some(saved) = prior {
            return Ok(serde_json::from_str(&saved)?);
        }
        let outcome = self.execute_action(app, action).await;
        self.git.feeds.invalidate(self.cwd).await;
        let event = match outcome {
            Ok(result) => action.event(json!({"kind":"action_finished","result":result})),
            Err(_) => action.event(
                json!({"kind":"action_failed","phase":action.phase,"message":action.message}),
            ),
        };
        if let Ok(db) = app.store.connection() {
            let _ = db.execute(
                "UPDATE cadre_git_actions SET result=?1 WHERE action_id=?2",
                rusqlite::params![event.to_string(), key],
            );
        }
        Ok(event)
    }

    pub(super) async fn head(&self) -> Result<Option<String>> {
        let sha = self.optional(&["rev-parse", "--verify", "HEAD"]).await?;
        match sha {
            Some(sha) if refs::valid_sha(sha.trim()) => Ok(Some(sha.trim().to_owned())),
            None if self
                .git(&["for-each-ref", "--count=1", "refs/heads"])
                .await?
                .is_empty() =>
            {
                Ok(None)
            }
            _ => bail!("Invalid HEAD"),
        }
    }

    pub(super) async fn confirm(&self, branch: &str, before: Option<&str>) -> Result<()> {
        ensure!(
            self.line(&["symbolic-ref", "HEAD"]).await? == format!("refs/heads/{branch}")
                && self.head().await?.as_deref() == before,
            "Checkout changed"
        );
        Ok(())
    }

    pub(super) async fn destination(&self, branch: &str) -> Result<(String, bool)> {
        let remote = self
            .line(&["remote", "get-url", "--push", "--all", "origin"])
            .await?;
        ensure!(
            !remote.chars().any(char::is_control)
                && (remote.starts_with("https://")
                    || remote.starts_with("ssh://")
                    || remote.starts_with("git@") && remote.contains(':'))
                && remote == self.line(&["remote", "get-url", "--all", "origin"]).await?,
            "Ambiguous push destination"
        );
        let upstream = self
            .line(&[
                "for-each-ref",
                "--format=%(upstream)",
                &format!("refs/heads/{branch}"),
            ])
            .await?;
        ensure!(
            upstream.is_empty() || upstream == format!("refs/remotes/origin/{branch}"),
            "Different upstream"
        );
        Ok((remote, upstream.is_empty()))
    }

    pub(super) async fn push_commit(&self, branch: &str, sha: &str) -> Result<String> {
        self.git(&[
            "push",
            "--porcelain",
            "--no-force",
            "--no-follow-tags",
            "--recurse-submodules=no",
            "origin",
            &format!("{sha}:refs/heads/{branch}"),
        ])
        .await
    }

    async fn push(
        &self,
        action: &mut Action,
        branch: &str,
        sha: &str,
        origin: &str,
    ) -> Result<Value> {
        let (remote, setup) = self.destination(branch).await?;
        ensure!(remote == origin, "Origin changed");
        self.confirm(branch, Some(sha)).await?;
        ensure!(action.events.receiver_count() > 0, "Disconnected");
        let log = self.push_commit(branch, sha).await?;
        let upstream = format!("origin/{branch}");
        if setup {
            action.message =
                "Push completed, but tracking could not be configured. Check the branch upstream.";
            self.git(&[
                "branch",
                &format!("--set-upstream-to=refs/remotes/{upstream}"),
                "--",
                branch,
            ])
            .await?;
        }
        Ok(
            json!({"status":if log.lines().any(|l| l.starts_with("=\t")){"skipped_up_to_date"}else{"pushed"},
            "branch":branch,"upstreamBranch":upstream,"setUpstream":setup}),
        )
    }

    async fn execute_action(&self, app: &App, a: &mut Action) -> Result<Value> {
        let kind = required(&a.input, "action")?.to_owned();
        let commit = kind.starts_with("commit");
        let push = kind != "commit";
        let pr = matches!(kind.as_str(), "create_pr" | "commit_push_pr");
        let feature = a.input["featureBranch"] == true;
        let mut branch = self
            .line(&["symbolic-ref", "HEAD"])
            .await?
            .strip_prefix("refs/heads/")
            .context("No branch")?
            .to_owned();
        self.validate_branch(&branch).await?;
        ensure!(
            a.input
                .get("expectedBranch")
                .is_none_or(|expected| expected == &branch),
            "Branch changed"
        );
        let mut head = self.head().await?;
        let mut result = json!({"action":kind,"branch":{"status":"skipped_not_requested"},
            "commit":{"status":"skipped_not_requested"},"push":{"status":"skipped_not_requested"},"pr":{"status":"skipped_not_requested"}});
        // Configured hook commands can run even with core.hooksPath disabled on recent Git.
        ensure!(
            !self
                .git(&["config", "--name-only", "--list", "--includes"])
                .await?
                .lines()
                .any(|key| key.starts_with("hook.") && key.ends_with(".command")),
            "Configured hooks are not supported"
        );
        let target = if feature {
            let slug = a.input["commitMessage"]
                .as_str()
                .unwrap_or("change")
                .split_whitespace()
                .take(6)
                .map(|s| {
                    s.chars()
                        .filter(|c| c.is_alphanumeric())
                        .collect::<String>()
                })
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("-")
                .to_lowercase();
            format!(
                "cadre/{}-{}",
                slug.chars().take(40).collect::<String>(),
                &Uuid::new_v4().simple().to_string()[..8]
            )
        } else {
            branch.clone()
        };
        let remote = if push {
            a.message =
                "Use a single HTTPS or SSH origin with a matching push URL and upstream branch.";
            Some(self.destination(&target).await?.0)
        } else {
            None
        };
        let github = if pr {
            a.message =
                "Check GitHub CLI access and choose a branch other than the default branch.";
            Some(self.pr_target(&target).await?)
        } else {
            None
        };
        if feature {
            a.step(
                "branch",
                "Creating branch…",
                "Could not create the feature branch.",
            )?;
            ensure!(head.is_some(), "No starting commit");
            self.ensure_idle(app)?;
            self.confirm(&branch, head.as_deref()).await?;
            self.git(&["switch", "--no-track", "-c", &target]).await?;
            branch = target;
            a.created = Some(branch.clone());
            result["branch"] = json!({"status":"created","name":branch});
        }
        if commit {
            a.step("commit","Committing…","Commit refused. Check selected files, conflicts, and repository-local user.name and user.email.")?;
            self.confirm(&branch, head.as_deref()).await?;
            result["commit"] = self.commit(a, &branch, head.as_deref()).await?;
            if let Some(sha) = result["commit"]["commitSha"].as_str() {
                head = Some(sha.to_owned());
            }
        }
        if let Some(remote) = remote {
            a.step("push","Pushing…","Push failed or its result is unknown. Local commits are preserved. Check origin before retrying.")?;
            let sha = head.as_deref().context("No commit")?;
            result["push"] = self.push(a, &branch, sha, &remote).await?;
            self.git.pull_requests.lock().await.remove(self.cwd);
            if let Some((repo, base)) = github {
                a.step(
                    "pr",
                    "Preparing PR…",
                    "Branch pushed. Check GitHub for an existing pull request before retrying.",
                )?;
                self.confirm(&branch, Some(sha)).await?;
                ensure!(
                    self.destination(&branch).await?.0 == remote,
                    "Origin changed"
                );
                let opened = self.open_pr(&repo, &base, &branch, sha).await?;
                if let Some(thread) = a.input["threadId"].as_str() {
                    let _ = self.link_pr(&app.store, thread, &repo, &opened);
                }
                result["pr"] = opened;
            }
        }
        let title = if result["pr"]["status"] == "created" {
            "Pull request created"
        } else if pr {
            "Pull request already open"
        } else if result["push"]["status"] == "pushed" {
            "Branch pushed"
        } else if push {
            "Branch up to date"
        } else if result["commit"]["status"] == "created" {
            "Commit created"
        } else {
            "No changes to commit"
        };
        let cta = if pr {
            json!({"kind":"open_pr","label":"Open PR","url":result["pr"]["url"]})
        } else {
            json!({"kind":"none"})
        };
        result["toast"] = json!({"title":title,"cta":cta});
        Ok(result)
    }
}
