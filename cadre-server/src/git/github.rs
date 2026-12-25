//! GitHub.com adapter. Derive the repository from origin, never from a client's URL.
pub(crate) mod agent;
mod extra;
mod guide;
pub(crate) mod issues;
mod kind;
mod read;
pub(super) mod reviews;
mod sync;
use super::*;
use std::{collections::HashMap, time::Instant};
use tokio::io::AsyncWriteExt;

pub(super) type Cache = tokio::sync::Mutex<HashMap<PathBuf, (Instant, String, Value)>>;

type Project = (String, String, PathBuf);
pub(crate) mod watch;
const FIELDS: &str = "number,title,url,state,author,baseRefName,headRefName,headRefOid,isDraft,createdAt,updatedAt,closedAt,mergedAt,additions,deletions,changedFiles,labels,mergeable,reviewRequests";

pub(super) fn repository(remote: &str) -> Result<String> {
    let path = remote
        .strip_prefix("git@github.com:")
        .or_else(|| remote.strip_prefix("https://github.com/"))
        .or_else(|| remote.strip_prefix("ssh://git@github.com/"))
        .context("Not GitHub.com")?;
    let path = path.trim_end_matches('/').trim_end_matches(".git");
    ensure!(
        path.split('/').count() == 2
            && path.split('/').all(|p| !matches!(p, "" | "." | "..")
                && p.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))),
        "Invalid repository"
    );
    Ok(path.to_owned())
}

fn number(reference: &str, repo: &str) -> Result<u64> {
    let prefix = format!("https://github.com/{repo}/pull/");
    let n = reference
        .strip_prefix(&prefix)
        .or_else(|| reference.strip_prefix('#'))
        .unwrap_or(reference)
        .trim_end_matches('/')
        .parse::<u64>()?;
    ensure!(n > 0, "Invalid PR number");
    Ok(n)
}

fn summary(data: &Value, repo: &str) -> Result<Value> {
    let state = required(data, "state")?.to_ascii_lowercase();
    ensure!(
        matches!(state.as_str(), "open" | "merged" | "closed"),
        "Unknown PR state"
    );
    let url = required(data, "url")?;
    let n = number(url, repo)?;
    ensure!(
        data["number"] == n && url.starts_with("https://github.com/"),
        "PR mismatch"
    );
    let title = data["title"]
        .as_str()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .context("Missing title")?;
    Ok(json!({"number":n,"title":title,"url":url,"state":state,
        "baseBranch":required(data,"baseRefName")?,"headBranch":required(data,"headRefName")?}))
}

fn entry(data: &Value, repo: &str, id: &str, title: &str, viewer: &str) -> Result<Value> {
    let mut row = summary(data, repo)?;
    let author = data["author"]["login"]
        .as_str()
        .map(|login| json!({"login":login,"name":data["author"]["name"],"avatarUrl":null}));
    let labels = data["labels"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|v| json!({"name":v["name"],"color":v["color"]}))
        .collect::<Vec<_>>();
    let requested = data["reviewRequests"]
        .as_array()
        .is_some_and(|values| values.iter().any(|r| r["login"] == viewer));
    let mergeable = match data["mergeable"].as_str() {
        Some("MERGEABLE") => "mergeable",
        Some("CONFLICTING") => "conflicting",
        _ => "unknown",
    };
    let fields = json!({"provider":"github","host":"github.com","projectId":id,"projectTitle":title,"repository":repo,
        "author":author,"isDraft":data["isDraft"],"mergeability":mergeable,
        "additions":data["additions"],"deletions":data["deletions"],"createdAt":data["createdAt"],
        "updatedAt":data["updatedAt"],"labels":labels,"viewerReviewRequested":requested});
    row.as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    Ok(row)
}

