//! Mutations use the registered checkout's origin and the existing GitHub credentials.
use super::*;

pub(crate) fn slug(value: &str) -> Result<String> {
    repository(&format!("https://github.com/{value}"))
}
async fn checkout(app: &App, project: &str) -> Result<PathBuf> {
    let owner = app.clone();
    tokio::task::spawn_blocking(move || project_paths(&owner.store))
        .await??
        .into_iter()
        .find(|(id, _, _)| id == project)
        .map(|(_, _, path)| path)
        .context("Project unavailable")
}
pub(crate) async fn origin(app: &App, project: &str) -> Result<String> {
    let cwd = checkout(app, project).await?;
    Repo {
        git: app.git.as_ref().context("Git disabled")?,
        cwd: &cwd,
        base: None,
    }
    .github_repo()
    .await
}
async fn api(repo: &Repo<'_>, endpoint: &str) -> Result<Value> {
    repo.gh(&["api", "--hostname", "github.com", endpoint])
        .await
}
fn sha(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|s| matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .context("Invalid commit")
}
async fn checks(
    repo: &Repo<'_>,
    name: &str,
    number: u64,
    args: &Value,
    retry: bool,
) -> Result<Value> {
    let info = repo.view(name, number).await?;
    let oid = sha(&info["headRefOid"])?;
    let checks = api(
        repo,
        &format!("repos/{name}/commits/{oid}/check-runs?per_page=100"),
    )
    .await?;
    let mut jobs = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for row in checks["check_runs"].as_array().context("No checks")? {
        if row["app"]["slug"] != "github-actions" || row["head_sha"] != oid {
            continue;
        }
        if let Some(filter) = args["check"].as_str() {
            if row["name"] != filter {
                continue;
            }
        } else if !matches!(
            row["conclusion"].as_str(),
            Some("failure" | "timed_out" | "cancelled" | "action_required" | "startup_failure")
        ) {
            continue;
        }
        if retry && row["status"] != "completed" {
            continue;
        }
        let job = row["id"]
            .as_u64()
            .filter(|v| *v > 0)
            .context("Missing job id")?
            .to_string();
        if !seen.insert(job.clone()) {
            continue;
        }
        let slug = format!("github.com/{name}");
        let cmd = if retry {
            vec!["run", "rerun", "--repo", &slug, "--job", &job]
        } else {
            vec!["run", "view", "--repo", &slug, "--job", &job, "--log"]
        };
        let (ok, data) = repo.git.run(repo.cwd, &cmd, true, 8 * 1024 * 1024).await?;
        let mut result = json!({"jobId":job,"name":row["name"],"success":ok});
        if ok && !retry {
            let text = String::from_utf8_lossy(&data);
            let limit = args["tailLines"].as_u64().unwrap_or(100).clamp(1, 1000) as usize;
            let mut lines = text.lines().rev().take(limit).collect::<Vec<_>>();
            lines.reverse();
            let log = lines.join("\n");
            result["log"] = json!(&log[log.ceil_char_boundary(log.len().saturating_sub(64000))..]);
        }
        jobs.push(result);
        if jobs.len() == 10 {
            break;
        }
    }
    ensure!(!jobs.is_empty(), "No matching GitHub Actions check");
    Ok(json!({"headSha":oid,"jobs":jobs,"rerun":retry}))
}
async fn metadata(repo: &Repo<'_>, name: &str, number: u64, p: &Value) -> Result<Value> {
    let mut updates = Vec::new();
    let path = format!("repos/{name}");
    if let Some(labels) = p.get("addLabels") {
        post(
            repo,
            &format!("{path}/issues/{number}/labels"),
            "POST",
            &json!({"labels":labels}),
        )
        .await?;
        updates.push("addLabels");
    }
    if let Some(labels) = p["removeLabels"].as_array() {
        for label in labels {
            let label = label
                .as_str()
                .filter(|v| !matches!(*v, "" | "." | ".."))
                .context("Invalid label")?;
            let segment: String = url::form_urlencoded::byte_serialize(label.as_bytes()).collect();
            post(
                repo,
                &format!(
                    "{path}/issues/{number}/labels/{}",
                    segment.replace('+', "%20")
                ),
                "DELETE",
                &json!({}),
            )
            .await?;
        }
        updates.push("removeLabels");
    }
    if let Some(list) = p["requestReviewers"].as_array() {
        let mut users = Vec::new();
        let mut teams = Vec::new();
        for target in list {
            let reviewer = target.as_str().context("Invalid reviewer")?;
            if let Some((org, team)) = reviewer.split_once('/') {
                ensure!(
                    name.split_once('/')
                        .is_some_and(|(owner, _)| owner.eq_ignore_ascii_case(org)),
                    "Team belongs to a different owner"
                );
                teams.push(team);
            } else {
                users.push(reviewer);
            }
        }
        post(
            repo,
            &format!("{path}/pulls/{number}/requested_reviewers"),
            "POST",
            &json!({"reviewers":users,"team_reviewers":teams}),
        )
        .await?;
        updates.push("requestReviewers");
    }
    Ok(json!({"updates":updates}))
}
async fn stack_for_creation(
    repo: &Repo<'_>,
    name: &str,
    number: u64,
    base: &str,
    default: &str,
) -> Result<Value> {
    let endpoint = format!("repos/{name}");
    let own = extra::stack(repo, name, number).await?;
    if !own.is_null() {
        return Ok(own);
    }
    let mut above = vec![number];
    let mut branch = base.to_owned();
    let mut target = format!("{endpoint}/stacks");
    while branch != default {
        repo.validate_branch(&branch).await?;
        let head = format!(
            "{}:{branch}",
            name.split_once('/').context("Invalid repository")?.0
        );
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("head", &head)
            .finish();
        let response = api(
            repo,
            &format!("{endpoint}/pulls?state=open&{query}&per_page=2"),
        )
        .await?;
        let rows = response.as_array().context("Invalid PR response")?;
        let Some(row) = rows.first() else { break };
        ensure!(
            rows.len() == 1
                && row["head"]["ref"] == branch
                && row["head"]["repo"]["full_name"]
                    .as_str()
                    .is_some_and(|v| v.eq_ignore_ascii_case(name)),
            "Ambiguous stack"
        );
        let n = row["number"]
            .as_u64()
            .filter(|n| *n > 0)
            .context("Missing layer")?;
        ensure!(
            !above.contains(&n) && above.len() < 50,
            "Stack too large or cyclic"
        );
        let stack = extra::stack(repo, name, n).await?;
        if !stack.is_null() {
            ensure!(
                stack["layers"]
                    .as_array()
                    .and_then(|l| l.last())
                    .is_some_and(|l| l["number"] == n),
                "Branched stack"
            );
            target = format!("{endpoint}/stacks/{}/add", stack["number"]);
            break;
        }
        above.push(n);
        branch = required(&row["base"], "ref")?.into();
    }
    if above.len() == 1 && target.ends_with("/stacks") {
        return Ok(Value::Null);
    }
    above.reverse();
    post(repo, &target, "POST", &json!({"pull_requests":above})).await?;
    extra::stack(repo, name, number).await
}
async fn pinned_stack(repo: &Repo<'_>, name: &str, n: u64, expected: &str) -> Result<Value> {
    let before = extra::stack(repo, name, n).await?;
    let layers = before["layers"].as_array().context("Missing stack")?;
    let top = layers
        .iter()
        .position(|p| p["number"] == n)
        .context("Missing target")?;
    ensure!(
        layers[top]["state"] == "open" && layers[top]["headSha"] == expected,
        "Target changed"
    );
    for layer in &layers[..=top] {
        if layer["state"] == "merged" {
            continue;
        }
        let number = layer["number"].as_u64().context("Missing layer")?;
        ensure!(
            layer["state"] == "open"
                && layer["isDraft"] != true
                && repo.view(name, number).await?["headRefOid"] == sha(&layer["headSha"])?,
            "Stack changed"
        );
    }
    ensure!(
        extra::stack(repo, name, n).await? == before,
        "Stack changed"
    );
    Ok(before)
}
async fn stack_merge(
    repo: &Repo<'_>,
    name: &str,
    n: u64,
    expected: &str,
    method: &str,
    before: Value,
) -> Result<Value> {
    let endpoint = format!("repos/{name}/pulls/{n}/merge-async");
    let input = json!({"merge_method":method,"merge_action":"default","sha":expected});
    let mut result: Value = serde_json::from_slice(&post(repo, &endpoint, "PUT", &input).await?)?;
    let deadline = Instant::now() + Duration::from_secs(300);
    let mut delay = 1;
    while result["status"] == "pending" && Instant::now() < deadline {
        let id = required(&result["details"], "uuid")?;
        ensure!(
            id.len() <= 128 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
            "Invalid merge id"
        );
        tokio::time::sleep(Duration::from_secs(delay)).await;
        delay = (delay * 2).min(10);
        result = api(repo, &format!("{endpoint}/{id}")).await?;
    }
    ensure!(
        matches!(
            result["status"].as_str(),
            Some("merged" | "enqueued" | "pending")
        ),
        "Stack merge rejected"
    );
    Ok(
        json!({"number":n,"status":result["status"],"merged":result["status"]=="merged","stack":before,"headSha":expected}),
    )
}

