use super::*;
const DETAIL: &str = "body,statusCheckRollup,reviewDecision,mergeCommit,mergedBy,maintainerCanModify,headRepository,headRepositoryOwner";

pub(super) fn number_of(input: &Value) -> Result<u64> {
    input["number"]
        .as_u64()
        .filter(|n| *n > 0 && *n <= i32::MAX as u64)
        .context("Invalid PR number")
}

pub(super) fn actor(value: &Value) -> Option<Value> {
    value["login"]
        .as_str()
        .filter(|login| !login.trim().is_empty())
        .map(|login| json!({"login":login,"name":value["name"],"avatarUrl":value["avatarUrl"]}))
}

pub(super) fn checks(data: &Value) -> Vec<Value> {
    data["statusCheckRollup"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| {
            let name = v["name"].as_str().or(v["context"].as_str())?.trim();
            if name.is_empty() {
                return None;
            }
            let code = v["conclusion"]
                .as_str()
                .or(v["state"].as_str())
                .unwrap_or("");
            let status = match code {
                "SUCCESS" => "success",
                "SKIPPED" => "skipped",
                "NEUTRAL" => "neutral",
                "CANCELLED" => "cancelled",
                "ACTION_REQUIRED" => "action-required",
                "FAILURE" | "ERROR" | "STALE" | "TIMED_OUT" | "STARTUP_FAILURE" => "failure",
                _ => "pending",
            };
            let link = v["detailsUrl"]
                .as_str()
                .or(v["targetUrl"].as_str())
                .filter(|url| url.starts_with("https://"));
            Some(json!({"name":name,"description":v["description"],"status":status,"url":link}))
        })
        .collect()
}

pub(super) async fn identity(repo: &Repo<'_>) -> Result<Value> {
    let user = repo
        .gh(&["api", "--hostname", "github.com", "user"])
        .await?;
    let id = user["id"]
        .as_u64()
        .filter(|n| *n > 0)
        .context("Missing GitHub account")?;
    Ok(
        json!({"provider":"github","host":"github.com","viewer":required(&user,"login")?,"accountId":id.to_string()}),
    )
}