impl Repo<'_> {
    async fn github_repo(&self) -> Result<String> {
        ensure!(self.exists(), "Not Git");
        repository(&self.line(&["remote", "get-url", "origin"]).await?)
    }

    pub(super) async fn gh(&self, args: &[&str]) -> Result<Value> {
        let (success, bytes) = self.git.run(self.cwd, args, true, 4 * 1024 * 1024).await?;
        ensure!(success, "GitHub unavailable");
        Ok(serde_json::from_slice(&bytes)?)
    }

    async fn view(&self, repo: &str, n: u64) -> Result<Value> {
        let data = self
            .gh(&[
                "pr",
                "view",
                &n.to_string(),
                "--repo",
                &format!("github.com/{repo}"),
                "--json",
                FIELDS,
            ])
            .await?;
        ensure!(data["number"] == n, "PR mismatch");
        Ok(data)
    }

    // File watcher events reuse the last result for this checkout and branch.
    // The periodic sync and explicit remote refreshes can contact GitHub.
    pub(super) async fn refresh_pr(&self, status: &mut Value) {
        let Some(branch) = status["refName"].as_str().map(str::to_owned) else {
            return;
        };
        let Ok(name) = self.github_repo().await else {
            return;
        };
        let result = self
            .gh(&[
                "pr",
                "list",
                "--repo",
                &format!("github.com/{name}"),
                "--state",
                "open",
                "--head",
                &branch,
                "--limit",
                "1",
                "--json",
                FIELDS,
            ])
            .await;
        let Ok(data) = result else { return };
        let pr = if let Some(item) = data.as_array().and_then(|rows| rows.first()) {
            let Ok(pr) = summary(item, &name) else { return };
            if pr["headBranch"] != branch {
                return;
            }
            json!({"number":pr["number"],"title":pr["title"],"url":pr["url"],"state":pr["state"],
                "baseRef":pr["baseBranch"],"headRef":pr["headBranch"],"isDraft":item["isDraft"],"updatedAt":item["updatedAt"]})
        } else {
            Value::Null
        };
        let mut cache = self.git.pull_requests.lock().await;
        if cache.len() >= 128 {
            cache.clear();
        }
        cache.insert(self.cwd.to_owned(), (Instant::now(), branch, pr.clone()));
        status["pr"] = pr;
    }

    pub(super) async fn cached_pr(&self, branch: &str) -> Value {
        if let Some((time, key, pr)) = self.git.pull_requests.lock().await.get(self.cwd)
            && key == branch
            && time.elapsed() < Duration::from_secs(120)
        {
            return pr.clone();
        }
        Value::Null
    }

    pub(super) async fn prepare_pr(&self, app: &App, input: &Value) -> Result<Value> {
        let name = self.github_repo().await?;
        let n = number(required(input, "reference")?, &name)?;
        let data = self.view(&name, n).await?;
        let pr = summary(&data, &name)?;
        let oid = required(&data, "headRefOid")?;
        ensure!(refs::valid_sha(oid), "Invalid PR head");
        let local = match required(input, "mode")? {
            "local" => true,
            "worktree" => false,
            _ => bail!("Unknown checkout mode"),
        };
        if local {
            self.ensure_idle(app)?;
            ensure!(
                self.git(&[
                    "status",
                    "--porcelain=v1",
                    "--untracked-files=normal",
                    "--ignore-submodules=none"
                ])
                .await?
                .is_empty(),
                "Working tree is dirty"
            );
        }
        if self.resolve(oid).await.is_err() {
            ensure!(
                self.line(&["remote", "get-url", "--all", "origin"]).await?
                    == self.line(&["remote", "get-url", "origin"]).await?,
                "Ambiguous origin"
            );
            self.git(&[
                "fetch",
                "--no-tags",
                "--no-recurse-submodules",
                "--no-write-fetch-head",
                "origin",
                &format!("refs/pull/{n}/head"),
            ])
            .await?;
        }
        ensure!(self.resolve(oid).await? == oid, "PR head changed");
        let branch = format!("cadre/pr-{n}-{}", &oid[..12]);
        let folder = if local {
            let head = format!("refs/heads/{branch}");
            if self.resolve(&head).await.is_ok() {
                ensure!(
                    self.resolve(&head).await? == oid,
                    "PR branch contains local commits"
                );
                self.git(&[
                    "switch",
                    "--no-overwrite-ignore",
                    "--no-guess",
                    "--",
                    &branch,
                ])
                .await?;
            } else {
                self.git(&[
                    "switch",
                    "--no-overwrite-ignore",
                    "--no-guess",
                    "-c",
                    &branch,
                    "--",
                    oid,
                ])
                .await?;
            }
            Value::Null
        } else {
            // Each checkout gets its own branch, so a second thread never resets the first.
            let isolated = format!(
                "{branch}-{}",
                &uuid::Uuid::new_v4().simple().to_string()[..8]
            );
            let created = self
                .mutate(
                    app,
                    "vcs.createWorktree",
                    &json!({"refName":oid,"newRefName":isolated,"path":null}),
                )
                .await?;
            return Ok(
                json!({"pullRequest":pr,"branch":isolated,"worktreePath":created["worktree"]["path"],"isOnPullRequestHead":true}),
            );
        };
        Ok(
            json!({"pullRequest":pr,"branch":branch,"worktreePath":folder,"isOnPullRequestHead":true}),
        )
    }

    pub(super) async fn resolve_pr(&self, input: &Value) -> Result<Value> {
        let repo = self.github_repo().await?;
        let n = number(required(input, "reference")?, &repo)?;
        let pr = summary(&self.view(&repo, n).await?, &repo)?;
        Ok(json!({"pullRequest":pr}))
    }
}

