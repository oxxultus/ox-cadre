use super::*;

fn positive(row: &Value, key: &str) -> Result<u64> {
    row[key]
        .as_u64()
        .filter(|n| *n > 0 && *n <= 9_007_199_254_740_991)
        .context("Invalid number")
}

pub(super) async fn report(
    app: &App,
    git: &Git,
    projects: &[Project],
    input: &Value,
) -> Result<Value> {
    let target = &input["reference"];
    let id = required(target, "projectId")?;
    let (_, _, cwd) = projects
        .iter()
        .find(|(project, _, _)| project == id)
        .context("Unknown project")?;
    let repo = Repo {
        git,
        cwd,
        base: None,
    };
    let name = repo.github_repo().await?;
    ensure!(
        required(target, "repository")?.eq_ignore_ascii_case(&name),
        "Different repository"
    );
    if let Some(account) = target.get("expectedAccountId") {
        ensure!(
            *account == read::identity(&repo).await?["accountId"],
            "GitHub account changed"
        );
    }
    let number = positive(target, "number")?;
    ensure!(
        matches!(required(input, "state")?, "open" | "closed" | "merged")
            && input.get("isDraft").is_none_or(Value::is_boolean),
        "Invalid PR state"
    );
    let key = json!([id, name, number]).to_string();
    let value = json!([input["state"], input["isDraft"]]);
    {
        let mut reports = app
            .pr_refreshes
            .reported
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if reports.get(&key) == Some(&value) {
            return Ok(Value::Null);
        }
        if reports.len() >= 1024 {
            reports.clear()
        }
        reports.insert(key, value);
    }
    app.pr_refreshes.invalidate(Some(git)).await;
    Ok(Value::Null)
}

pub(super) async fn filters(git: &Git, projects: &[Project], input: &Value) -> Result<Value> {
    let kind = required(input, "kind")?;
    let endpoint = match kind {
        "labels" => "labels?per_page=100",
        "authors" => "contributors?per_page=100",
        "references" => "issues?state=all&per_page=100",
        _ => bail!("Invalid filter kind"),
    };
    let q = input["query"].as_str().unwrap_or_default().to_lowercase();
    ensure!(q.chars().count() <= 100, "Query too long");
    let mut result = json!({"labels":[],"authors":[],"references":[],"truncated":false});
    if kind == "references" && input["sigil"] == "!" {
        return Ok(result);
    }
    let mut rows = HashMap::new();
    let mut seen = std::collections::HashSet::new();
    let mut truncated = projects.len() > 16;
    for (_, _, cwd) in projects.iter().take(16) {
        let repo = Repo {
            git,
            cwd,
            base: None,
        };
        let Ok(name) = repo.github_repo().await else {
            continue;
        };
        if !seen.insert(name.to_ascii_lowercase()) {
            continue;
        }
        let Ok(Value::Array(page)) = repo
            .gh(&[
                "api",
                "--hostname",
                "github.com",
                &format!("repos/{name}/{endpoint}"),
            ])
            .await
        else {
            truncated = true;
            continue;
        };
        truncated |= page.len() == 100;
        for row in page {
            let (key, display, item) = match kind {
                "labels" => {
                    let text = required(&row, "name")?;
                    (
                        text.to_lowercase(),
                        text.to_lowercase(),
                        issues::label(&row),
                    )
                }
                "authors" => {
                    let Some(person) = issues::actor(&row) else {
                        continue;
                    };
                    let login = required(&person, "login")?.to_lowercase();
                    (
                        login.clone(),
                        format!(
                            "{login} {}",
                            person["name"].as_str().unwrap_or_default().to_lowercase()
                        ),
                        person,
                    )
                }
                _ => {
                    let n = positive(&row, "number")?;
                    let pr = row["pull_request"].is_object();
                    let state = if row["pull_request"]["merged_at"].is_string() {
                        "merged"
                    } else {
                        required(&row, "state")?
                    };
                    ensure!(
                        matches!(state, "open" | "closed" | "merged"),
                        "Invalid issue state"
                    );
                    let reference = if projects.len() == 1 {
                        format!("#{n}")
                    } else {
                        format!("{name}#{n}")
                    };
                    let title = row["title"].as_str().context("Missing title")?;
                    (
                        reference.to_lowercase(),
                        format!("{n} {}", title.to_lowercase()),
                        json!({"reference":reference,"number":n,"title":title,"kind":if pr{"change-request"}else{"issue"},"state":state}),
                    )
                }
            };
            if !q.is_empty() && !display.contains(&q) && !key.contains(&q) {
                continue;
            }
            let rank = if key == q || display.split_whitespace().next() == Some(&q) {
                0
            } else if display.starts_with(&q) {
                1
            } else {
                2
            };
            rows.entry(key).or_insert((rank, item));
        }
    }
    let mut rows = rows.into_iter().collect::<Vec<_>>();
    rows.sort_by(|(name, (a, _)), (other, (b, _))| a.cmp(b).then(name.cmp(other)));
    result["truncated"] = json!(truncated || rows.len() > 100);
    result[kind] = Value::Array(rows.into_iter().take(100).map(|(_, (_, v))| v).collect());
    Ok(result)
}