pub(crate) async fn call(app: &App, project: &str, tool: &str, p: &Value) -> Result<Value> {
    let git = app.git.as_ref().context("Git disabled")?;
    ensure!(git.github.is_some(), "GitHub disabled");
    let cwd = checkout(app, project).await?;
    let repo = Repo {
        git,
        cwd: &cwd,
        base: None,
    };
    let name = repo.github_repo().await?;
    ensure!(
        p.get("repository")
            .is_none_or(|v| v.as_str().is_some_and(|s| s.eq_ignore_ascii_case(&name))),
        "Repository mismatch"
    );
    let n = p["number"].as_u64().unwrap_or_default();
    ensure!(tool == "pull_request_create" || n > 0, "Missing PR number");
    if tool == "ci_logs" {
        return checks(&repo, &name, n, p, false).await;
    }
    ensure!(git.write, "Git write disabled");
    match tool {
        "ci_rerun" if git.reviews_write => checks(&repo, &name, n, p, true).await,
        "pull_request_update" if git.reviews_write => metadata(&repo, &name, n, p).await,
        "pull_request_create" if git.publish => {
            let head = if let Some(head) = p["head"].as_str() {
                head.to_owned()
            } else {
                repo.line(&["branch", "--show-current"]).await?
            };
            let remote = api(&repo, &format!("repos/{name}")).await?;
            ensure!(
                p["private"] != true || remote["private"] == true,
                "This repository is public"
            );
            let base = p.get("base").unwrap_or(&remote["default_branch"]);
            ensure!(
                !head.is_empty() && base.is_string() && base != &head,
                "Expected distinct PR branches"
            );
            repo.validate_branch(&head).await?;
            repo.validate_branch(base.as_str().context("Missing base")?)
                .await?;
            let reference = format!("refs/heads/{head}");
            if repo
                .optional(&["show-ref", "--verify", "--hash", &reference])
                .await?
                .is_some()
            {
                let tip = repo.resolve(&reference).await?;
                let (remote, _) = repo.destination(&head).await?;
                ensure!(
                    repository(&remote)?.eq_ignore_ascii_case(&name),
                    "Origin mismatch"
                );
                repo.push_commit(&head, &tip).await?;
            }
            let prs = repo
                .gh(&[
                    "pr",
                    "list",
                    "--repo",
                    &format!("github.com/{name}"),
                    "--state",
                    "open",
                    "--head",
                    &head,
                    "--json",
                    "number,title,url,state,baseRefName,headRefName,headRefOid,isCrossRepository",
                ])
                .await?;
            for row in prs.as_array().context("Expected PR list")? {
                if row["isCrossRepository"] != false
                    || row["headRefName"] != head
                    || row["baseRefName"] != *base
                {
                    continue;
                }
                let pr = summary(row, &name)?;
                ensure!(pr["state"] == "open", "Expected open PR");
                return Ok(
                    json!({"number":pr["number"],"repository":name,"host":"github.com","url":pr["url"],"headSha":row["headRefOid"],"existing":true}),
                );
            }
            let input = json!({"head":head,"base":base,"title":required(p,"title")?,"body":p["body"],"draft":p["draft"]==true});
            let data: Value = serde_json::from_slice(
                &post(&repo, &format!("repos/{name}/pulls"), "POST", &input).await?,
            )?;
            let n = number(required(&data, "html_url")?, &name)?;
            let labels = if let Some(labels) = p.get("labels") {
                Some(
                    post(
                        &repo,
                        &format!("repos/{name}/issues/{n}/labels"),
                        "POST",
                        &json!({"labels":labels}),
                    )
                    .await
                    .is_ok(),
                )
            } else {
                None
            };
            let mut result = json!({"number":n,"repository":name,"host":"github.com","url":data["html_url"],"headSha":data["head"]["sha"],"labelsApplied":labels});
            if p["stack"] != false && (p["stack"] == true || base != &remote["default_branch"]) {
                match stack_for_creation(
                    &repo,
                    &name,
                    n,
                    base.as_str().unwrap(),
                    remote["default_branch"].as_str().unwrap_or("main"),
                )
                .await
                {
                    Ok(stack) => result["stack"] = stack,
                    Err(_) => {
                        result["warning"] =
                            json!("The PR opened but its stack could not be linked.")
                    }
                }
            }
            Ok(result)
        }
        "pull_request_merge" if git.publish && git.reviews_write => {
            let expected = sha(&p["expectedHeadSha"])?;
            let method = p["method"].as_str().unwrap_or("merge");
            ensure!(
                matches!(method, "merge" | "squash" | "rebase"),
                "Unsupported GitHub merge mode"
            );
            let current = repo.view(&name, n).await?;
            ensure!(current["headRefOid"] == expected, "Head changed");
            if p["stack"] == true {
                let stack = pinned_stack(&repo, &name, n, expected).await?;
                if p["auto"] != true {
                    return stack_merge(&repo, &name, n, expected, method, stack).await;
                }
            }
            if p["auto"] == true {
                let flag = format!("--{method}");
                let (ok, _) = git
                    .run(
                        &cwd,
                        &[
                            "pr",
                            "merge",
                            &n.to_string(),
                            "--repo",
                            &format!("github.com/{name}"),
                            "--match-head-commit",
                            expected,
                            "--auto",
                            &flag,
                        ],
                        true,
                        65536,
                    )
                    .await?;
                ensure!(ok, "Auto merge refused");
                return Ok(json!({"auto":true,"headSha":expected,"number":n}));
            }
            let body = json!({"sha":expected,"merge_method":method});
            let response: Value = serde_json::from_slice(
                &post(
                    &repo,
                    &format!("repos/{name}/pulls/{n}/merge"),
                    "PUT",
                    &body,
                )
                .await?,
            )?;
            ensure!(response["merged"] == true, "Not merged");
            Ok(response)
        }
        _ => bail!("GitHub operation disabled"),
    }
}