pub(super) async fn request(
    app: &App,
    git: &Git,
    method: &str,
    input: &Value,
    writable: bool,
) -> Result<Value> {
    let report = input;
    let input = if method == "pullRequests.reportState" {
        &input["reference"]
    } else {
        input
    };
    ensure!(
        git.github.is_some() && input.get("host").is_none_or(|h| h == "github.com"),
        "Unsupported GitHub account"
    );
    let server = app.clone();
    let mut projects = tokio::task::spawn_blocking(move || project_paths(&server.store)).await??;
    projects.retain(|(id, _, _)| {
        input.get("projectId").is_none_or(|v| v == id)
            && input["projectIds"]
                .as_array()
                .is_none_or(|ids| ids.iter().any(|v| v == id))
    });
    if method == "pullRequests.reportState" {
        return extra::report(app, git, &projects, report).await;
    }
    if method == "pullRequests.filterOptions" {
        return extra::filters(git, &projects, input).await;
    }
    if method != "pullRequests.list" {
        return read::request(app, git, &projects, method, input, writable).await;
    }
    let state = required(input, "state")?;
    ensure!(
        matches!(state, "open" | "closed" | "all" | "merged"),
        "Unknown PR state"
    );
    let limit = input["limit"].as_u64().unwrap_or(30).clamp(1, 500) as usize;
    let mut search = input["query"].as_str().unwrap_or("").to_owned();
    match input["involvement"].as_str().unwrap_or("all") {
        "authored" => search.push_str(" author:@me"),
        "reviewing" => search.push_str(" review-requested:@me"),
        "all" => {}
        _ => bail!("Unknown involvement"),
    }
    if let Some(filters) = input["filters"].as_object() {
        for (key, value) in filters {
            let qualifier = match (key.as_str(), value.as_str()) {
                ("draft", Some("only")) => "draft:true".to_owned(),
                ("draft", Some("hide")) => "draft:false".to_owned(),
                ("review", Some(v)) => format!("review:{v}"),
                ("checks", Some("passing")) => "status:success".to_owned(),
                ("checks", Some("failing")) => "status:failure".to_owned(),
                ("author", Some(v)) => format!("author:{v}"),
                _ => bail!("Unsupported filter"),
            };
            search.push(' ');
            search.push_str(&qualifier);
        }
    }
    let mut entries = vec![];
    let mut ids = vec![];
    let mut errors = vec![];
    let mut viewer = String::new();
    let mut cursors = json!({});
    for (id, title, cwd) in projects {
        let repo = Repo {
            git,
            cwd: &cwd,
            base: None,
        };
        let Ok(name) = repo.github_repo().await else {
            continue;
        };
        ids.push(id.clone());
        let offset = input["cursors"][&id]
            .as_str()
            .unwrap_or("0")
            .parse::<usize>()?;
        ensure!(offset <= 10_000, "Invalid page");
        let slug = format!("github.com/{name}");
        let count = (offset + limit + 1).to_string();
        let mut args = vec![
            "pr", "list", "--repo", &slug, "--state", state, "--limit", &count, "--json", FIELDS,
        ];
        if !search.trim().is_empty() {
            args.extend(["--search", search.trim()]);
        }
        let result = async {
            if viewer.is_empty() {
                let user = repo
                    .gh(&["api", "--hostname", "github.com", "user"])
                    .await?;
                viewer = required(&user, "login")?.to_owned();
            }
            let response = repo.gh(&args).await?;
            let rows = response.as_array().context("Invalid listing")?;
            let page = rows
                .iter()
                .skip(offset)
                .take(limit)
                .map(|item| entry(item, &name, &id, &title, &viewer))
                .collect::<Result<Vec<_>>>()?;
            if rows.len() > offset + limit {
                cursors[&id] = json!((offset + limit).to_string());
            }
            Ok::<_, anyhow::Error>(page)
        }
        .await;
        match result{
            Ok(page)=>entries.extend(page),
            Err(_)=>errors.push(json!({"projectId":id,"projectTitle":title,"message":"GitHub pull requests unavailable."}))
        }
    }
    entries.sort_by(|a, b| b["updatedAt"].as_str().cmp(&a["updatedAt"].as_str()));
    let providers = if ids.is_empty() {
        json!([])
    } else {
        json!([{"kind":"github","host":"github.com","configured":!viewer.is_empty(),
        "projectCount":ids.len(),"projectIds":ids,"searchesOnHost":true,"detail":null}])
    };
    let viewers = if viewer.is_empty() {
        json!({})
    } else {
        json!({"github.com":viewer})
    };
    Ok(
        json!({"entries":entries,"viewers":viewers,"providers":providers,"errors":errors,
        "truncated":!cursors.as_object().unwrap().is_empty(),"nextCursors":cursors}),
    )
}