pub(super) async fn stack(repo: &Repo<'_>, name: &str, n: u64) -> Result<Value> {
    let endpoint = format!("repos/{name}/stacks?pull_request={n}");
    let (ok, raw) = repo
        .git
        .run(
            repo.cwd,
            &["api", "--hostname", "github.com", &endpoint],
            true,
            1024 * 1024,
        )
        .await?;
    let list: Value = serde_json::from_slice(&raw)?;
    if !ok && (list["status"] == "404" || list["status"] == 404) {
        return Ok(Value::Null);
    }
    ensure!(ok, "Stack unavailable");
    let Some(summary) = list.as_array().context("Invalid stack response")?.first() else {
        return Ok(Value::Null);
    };
    let number = positive(summary, "number")?;
    let data = repo
        .gh(&[
            "api",
            "--hostname",
            "github.com",
            &format!("repos/{name}/stacks/{number}"),
        ])
        .await?;
    ensure!(data["number"] == number, "Different stack");
    let url = data["html_url"]
        .as_str()
        .or_else(|| data["url"].as_str())
        .context("Missing stack URL")?;
    ensure!(
        url.starts_with("https://github.com/") || url.starts_with("https://api.github.com/"),
        "Invalid stack URL"
    );
    let base = data["base"]
        .as_str()
        .or_else(|| data["base"]["ref"].as_str())
        .context("Missing stack base")?;
    let mut layers = vec![];
    for pr in data["pull_requests"].as_array().context("Missing layers")? {
        let state = if pr["merged_at"].is_string() {
            "merged"
        } else {
            required(pr, "state")?
        };
        ensure!(
            matches!(state, "open" | "closed" | "merged"),
            "Invalid layer status"
        );
        let mut layer = json!({"number":positive(pr,"number")?,"headBranch":required(&pr["head"],"ref")?,"state":state});
        if pr["title"].is_string() {
            layer["title"] = pr["title"].clone()
        }
        if pr["draft"].is_boolean() {
            layer["isDraft"] = pr["draft"].clone()
        }
        if pr["head"]["sha"].is_string() {
            layer["headSha"] = pr["head"]["sha"].clone()
        }
        layers.push(layer)
    }
    ensure!(layers.iter().any(|v| v["number"] == n), "Stack changed");
    let id = match &data["id"] {
        Value::Number(v) => v.to_string(),
        Value::String(v) => v.clone(),
        _ => data["node_id"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| number.to_string()),
    };
    Ok(json!({"id":id,"number":number,"url":url,"base":base,"layers":layers}))
}

pub(super) async fn artifacts(repo: &Repo<'_>, name: &str, n: u64, input: &Value) -> Result<Value> {
    let page = positive(input, "page")?;
    let mut path = format!("repos/{name}/pulls/{n}/artifacts?per_page=5&page={page}");
    if let Some(sha) = input.get("headSha") {
        let sha = sha.as_str().context("Invalid commit")?;
        ensure!(
            (7..=64).contains(&sha.len()) && sha.bytes().all(|b| b.is_ascii_hexdigit()),
            "Invalid commit"
        );
        path.push_str("&commit_oid=");
        path.push_str(sha);
    }
    let (ok, raw) = repo
        .git
        .run(
            repo.cwd,
            &["api", "--hostname", "github.com", &path, "--include"],
            true,
            12 * 1024 * 1024,
        )
        .await?;
    ensure!(ok, "Could not read artifacts");
    let text = std::str::from_utf8(&raw)?;
    let (headers, body) = text
        .split_once("\r\n\r\n")
        .or_else(|| text.split_once("\n\n"))
        .context("Missing HTTP headers")?;
    let more = headers.lines().any(|s| {
        s.split_once(':').is_some_and(|(name, value)| {
            name.eq_ignore_ascii_case("link") && value.contains("rel=\"next\"")
        })
    });
    let rows: Vec<Value> = serde_json::from_str(body)?;
    ensure!(rows.len() <= 5, "Invalid artifacts page");
    let mut output = json!({"items":[],"hasNextPage":more});
    let mut items = vec![];
    for row in rows {
        let number = positive(&row, "number")?;
        let body = row["body"].as_str().context("Invalid artifact")?;
        let html = row["type"] == "embedded_html" && body.len() <= 2 * 1024 * 1024;
        if let Some(request) = input.get("html") {
            if html
                && request["number"] == number
                && required(request, "updatedAt")? == row["updated_at"]
            {
                output["html"] = json!(body);
            }
            continue;
        }
        let markdown =
            (row["type"] == "generic" && body.encode_utf16().count() <= 65536).then_some(body);
        let mut item = json!({"number":number,"name":row["name"],"author":row["updated_by_actor"]["login"],"commitSha":row["commit_oid"],"markdown":markdown});
        if html {
            item["htmlUpdatedAt"] = json!(required(&row, "updated_at")?)
        }
        items.push(item);
    }
    output["items"] = json!(items);
    Ok(output)
}

pub(super) async fn breakdown(repo: &Repo<'_>, name: &str, n: u64) -> Result<Value> {
    let pr = repo
        .gh(&[
            "pr",
            "view",
            &n.to_string(),
            "--repo",
            &format!("github.com/{name}"),
            "--json",
            "number,changedFiles,files,additions,deletions",
        ])
        .await?;
    ensure!(pr["number"] == n, "PR mismatch");
    let Some(files) = pr["files"]
        .as_array()
        .filter(|files| pr["changedFiles"] == files.len())
    else {
        return Ok(Value::Null);
    };
    let mut result = json!({});
    for key in ["code", "tests", "generated", "mocks", "docs"] {
        result[key] = json!({"additions":0,"deletions":0})
    }
    for field in ["additions", "deletions"] {
        let mut sum = 0u64;
        for file in files {
            let Some(count) = file[field].as_u64() else {
                return Ok(Value::Null);
            };
            sum = sum.checked_add(count).context("Invalid counts")?;
            let key = kind::classify(required(file, "path")?);
            result[key][field] = json!(result[key][field].as_u64().unwrap() + count);
        }
        if pr[field] != sum {
            return Ok(Value::Null);
        }
    }
    Ok(result)
}
