use super::*;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use uuid::Uuid;

struct Refs {
    current: Option<String>,
    head: Option<String>,
    default: Option<String>,
    primary: Option<String>,
    upstream: Option<String>,
    digest: String,
    entries: Vec<Value>,
}

pub(super) fn valid_sha(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn safe_ref(value: &str) -> Result<()> {
    ensure!(
        !value.is_empty()
            && !value.starts_with('-')
            && value.len() <= 4096
            && !value.contains([':', '~', '^', '\\', '?', '*', '[', ' ', '\0'])
            && !value.contains("..")
            && !value.contains("@{")
            && !value.chars().any(char::is_control),
        "Invalid Git reference"
    );
    Ok(())
}

impl Repo<'_> {
    pub(super) async fn resolve(&self, name: &str) -> Result<String> {
        safe_ref(name)?;
        let oid = self
            .line(&[
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{name}^{{commit}}"),
            ])
            .await?;
        ensure!(valid_sha(&oid), "Invalid commit");
        Ok(oid)
    }

    pub(super) async fn branch(&self) -> Result<Value> {
        if !self.exists() {
            return Ok(json!({"isRepo":false,"refName":null}));
        }
        let name = self
            .optional(&["symbolic-ref", "--quiet", "--short", "HEAD"])
            .await?;
        Ok(json!({"isRepo":true,"refName":name.as_deref().map(str::trim_end)}))
    }

    async fn refs(&self) -> Result<Refs> {
        let (branch,remotes,raw) = tokio::try_join!(self.branch(),self.git(&["remote"]),
            self.git(&["for-each-ref","--format=%(refname)%00%(objectname)%00%(upstream)%00%(worktreepath)%00%(symref)%00",
                "refs/heads","refs/remotes"]))?;
        let current = branch["refName"].as_str().map(str::to_owned);
        let mut remotes: Vec<_> = remotes.lines().filter(|s| !s.is_empty()).collect();
        let primary = remotes
            .iter()
            .find(|r| **r == "origin")
            .or(remotes.first())
            .map(|s| s.to_string());
        remotes.sort_by_key(|s| std::cmp::Reverse(s.len()));
        let mut entries = Vec::new();
        let mut head = None;
        let mut default = None;
        let mut upstream = None;
        for record in raw.split_terminator("\0\n") {
            let parts: Vec<_> = record.split('\0').collect();
            let [full, oid, tracking, path, sym] = parts.as_slice() else {
                bail!("Invalid ref record")
            };
            if !sym.is_empty() {
                if let Some(remote) = &primary
                    && *full == format!("refs/remotes/{remote}/HEAD")
                {
                    default = sym.strip_prefix("refs/remotes/").map(str::to_owned);
                }
                continue;
            }
            let remote = full.strip_prefix("refs/remotes/");
            let name = remote
                .or_else(|| full.strip_prefix("refs/heads/"))
                .context("Invalid ref")?;
            let active = remote.is_none() && current.as_deref() == Some(name);
            if active {
                head = Some(oid.to_string());
                if !tracking.is_empty() {
                    upstream = Some(tracking.to_string());
                }
            }
            let mut row = json!({"name":name,"current":active,"isDefault":false,
                "worktreePath":(!path.is_empty()).then_some(path),"isRemote":remote.is_some()});
            if !tracking.is_empty() {
                row["upstreamRef"] = json!(tracking);
            }
            if remote.is_some()
                && let Some(r) = remotes.iter().find(|r| name.starts_with(&format!("{r}/")))
            {
                row["remoteName"] = json!(r);
            }
            entries.push(row);
        }
        if current.is_none() {
            head = self.resolve("HEAD").await.ok();
        }
        if let Some(name) = &current
            && head.is_none()
        {
            entries.push(json!({"name":name,"current":true,"isRemote":false,"isDefault":false,"worktreePath":self.cwd}));
        }
        if default.is_none() {
            for name in ["main", "master", "trunk"] {
                let remote = primary.as_ref().map(|p| format!("{p}/{name}"));
                if let Some(remote) = remote
                    && entries
                        .iter()
                        .any(|e| e["name"] == remote && e["isRemote"] == true)
                {
                    default = Some(remote);
                    break;
                }
                if entries
                    .iter()
                    .any(|e| e["name"] == name && e["isRemote"] == false)
                {
                    default = Some(name.into());
                    break;
                }
            }
        }
        for row in &mut entries {
            let is_default = default.as_deref().is_some_and(|d| {
                row["name"] == d
                    || row["isRemote"] == false
                        && primary
                            .as_ref()
                            .and_then(|p| d.strip_prefix(&format!("{p}/")))
                            .is_some_and(|r| row["name"] == r)
            });
            row["isDefault"] = json!(is_default);
        }
        entries.sort_by_key(|row| {
            (
                row["isRemote"] == true,
                row["current"] != true,
                row["isDefault"] != true,
            )
        });
        let digest = format!("{:x}", Sha256::digest(raw.as_bytes()));
        Ok(Refs {
            current,
            head,
            default,
            primary,
            upstream,
            digest,
            entries,
        })
    }

    pub(super) async fn list_refs(&self, input: &Value) -> Result<Value> {
        if !self.exists() {
            return Ok(
                json!({"isRepo":false,"refs":[],"isAtRepositoryRoot":false,"totalCount":0,
                "hasPrimaryRemote":false,"nextCursor":null}),
            );
        }
        let refs = self.refs().await?;
        let kind = input["refKind"].as_str().unwrap_or("all");
        let query = input["query"].as_str().unwrap_or("").to_lowercase();
        let cursor = input["cursor"].as_u64().unwrap_or(0) as usize;
        let limit = input["limit"].as_u64().unwrap_or(100).clamp(1, 200) as usize;
        let locals = refs
            .entries
            .iter()
            .filter(|r| r["isRemote"] == false)
            .filter_map(|r| r["name"].as_str())
            .collect::<HashSet<_>>();
        let filtered: Vec<_> = refs
            .entries
            .iter()
            .filter(|row| {
                let name = row["name"].as_str().unwrap();
                if !name.to_lowercase().contains(&query) {
                    return false;
                }
                if row["isRemote"] == false {
                    return kind != "remote";
                }
                if kind == "local" {
                    return false;
                }
                let short = row["remoteName"]
                    .as_str()
                    .and_then(|r| name.strip_prefix(&format!("{r}/")));
                input["includeMatchingRemoteRefs"] == true
                    || kind == "remote"
                    || !short.is_some_and(|s| locals.contains(s))
            })
            .collect();
        let count = filtered.len();
        let page = filtered
            .into_iter()
            .skip(cursor)
            .take(limit)
            .collect::<Vec<_>>();
        Ok(
            json!({"refs":page,"isRepo":true,"isAtRepositoryRoot":true,"hasPrimaryRemote":refs.primary.is_some(),
            "nextCursor":(cursor.saturating_add(limit)<count).then(||cursor+limit),"totalCount":count}),
        )
    }

    pub(super) async fn base(&self, requested: Option<&str>) -> Result<Option<String>> {
        if let Some(name) = requested.or(self.base) {
            safe_ref(name)?;
            return Ok(Some(name.into()));
        }
        Ok(self.refs().await?.default)
    }

    pub(super) async fn status(&self, omit: bool) -> Result<Value> {
        if !self.exists() {
            return Ok(
                json!({"isRepo":false,"hasPrimaryRemote":false,"isDefaultRef":false,"refName":null,
                "hasWorkingTreeChanges":false,"workingTree":{"files":[],"insertions":0,"deletions":0,"fileCount":0},
                "hasUpstream":false,"aheadCount":0,"behindCount":0,"pr":null}),
            );
        }
        let refs = self.refs().await?;
        let (ahead, behind) = if let Some(upstream) = &refs.upstream
            && let Some(counts) = self
                .optional(&[
                    "rev-list",
                    "--left-right",
                    "--count",
                    &format!("HEAD...{upstream}"),
                    "--",
                ])
                .await?
        {
            let (a, b) = counts
                .trim()
                .split_once('\t')
                .context("Invalid upstream counts")?;
            (a.parse::<u64>()?, b.parse::<u64>()?)
        } else {
            (0, 0)
        };
        let head = self.tree_or_empty(refs.head.as_deref()).await?;
        let mut working = self.stats(&head, None, false, true).await?;
        self.fingerprints(&mut working, &head, None).await?;
        let (added, deleted) = review::totals(&working);
        let files: Vec<_> = if omit {
            Vec::new()
        } else {
            working.iter().map(|f|json!({"path":f["path"],"insertions":f["additions"],"deletions":f["deletions"]})).collect()
        };
        let is_default = refs
            .entries
            .iter()
            .any(|e| e["current"] == true && e["isDefault"] == true);
        let mut status = json!({"isRepo":true,"hasPrimaryRemote":refs.primary.is_some(),"isDefaultRef":is_default,
            "refName":refs.current,"hasWorkingTreeChanges":!working.is_empty(),
            "workingTree":{"rootPath":self.cwd,"files":files,"fileCount":working.len(),"filesOmitted":omit,
            "filesDigest":format!("{:x}",Sha256::digest(serde_json::to_vec(&working)?)),
            "insertions":added,"deletions":deleted},"hasUpstream":refs.upstream.is_some(),
            "aheadCount":ahead,"behindCount":behind,"pr":null,"refsDigest":refs.digest});
        if let Some(branch) = &refs.current {
            status["pr"] = self.cached_pr(branch).await;
        }
        status["refsRevision"] = json!(u64::from_str_radix(&refs.digest[..12], 16)?);
        if let Some(sha) = &refs.head {
            status["headSha"] = json!(sha);
        }
        if let Some(base) = self.base.or(refs.default.as_deref())
            && refs.head.is_some()
            && let Some(common) = self.merge_base(base).await?
        {
            let (a, d) = if common == head {
                (added, deleted)
            } else {
                let (tracked, removed) =
                    review::totals(&self.stats(&common, None, false, false).await?);
                let new_lines = working
                    .iter()
                    .filter(|f| f["untracked"] == true)
                    .filter_map(|f| f["additions"].as_u64())
                    .sum::<u64>();
                (tracked + new_lines, removed)
            };
            status["branchChanges"] = json!({"baseRef":base,"insertions":a,"deletions":d});
        }
        Ok(status)
    }

    async fn switch(&self, name: &str) -> Result<String> {
        let refs = self.refs().await?;
        let target = refs
            .entries
            .iter()
            .find(|r| r["name"] == name)
            .context("Unknown branch")?;
        let local = if target["isRemote"] == true {
            let upstream = format!("refs/remotes/{name}");
            if let Some(tracking) = refs
                .entries
                .iter()
                .find(|r| r["upstreamRef"] == upstream && r["isRemote"] == false)
            {
                required(tracking, "name")?
            } else {
                let remote = required(target, "remoteName")?;
                let short = name
                    .strip_prefix(&format!("{remote}/"))
                    .context("Unknown remote")?;
                self.validate_branch(short).await?;
                self.git(&[
                    "switch",
                    "--no-overwrite-ignore",
                    "--track",
                    "-c",
                    short,
                    "--",
                    &upstream,
                ])
                .await?;
                return Ok(short.to_owned());
            }
        } else {
            name
        };
        self.validate_branch(local).await?;
        self.git(&["switch", "--no-overwrite-ignore", "--no-guess", "--", local])
            .await?;
        Ok(local.to_owned())
    }

    pub(super) async fn validate_branch(&self, name: &str) -> Result<()> {
        safe_ref(name)?;
        ensure!(name != "HEAD", "Invalid branch");
        self.git(&["check-ref-format", "--branch", name]).await?;
        Ok(())
    }

    pub(super) fn ensure_idle(&self, app: &App) -> Result<()> {
        let db = app.store.connection()?;
        let mut query = db.prepare(
            "SELECT DISTINCT COALESCE(json_extract(t.payload_json,'$.worktreePath'),p.workspace_root)
            FROM (SELECT thread_id FROM cadre_acp_active UNION SELECT thread_id FROM cadre_checkpoint_pending) a
            JOIN orchestration_v2_projection_threads t ON t.thread_id=a.thread_id
            JOIN projection_projects p ON p.project_id=t.project_id",
        )?;
        for row in query.query_map([], |row| row.get::<_, String>(0))? {
            ensure!(
                !Path::new(&row?).canonicalize()?.starts_with(self.cwd),
                "Agent is using this checkout"
            );
        }
        Ok(())
    }

    pub(super) async fn mutate(&self, app: &App, method: &str, input: &Value) -> Result<Value> {
        if method == "vcs.init" {
            ensure!(
                !self.exists() && input.get("kind").is_none_or(|k| k == "git"),
                "Already initialized or unsupported"
            );
            self.git(&["init", "--initial-branch=main", "--template="])
                .await?;
            return Ok(Value::Null);
        }
        ensure!(self.exists(), "Missing checkout");
        if method == "vcs.switchRef" || input["switchRef"] == true || method == "vcs.pull" {
            self.ensure_idle(app)?;
        }
        if method == "vcs.removeWorktree" {
            ensure!(input["force"] != true, "Forced deletion disabled");
            let path = Path::new(required(input, "path")?);
            let target = path.canonicalize()?;
            ensure!(
                path.is_absolute()
                    && target.parent() == Some(&self.git.worktrees)
                    && target != self.cwd
                    && target
                        .file_name()
                        .and_then(|s| s.to_str())
                        .is_some_and(|s| Uuid::parse_str(s).is_ok()),
                "Unmanaged path"
            );
            let target_str = target.to_str().context("Invalid path")?;
            let source = self.cwd.to_str().context("Invalid root")?;
            ensure!(
                app.store.connection()?.query_row(
                    "SELECT EXISTS(SELECT 1 FROM cadre_git_worktrees WHERE path=?1 AND source=?2)",
                    [target_str, source],
                    |r| r.get::<_, bool>(0)
                )?,
                "Not owned by this repository"
            );
            let _claim = super::task::reserve(app, target_str)?;
            let other = Repo {
                base: None,
                git: self.git,
                cwd: &target,
            };
            ensure!(
                other.branch().await?["refName"].is_string()
                    && other
                        .git(&[
                            "status",
                            "--porcelain=v1",
                            "-z",
                            "--untracked-files=normal",
                            "--ignored=matching",
                            "--ignore-submodules=none"
                        ])
                        .await?
                        .is_empty(),
                "Worktree detached or contains changes"
            );
            self.git(&["worktree", "remove", "--", target_str]).await?;
            app.store.connection()?.execute(
                "DELETE FROM cadre_git_worktrees WHERE path=?1",
                [target_str],
            )?;
            return Ok(Value::Null);
        }
        if method == "vcs.pull" {
            let before = self.refs().await?;
            let name = before.current.context("Detached HEAD")?;
            let upstream = before.upstream.context("No upstream")?;
            self.git(&[
                "pull",
                "--ff-only",
                "--no-rebase",
                "--no-autostash",
                "--no-recurse-submodules",
            ])
            .await?;
            let changed = before.head.as_deref() != Some(self.resolve("HEAD").await?.as_str());
            return Ok(
                json!({"status":if changed {"pulled"}else{"skipped_up_to_date"},
                "refName":name,"upstreamRef":upstream.strip_prefix("refs/remotes/").unwrap_or(&upstream)}),
            );
        }
        let name = required(input, "refName")?;
        if method == "vcs.createWorktree" {
            ensure!(
                input.get("path").is_some_and(Value::is_null)
                    && self.git.worktrees.canonicalize()? == self.git.worktrees,
                "Only managed worktrees are supported"
            );
            let target = self.git.worktrees.join(Uuid::new_v4().to_string());
            let path = target.to_str().context("Invalid path")?;
            let source = self.cwd.to_str().context("Invalid source")?;
            ensure!(
                !self.cwd.starts_with(&self.git.worktrees),
                "Nested worktrees are unsupported"
            );
            let base = input["baseRefName"].as_str();
            if let Some(base) = base {
                self.resolve(base).await?;
            }
            ensure!(
                input.get("newRefName").is_none_or(Value::is_string),
                "Invalid new branch"
            );
            let branch = if let Some(new) = input["newRefName"].as_str() {
                self.validate_branch(new).await?;
                let start = self.resolve(name).await?;
                self.git(&["worktree", "add", "-b", new, "--", path, &start])
                    .await?;
                new
            } else {
                self.validate_branch(name).await?;
                self.resolve(&format!("refs/heads/{name}")).await?;
                self.git(&["worktree", "add", "--", path, name]).await?;
                name
            };
            app.store.connection()?.execute(
                "INSERT INTO cadre_git_worktrees(path,source,base_ref) VALUES(?1,?2,?3)",
                rusqlite::params![path, source, base],
            )?;
            return Ok(json!({"worktree":{"path":path,"refName":branch}}));
        }
        self.validate_branch(name).await?;
        match method {
            "vcs.createRef" if input["switchRef"] == true => {
                self.git(&["switch", "--no-overwrite-ignore", "--no-guess", "-c", name])
                    .await?
            }
            "vcs.createRef" => self.git(&["branch", "--", name]).await?,
            "vcs.switchRef" => return Ok(json!({"refName":self.switch(name).await?})),
            _ => bail!("Unsupported Git write"),
        };
        Ok(json!({"refName":name}))
    }
}