impl Repo<'_> {
    pub(super) async fn pr_target(&self, head: &str) -> Result<(String, String)> {
        let name = self.github_repo().await?;
        let info = self
            .gh(&[
                "repo",
                "view",
                &format!("github.com/{name}"),
                "--json",
                "defaultBranchRef",
            ])
            .await?;
        let base = required(&info["defaultBranchRef"], "name")?;
        self.validate_branch(base).await?;
        ensure!(base != head, "Cannot open a PR against the current branch");
        Ok((name, base.to_owned()))
    }

    pub(super) async fn open_pr(
        &self,
        name: &str,
        base: &str,
        head: &str,
        sha: &str,
    ) -> Result<Value> {
        let repo = format!("github.com/{name}");
        let prs=self.gh(&["pr","list","--repo",&repo,"--state","open","--head",head,"--json",
            "number,title,url,state,baseRefName,headRefName,isCrossRepository,isDraft,updatedAt"]).await?;
        let mut existing = None;
        for row in prs.as_array().context("Invalid PR list")? {
            if row["isCrossRepository"] == true {
                continue;
            }
            let pr = summary(row, name)?;
            ensure!(
                row["isCrossRepository"] == false
                    && pr["state"] == "open"
                    && pr["headBranch"] == head,
                "Wrong PR head"
            );
            ensure!(existing.is_none(), "Ambiguous PR head");
            existing = Some((pr, row));
        }
        let (result, draft, updated) = if let Some((mut pr, row)) = existing {
            pr["status"] = json!("opened_existing");
            (pr, row["isDraft"] == true, row["updatedAt"].clone())
        } else {
            let title = self.line(&["log", "-1", "--format=%s", sha]).await?;
            let title = title.trim().chars().take(240).collect::<String>();
            ensure!(!title.is_empty(), "Missing title");
            self.confirm(head, Some(sha)).await?;
            let (ok, bytes) = self
                .git
                .run(
                    self.cwd,
                    &[
                        "pr",
                        "create",
                        "--repo",
                        &repo,
                        "--base",
                        base,
                        "--head",
                        head,
                        &format!("--title={title}"),
                        "--body",
                        "",
                    ],
                    true,
                    16384,
                )
                .await?;
            ensure!(ok, "Cannot open PR");
            let output = String::from_utf8(bytes)?;
            let url = output.trim();
            let n = number(url, name)?;
            ensure!(
                url == format!("https://github.com/{name}/pull/{n}"),
                "Unexpected PR URL"
            );
            (
                json!({"status":"created","number":n,"url":url,"baseBranch":base,"headBranch":head,"title":title}),
                false,
                json!(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
            )
        };
        let status = json!({"number":result["number"],"title":result["title"],"url":result["url"],"state":"open",
            "baseRef":result["baseBranch"],"headRef":head,"isDraft":draft,"updatedAt":updated});
        let mut cache = self.git.pull_requests.lock().await;
        if cache.len() >= 128 {
            cache.clear();
        }
        cache.insert(
            self.cwd.to_owned(),
            (Instant::now(), head.to_owned(), status),
        );
        Ok(result)
    }

    pub(super) fn link_pr(&self, store: &Store, id: &str, repo: &str, pr: &Value) -> Result<()> {
        let (thread, root) = {
            let db = store.connection()?;
            let thread = crate::detail::thread(&db, id)?;
            let root = db
                .query_row(
                    "SELECT source FROM cadre_git_worktrees WHERE path=?1",
                    [self.cwd.to_str().context("Invalid checkout")?],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
                .map(PathBuf::from)
                .unwrap_or_else(|| self.cwd.to_owned());
            (thread, root)
        };
        let projects = store.projects()?;
        let project = projects["projects"]
            .as_array()
            .context("No projects")?
            .iter()
            .find(|p| p["id"] == thread["projectId"] && p["archivedAt"].is_null())
            .context("No project")?;
        ensure!(
            std::iter::once(&project["workspaceRoot"])
                .chain(
                    project["trackedFolders"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|f| &f["path"])
                )
                .filter_map(Value::as_str)
                .any(|p| Path::new(p).canonicalize().is_ok_and(|path| path == root)),
            "Unrelated project"
        );
        if thread["pullRequests"]
            .as_array()
            .is_some_and(|list| list.iter().any(|link| link["url"] == pr["url"]))
        {
            return Ok(());
        }
        store.dispatch(&json!({"type":"thread.pull-request.link","commandId":format!("pr-created-link-{}",uuid::Uuid::new_v4()),
            "threadId":id,"host":"github.com","repository":repo,"number":pr["number"],"url":pr["url"],"source":"created"}))?;
        Ok(())
    }
}

pub(crate) fn change_link(thread: &mut Value, input: &Value, now: &str) -> Result<()> {
    let unlink = input["type"] == "thread.pull-request.unlink";
    if unlink {
        crate::command::allow_only(input, &["host", "repository", "number"])?;
    } else {
        crate::command::allow_only(
            input,
            &[
                "host",
                "repository",
                "number",
                "url",
                "source",
                "repositoryWebUrl",
            ],
        )?;
    }
    ensure!(
        thread["archivedAt"].is_null() && input["host"] == "github.com",
        "Unsupported link"
    );
    let repo = required(input, "repository")?.to_ascii_lowercase();
    let root = format!("https://github.com/{repo}");
    ensure!(repository(&root)? == repo, "Invalid repository");
    let n = input["number"]
        .as_u64()
        .filter(|n| *n > 0)
        .context("Invalid PR")?;
    let url = format!("{root}/pull/{n}");
    if thread["pullRequests"].is_null() {
        thread["pullRequests"] = json!([]);
    }
    let links = thread["pullRequests"]
        .as_array_mut()
        .context("Invalid links")?;
    let existing = links.iter().position(|l| {
        l["host"] == "github.com"
            && l["repository"]
                .as_str()
                .is_some_and(|r| r.eq_ignore_ascii_case(&repo))
            && l["number"] == n
    });
    if unlink {
        let index = existing.context("Missing link")?;
        ensure!(
            links[index]["watch"].is_null() && links[index]["stack"].is_null(),
            "Managed PR link"
        );
        links.remove(index);
    } else {
        ensure!(
            matches!(
                input["source"].as_str(),
                Some("manual" | "created" | "agent")
            ) && required(input, "url")?.eq_ignore_ascii_case(&url)
                && input
                    .get("repositoryWebUrl")
                    .is_none_or(|v| v.as_str().is_some_and(|s| s.eq_ignore_ascii_case(&root))),
            "Invalid link"
        );
        if existing.is_none() {
            links.push(json!({"host":"github.com","repository":repo,"number":n,"url":url,
                "repositoryWebUrl":root,"source":input["source"],"linkedAt":now,"snapshot":null,"stack":null}));
        }
    }
    Ok(())
}

// Keep user content out of process arguments and the CLI's field-value interpolation.
async fn post(repo: &Repo<'_>, endpoint: &str, method: &str, body: &Value) -> Result<Vec<u8>> {
    let _slot = repo.git.commands.acquire().await?;
    let mut cmd = repo.git.command(repo.cwd, true, None)?;
    repo.git.github_auth(&mut cmd)?;
    let mut child = cmd
        .args([
            "api",
            "--hostname",
            "github.com",
            endpoint,
            "--method",
            method,
            "--input",
            "-",
        ])
        .stdin(Stdio::piped())
        .spawn()?;
    timeout(Duration::from_secs(25), async {
        child
            .stdin
            .take()
            .context("Missing input")?
            .write_all(&serde_json::to_vec(&body)?)
            .await?;
        let mut bytes = vec![];
        child
            .stdout
            .take()
            .context("Missing response")?
            .take(4 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .await?;
        ensure!(
            bytes.len() <= 4 * 1024 * 1024 && child.wait().await?.success(),
            "GitHub rejected the operation"
        );
        Ok(bytes)
    })
    .await?
}
