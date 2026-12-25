use super::*;
use crate::git::agent;

pub(super) fn url_target(url: &str, segment: &str) -> Result<(String, u64)> {
    let url = url::Url::parse(url)?;
    ensure!(
        url.scheme() == "https"
            && url.host_str() == Some("github.com")
            && url.username().is_empty()
            && url.password().is_none()
            && url.port().is_none(),
        "Expected GitHub URL"
    );
    let parts: Vec<_> = url.path().trim_matches('/').split('/').collect();
    ensure!(
        parts.len() == 4 && parts[2] == segment,
        "Invalid GitHub URL"
    );
    let name = agent::slug(&format!("{}/{}", parts[0], parts[1]))?;
    let n = parts[3].parse::<u64>()?;
    ensure!(n > 0, "Invalid number");
    Ok((name, n))
}
async fn point(s: &Scope<'_>, p: &Value, t: &Value) -> Result<Value> {
    ensure!(
        p.get("host").is_none_or(|h| h == "github.com"),
        "Unknown host"
    );
    let project = required(t, "projectId")?;
    let (name, n) = if let Some(url) = p["url"].as_str() {
        let (name, n) = url_target(url, "pull")?;
        ensure!(
            p.get("repository")
                .is_none_or(|r| r.as_str().is_some_and(|r| r.eq_ignore_ascii_case(&name)))
                && p.get("number").is_none_or(|v| v == n),
            "Conflicting PR targets"
        );
        (name, n)
    } else {
        let links = items(&t["pullRequests"]);
        let linked = if t["linkedPullRequest"].is_object() {
            &t["linkedPullRequest"]
        } else if links.len() == 1 {
            &links[0]
        } else {
            &Value::Null
        };
        let number = p
            .get("number")
            .unwrap_or(&linked["number"])
            .as_u64()
            .filter(|n| *n > 0)
            .context("Missing number")?;
        let name = match p
            .get("repository")
            .or_else(|| {
                p.get("number")
                    .is_none()
                    .then(|| linked.get("repository"))
                    .flatten()
            })
            .and_then(Value::as_str)
        {
            Some(name) => agent::slug(name)?,
            None => agent::origin(&s.app, project).await?,
        };
        (name, number)
    };
    Ok(json!({"host":"github.com","projectId":project,"repository":name,"number":n}))
}
fn add(target: &Value, data: Value) -> Value {
    let mut result = target.clone();
    result
        .as_object_mut()
        .unwrap()
        .extend(data.as_object().unwrap().clone());
    result
}
async fn change(s: &Scope<'_>, name: &str, tid: &str, target: &Value, p: &Value) -> Result<Value> {
    let identity = pick(target, &["host", "repository", "number"]);
    let url = format!(
        "https://github.com/{}/pull/{}",
        required(target, "repository")?,
        target["number"]
    );
    let link = json!({"url":url,"source":"agent"});
    let (kind, args) = match name {
        "link_pull_request" => ("thread.pull-request.link", add(&identity, link)),
        "unlink_pull_request" => ("thread.pull-request.unlink", identity),
        "watch_pull_request" | "unwatch_pull_request" => {
            let mut data = identity;
            data["watching"] = json!(name == "watch_pull_request");
            if name == "watch_pull_request" {
                data["link"] = link;
                if let Some(until) = p.get("until") {
                    data["until"] = until.clone();
                }
            }
            ("thread.pull-request.watch", data)
        }
        _ => anyhow::bail!("Unknown PR action"),
    };
    s.command(kind, tid, args).await?;
    Ok(
        json!({"threadId":tid,"url":url,"number":target["number"],"repository":target["repository"]}),
    )
}
async fn links(s: &Scope<'_>, name: &str, p: &Value, t: &Value) -> Result<Value> {
    let tid = required(t, "id")?;
    if matches!(name, "link_pull_requests" | "write_pull_request_guides") {
        let guides = name == "write_pull_request_guides";
        let entries = items(&p[if guides { "pullRequests" } else { "urls" }]);
        ensure!((1..=20).contains(&entries.len()), "Invalid batch");
        let mut results = Vec::new();
        for entry in entries {
            let input = if guides {
                entry.clone()
            } else {
                json!({"url":entry})
            };
            let result = async {
                let target = point(s, &input, t).await?;
                if guides {
                    s.rpc("pullRequests.generateReviewGuide", target).await
                } else {
                    change(s, "link_pull_request", tid, &target, p).await
                }
            }
            .await;
            results.push(result.unwrap_or_else(|_| json!({"error":"Pull request unavailable"})));
        }
        return Ok(json!({"results":results}));
    }
    let statuses = items(&p["states"]);
    let rows: Vec<_> = items(&t["pullRequests"])
        .iter()
        .filter(|v| statuses.is_empty() || statuses.contains(&v["snapshot"]["state"]))
        .collect();
    if name == "list_thread_pull_requests" {
        let offset = p["cursor"].as_str().unwrap_or("0").parse::<usize>()?;
        let page: Vec<_> = rows.iter().skip(offset).take(50).collect();
        return Ok(
            json!({"pullRequests":page,"nextCursor":(offset.saturating_add(50)<rows.len()).then(||(offset+50).to_string())}),
        );
    }
    ensure!(!statuses.is_empty(), "Select PR states");
    let mut removed = Vec::new();
    for row in rows {
        if row["watch"].is_null() && row["stack"].is_null() {
            removed.push(change(s, "unlink_pull_request", tid, row, p).await?);
        }
    }
    Ok(json!({"removed":removed}))
}
async fn issues(s: &Scope<'_>, name: &str, p: &Value, t: &Value) -> Result<Value> {
    if name == "list_thread_issues" {
        return Ok(json!({"issues":items(&t["issues"])}));
    }
    let project = p["projectId"].as_str().unwrap_or(required(t, "projectId")?);
    s.project_data(project)?;
    if name == "list_issues" {
        let mut args = p.clone();
        args["projectId"] = json!(project);
        if args.get("state").is_none() {
            args["state"] = json!("open")
        }
        return s.rpc("issues.list", args).await;
    }
    let mut args = json!({"projectId":project,"host":"github.com","tracker":"github"});
    if name == "create_issue" {
        args["scope"] = match p.get("scope") {
            Some(v) => v.clone(),
            None => json!(agent::origin(&s.app, project).await?),
        };
        args["body"] = json!(p["body"].as_str().unwrap_or(""));
        return s
            .rpc(
                "issues.create",
                add(&args, pick(p, &["title", "labels", "assignees"])),
            )
            .await;
    }
    if let Some(url) = p["url"].as_str() {
        let (repo, n) = url_target(url, "issues")?;
        args["scope"] = json!(repo);
        args["key"] = json!(n.to_string());
        ensure!(
            p["key"]
                .as_str()
                .is_none_or(|k| k.trim_start_matches('#') == n.to_string()),
            "Conflicting issue references"
        );
    } else {
        let key = required(p, "key")?;
        if let Ok(n) = key.trim_start_matches('#').parse::<u64>() {
            args["scope"] = json!(agent::origin(&s.app, project).await?);
            args["key"] = json!(n.to_string());
        } else {
            let result = s
                .rpc(
                    "issues.list",
                    json!({"projectId":project,"query":key,"state":"all","limit":50}),
                )
                .await?;
            let mut candidates = items(&result["entries"])
                .iter()
                .filter(|v| v["key"] == key || v["displayKey"] == key);
            let hit = candidates.next().context("Unknown issue key")?;
            ensure!(candidates.next().is_none(), "Ambiguous issue");
            args = add(&args, pick(hit, &["tracker", "scope", "key", "host"]));
        }
    }
    match name {
        "unlink_issue" => {
            s.command(
                "thread.issue.unlink",
                s.target(p),
                pick(&args, &["tracker", "scope", "key", "host"]),
            )
            .await
        }
        "link_issue" => {
            let detail = s.rpc("issues.detail", args.clone()).await?;
            let mut link = add(&args, pick(&detail, &["title", "displayKey", "url"]));
            link["source"] = json!("agent");
            s.command("thread.issue.link", s.target(p), link).await?;
            Ok(pick(&detail, &["url", "title", "displayKey", "key"]))
        }
        "read_issue" => s.rpc("issues.detail", args).await,
        "comment_on_issue" => {
            s.rpc("issues.comment", add(&args, pick(p, &["body", "audience"])))
                .await
        }
        "set_issue_state" => {
            s.rpc("issues.setState", add(&args, pick(p, &["state"])))
                .await
        }
        _ => anyhow::bail!("Unknown issue action"),
    }
}
async fn read(s: &Scope<'_>, target: &Value, p: &Value) -> Result<Value> {
    let mut result = s.rpc("pullRequests.detail", target.clone()).await?;
    let include = items(&p["include"]);
    if include.iter().any(|k| k == "comments" || k == "threads") {
        let activity = s.rpc("pullRequests.activity", target.clone()).await?;
        if include.contains(&json!("comments")) {
            result["comments"] = activity["comments"].clone()
        }
        if include.contains(&json!("threads")) {
            result["threads"] = json!(
                items(&activity["reviewThreads"])
                    .iter()
                    .filter(|t| p["includeResolved"] == true || t["resolved"] != true)
                    .collect::<Vec<_>>()
            );
        }
    }
    if include.contains(&json!("checks")) {
        result["checks"] = s.rpc("pullRequests.checks", target.clone()).await?;
    }
    if include.contains(&json!("diff")) {
        result["diff"] = s
            .rpc("pullRequests.diff", add(target, pick(p, &["cursor"])))
            .await?;
    }
    if include.contains(&json!("artifacts")) || p.get("artifact").is_some() {
        let page = p["cursor"].as_str().unwrap_or("1").parse::<u32>()?;
        let args = add(target, json!({"page":page}));
        let mut artifacts = s.rpc("pullRequests.artifacts", args.clone()).await?;
        if let Some(key) = p.get("artifact") {
            let item = items(&artifacts["items"])
                .iter()
                .find(|v| v["number"] == *key || v["name"] == *key)
                .context("Missing artifact")?;
            if item["htmlUpdatedAt"].is_string() {
                let data=s.rpc("pullRequests.artifacts",add(&args,json!({"html":{"number":item["number"],"updatedAt":item["htmlUpdatedAt"]}}))).await?;
                artifacts["html"] = data["html"].clone();
            } else {
                artifacts["body"] = item["markdown"].clone();
            }
        }
        if artifacts["hasNextPage"] == true {
            artifacts["nextCursor"] = json!(page.saturating_add(1).to_string())
        }
        result["artifacts"] = artifacts;
    }
    Ok(result)
}
fn review(target: &Value, p: &Value) -> Result<Value> {
    ensure!(
        p["verdict"] != "approve" || p["expectedHeadSha"].is_string(),
        "Approval requires the current head"
    );
    let mut review = add(target, pick(p, &["verdict", "expectedHeadSha"]));
    let mut comments = Vec::new();
    for item in items(&p["comments"]) {
        let position = |line: &Value| {
            if item["side"] == "old" {
                json!({"kind":"deleted","oldLine":line})
            } else {
                json!({"kind":"added","newLine":line})
            }
        };
        let mut note = pick(item, &["body", "path"]);
        note["position"] = position(&item["line"]);
        if item["startLine"].is_number() {
            note["startPosition"] = position(&item["startLine"])
        }
        comments.push(note);
    }
    review["comments"] = json!(comments);
    review["body"] = json!(p["body"].as_str().unwrap_or(""));
    Ok(review)
}
pub(super) async fn call(s: &Scope<'_>, name: &str, p: &Value) -> Result<Value> {
    let tid = s.target(p);
    let t = s.read(tid)?;
    if !matches!(
        name,
        "pull_request_read"
            | "pull_request_list"
            | "list_thread_pull_requests"
            | "read_pull_request_guide"
            | "ci_logs"
            | "read_issue"
            | "list_thread_issues"
            | "list_issues"
    ) {
        s.admin()?;
    }
    if name.contains("issue") {
        return issues(s, name, p, &t).await;
    }
    if matches!(
        name,
        "list_thread_pull_requests"
            | "link_pull_requests"
            | "unlink_pull_requests"
            | "write_pull_request_guides"
    ) {
        return links(s, name, p, &t).await;
    }
    if name == "pull_request_list" {
        let mut args = pick(p, &["limit", "involvement", "query"]);
        args["state"] = json!(p["state"].as_str().unwrap_or("open"));
        args["projectId"] = json!(s.project());
        if let Some(cursor) = p.get("cursor") {
            args["cursors"] = json!({(s.project()):cursor});
        }
        let mut result = s.rpc("pullRequests.list", args).await?;
        result["nextCursor"] = result["nextCursors"][s.project()].clone();
        return Ok(result);
    }
    if name == "pull_request_create" {
        let mut input = p.clone();
        if input.get("head").is_none() && t["branch"].is_string() {
            input["head"] = t["branch"].clone();
        }
        let mut created = agent::call(&s.app, s.project(), name, &input).await?;
        created["linked"] = json!(
            change(s, "link_pull_request", tid, &created, p)
                .await
                .is_ok()
        );
        return Ok(created);
    }
    let target = point(s, p, &t).await?;
    match name {
        "link_pull_request"
        | "unlink_pull_request"
        | "watch_pull_request"
        | "unwatch_pull_request" => change(s, name, tid, &target, p).await,
        "pull_request_read" => read(s, &target, p).await,
        "read_pull_request_guide" => s.rpc("pullRequests.reviewGuide", target).await,
        "pull_request_review" => {
            s.rpc("pullRequests.submitReview", review(&target, p)?)
                .await
        }
        "pull_request_merge" | "ci_logs" | "ci_rerun" => {
            agent::call(&s.app, s.project(), name, &add(p, target)).await
        }
        "pull_request_update" => {
            let mut applied = Vec::new();
            if p.get("title").is_some() || p.get("body").is_some() {
                s.rpc(
                    "pullRequests.update",
                    add(&target, pick(p, &["title", "body"])),
                )
                .await?;
                applied.push("content");
            }
            for (key, yes, no) in [("ready", "ready", "draft"), ("state", "reopen", "close")] {
                if let Some(value) = p.get(key) {
                    s.rpc(
                        "pullRequests.runAction",
                        add(
                            &target,
                            json!({"action":if value==true||value=="open"{yes}else{no}}),
                        ),
                    )
                    .await?;
                    applied.push(key);
                }
            }
            if ["addLabels", "removeLabels", "requestReviewers"]
                .iter()
                .any(|k| p.get(*k).is_some())
            {
                agent::call(&s.app, s.project(), name, &add(p, target)).await?;
                applied.push("metadata");
            }
            ensure!(!applied.is_empty(), "No PR changes");
            Ok(json!({"updated":applied}))
        }
        "pull_request_respond" => {
            let mut args = target;
            if let Some(thread) = p.get("reviewThreadId") {
                args["threadId"] = thread.clone();
            }
            ensure!(
                p.get("body").is_some() || p.get("resolved").is_some(),
                "Missing response"
            );
            if p.get("resolved").is_some() {
                required(&args, "threadId")?;
            }
            if let Some(body) = p.get("body") {
                s.rpc(
                    if args.get("threadId").is_some() {
                        "pullRequests.replyToThread"
                    } else {
                        "pullRequests.comment"
                    },
                    add(&args, json!({"body":body})),
                )
                .await?;
            }
            if let Some(flag) = p.get("resolved") {
                s.rpc(
                    "pullRequests.setThreadResolution",
                    add(&args, json!({"resolved":flag})),
                )
                .await?;
            }
            Ok(json!({"responded":true}))
        }
        _ => anyhow::bail!("Unknown PR operation"),
    }
}