async fn links(app: &App, repo: String, n: u64) -> Result<Value> {
    let owner = app.clone();
    tokio::task::spawn_blocking(move || {
        let db = owner.store.connection()?;
        let mut query = db.prepare(
            "SELECT t.thread_id,t.project_id,t.title,t.archived_at
            FROM orchestration_v2_projection_threads t
            WHERE t.deleted_at IS NULL AND EXISTS(
              SELECT 1 FROM json_each(t.payload_json,'$.pullRequests') pr
              WHERE json_extract(pr.value,'$.host')='github.com'
                AND json_extract(pr.value,'$.repository')=?1 COLLATE NOCASE
                AND json_extract(pr.value,'$.number')=?2)
            ORDER BY t.updated_at DESC,t.thread_id",
        )?;
        let threads = query
            .query_map(rusqlite::params![repo, n], |row| {
                Ok(json!({
                    "id":row.get::<_,String>(0)?,"projectId":row.get::<_,String>(1)?,
                    "title":row.get::<_,String>(2)?,"archivedAt":row.get::<_,Option<String>>(3)?
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(json!({"threads":threads}))
    })
    .await?
}

async fn stats(git: &Git, projects: &[Project], input: &Value) -> Result<Value> {
    let refs = input["refs"]
        .as_array()
        .filter(|rows| rows.len() <= 500)
        .context("Invalid list")?;
    let mut stats = vec![];
    for (id, _, cwd) in projects {
        let rows = refs
            .iter()
            .filter(|r| r["projectId"] == *id)
            .collect::<Vec<_>>();
        if rows.is_empty() {
            continue;
        }
        let repo = Repo {
            git,
            cwd,
            base: None,
        };
        let name = repo.github_repo().await?;
        let (owner, project) = name.split_once('/').context("Invalid repository")?;
        let mut nums = std::collections::BTreeSet::new();
        let mut account = None;
        for row in rows {
            ensure!(
                row.get("host").is_none_or(|h| h == "github.com") && row["repository"] == name,
                "Unexpected repository"
            );
            if let Some(expected) = row.get("expectedAccountId") {
                if account.is_none() {
                    account = Some(identity(&repo).await?);
                }
                ensure!(
                    account
                        .as_ref()
                        .is_some_and(|v| v["accountId"] == *expected),
                    "Account changed"
                );
            }
            nums.insert(number_of(row)?);
        }
        for page in nums.into_iter().collect::<Vec<_>>().chunks(50) {
            let fields = page
                .iter()
                .map(|n| format!("p{n}:pullRequest(number:{n}){{additions deletions}}"))
                .collect::<String>();
            let query = format!(
                "query($owner:String!,$name:String!){{repository(owner:$owner,name:$name){{{fields}}}}}"
            );
            let result = repo
                .gh(&[
                    "api",
                    "--hostname",
                    "github.com",
                    "graphql",
                    "-f",
                    &format!("query={query}"),
                    "-f",
                    &format!("owner={owner}"),
                    "-f",
                    &format!("name={project}"),
                ])
                .await?;
            let data = result["data"]["repository"]
                .as_object()
                .context("Missing diff statistics")?;
            for n in page {
                if let Some(row) = data
                    .get(&format!("p{n}"))
                    .filter(|v| v["additions"].is_u64() && v["deletions"].is_u64())
                {
                    stats.push(
                        json!({"projectId":id,"host":"github.com","repository":name,"number":n,
                    "additions":row["additions"],"deletions":row["deletions"]}),
                    );
                }
            }
        }
    }
    Ok(json!({"stats":stats}))
}

pub(super) async fn request(
    app: &App,
    git: &Git,
    projects: &[Project],
    method: &str,
    input: &Value,
    writable: bool,
) -> Result<Value> {
    if method == "pullRequests.listStats" {
        return stats(git, projects, input).await;
    }
    if method == "pullRequests.routingIdentity" {
        for (_, _, cwd) in projects {
            let repo = Repo {
                git,
                cwd,
                base: None,
            };
            if repo.github_repo().await.is_ok() {
                return identity(&repo).await;
            }
        }
        bail!("No registered GitHub checkout")
    }
    let id = required(input, "projectId")?;
    let (_, title, cwd) = projects.first().context("Unknown project")?;
    let repo = Repo {
        git,
        cwd,
        base: None,
    };
    let name = repo.github_repo().await?;
    ensure!(
        required(input, "repository")?.eq_ignore_ascii_case(&name),
        "Repository mismatch"
    );
    let n = number_of(input)?;
    if matches!(
        method,
        "pullRequests.reviewGuide" | "pullRequests.generateReviewGuide"
    ) {
        return guide::request(
            app,
            &repo,
            &name,
            input,
            n,
            method == "pullRequests.generateReviewGuide",
        )
        .await;
    }
    if method == "pullRequests.linkedThreads" {
        return links(app, name, n).await;
    }
    let mut viewer = Value::Null;
    if input.get("expectedAccountId").is_some() || method == "pullRequests.routing" {
        viewer = identity(&repo).await?;
        ensure!(
            input
                .get("expectedAccountId")
                .is_none_or(|expected| *expected == viewer["accountId"]),
            "GitHub account changed"
        );
        if method == "pullRequests.routing" {
            viewer["projectTitle"] = json!(title);
            viewer["workspaceRoot"] = json!(cwd);
            return Ok(viewer);
        }
    }
    match method {
        "pullRequests.stack" => return extra::stack(&repo, &name, n).await,
        "pullRequests.artifacts" => return extra::artifacts(&repo, &name, n, input).await,
        "pullRequests.changeBreakdown" => return extra::breakdown(&repo, &name, n).await,
        _ => {}
    }
    if reviews::handles(method) {
        return reviews::request(&repo, &name, n, method, input, writable).await;
    }
    let extra = match method {
        "pullRequests.detail" => DETAIL,
        "pullRequests.checks" => "statusCheckRollup",
        _ => "",
    };
    let data = if extra.is_empty() {
        repo.view(&name, n).await?
    } else {
        repo.gh(&[
            "pr",
            "view",
            &n.to_string(),
            "--repo",
            &format!("github.com/{name}"),
            "--json",
            &format!("{FIELDS},{extra}"),
        ])
        .await?
    };
    ensure!(data["number"] == n, "PR mismatch");
    let mut pr = entry(
        &data,
        &name,
        id,
        title,
        viewer["viewer"].as_str().unwrap_or(""),
    )?;
    if method == "pullRequests.preview" {
        return Ok(pr);
    }
    if method == "pullRequests.checks" {
        return Ok(json!({"state":pr["state"],"checks":checks(&data)}));
    }
    if method == "pullRequests.labelCandidates" {
        let labels = repo
            .gh(&[
                "api",
                "--hostname",
                "github.com",
                &format!("repos/{name}/labels?per_page=100"),
            ])
            .await?;
        let rows = labels.as_array().context("Invalid labels")?;
        let candidates=rows.iter().map(|label|json!({"name":label["name"],"color":label["color"],
            "description":label["description"],"isApplied":pr["labels"].as_array().is_some_and(|ls|ls.iter().any(|l|l["name"]==label["name"]))})).collect::<Vec<_>>();
        return Ok(json!({"candidates":candidates,"truncated":rows.len()==100}));
    }
    for field in ["closedAt", "mergedAt", "changedFiles"] {
        pr[field] = data[field].clone();
    }
    if data["headRefOid"].is_string() {
        pr["headSha"] = data["headRefOid"].clone();
    }
    if method == "pullRequests.summary" {
        return Ok(pr);
    }
    ensure!(method == "pullRequests.detail", "Unknown query");
    pr["workspaceRoot"] = json!(cwd);
    pr["body"] = json!(data["body"].as_str().unwrap_or_default());
    pr["checks"] = json!(checks(&data));
    pr["reviewers"] = json!(
        data["reviewRequests"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(actor)
            .collect::<Vec<_>>()
    );
    if let Some(person) = actor(&data["mergedBy"]) {
        pr["mergedBy"] = person;
    }
    if let Some(sha) = data["mergeCommit"]["oid"].as_str() {
        pr["mergeCommitSha"] = json!(sha);
    }
    if let (Some(owner), Some(name)) = (
        data["headRepositoryOwner"]["login"].as_str(),
        data["headRepository"]["name"].as_str(),
    ) {
        pr["headRepositoryNameWithOwner"] = json!(format!("{owner}/{name}"));
    }
    if data["maintainerCanModify"].is_boolean() {
        pr["maintainerCanModify"] = data["maintainerCanModify"].clone();
    }
    if let Some(decision) = data["reviewDecision"]
        .as_str()
        .filter(|v| matches!(*v, "APPROVED" | "REVIEW_REQUIRED" | "CHANGES_REQUESTED"))
    {
        pr["reviewDecision"] = json!(decision.to_ascii_lowercase().replace('_', "-"));
    }
    if viewer["viewer"].is_string() {
        pr["viewer"] = viewer["viewer"].clone();
    }
    reviews::capabilities(&repo, &name, n, &mut pr, writable).await;
    pr["mergeCapabilities"] = json!({"merge":false,"squash":false,"rebase":false});
    Ok(pr)
}
