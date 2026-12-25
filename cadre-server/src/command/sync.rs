use super::*;

pub(crate) fn title(thread: &mut Value, input: &Value, now: &str) -> Result<()> {
    allow_only(input, &["requestId", "title", "outcome"])?;
    if thread["titleRegeneration"]["requestId"] != required(input, "requestId")? {
        return Ok(());
    }
    if input.get("title").is_some() {
        thread["title"] = json!(required(input, "title")?);
        thread["titleRenamed"] = json!(false);
    }
    if let Some(outcome) = input.get("outcome") {
        ensure!(
            matches!(
                outcome["status"].as_str(),
                Some("renamed" | "unchanged" | "failed")
            ) && outcome.get("message").is_none_or(Value::is_string),
            "Invalid title outcome"
        );
        thread["lastTitleRegeneration"] = outcome.clone();
        thread["lastTitleRegeneration"]["requestId"] = input["requestId"].clone();
        thread["lastTitleRegeneration"]["completedAt"] = json!(now);
    }
    thread["titleRegeneration"] = Value::Null;
    thread["updatedAt"] = json!(now);
    Ok(())
}

fn validate_pr(pr: &Value) -> Result<()> {
    let repo = required(pr, "repository")?;
    let number = pr["number"]
        .as_u64()
        .filter(|n| *n > 0)
        .context("Invalid pull request")?;
    ensure!(
        repo.split('/').count() == 2
            && repo.split('/').all(|s| !s.is_empty()
                && !matches!(s, "." | "..")
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))),
        "Invalid repository"
    );
    if let Some(url) = pr.get("url") {
        ensure!(
            url.as_str().is_some_and(
                |s| s.eq_ignore_ascii_case(&format!("https://github.com/{repo}/pull/{number}"))
            ),
            "Unexpected pull request URL"
        );
    }
    Ok(())
}

pub(super) fn pull_request(db: &Connection, t: &mut Value, input: &Value, now: &str) -> Result<()> {
    ensure!(t["archivedAt"].is_null(), "Inactive thread");
    if input["type"] == "thread.pull-request-link.sync" {
        allow_only(
            input,
            &["host", "repository", "number", "url", "snapshot", "stack"],
        )?;
        validate_pr(input)?;
        ensure!(input["host"] == "github.com", "Unknown host");
        let repo = required(input, "repository")?;
        let Some(link) = t["pullRequests"].as_array_mut().and_then(|links| {
            links.iter_mut().find(|l| {
                l["host"] == input["host"]
                    && l["repository"]
                        .as_str()
                        .is_some_and(|r| r.eq_ignore_ascii_case(repo))
                    && l["number"] == input["number"]
                    && l["source"] != "stack-dismissed"
            })
        }) else {
            return Ok(());
        };
        let snapshot = &input["snapshot"];
        for k in ["title", "baseBranch", "headBranch", "syncedAt"] {
            required(snapshot, k)?;
        }
        ensure!(
            matches!(
                snapshot["state"].as_str(),
                Some("open" | "closed" | "merged")
            ) && snapshot["isDraft"].is_boolean()
                && snapshot
                    .get("updatedAt")
                    .is_some_and(|v| v.is_null() || v.is_string()),
            "Invalid snapshot"
        );
        let at = chrono::DateTime::parse_from_rfc3339(required(snapshot, "syncedAt")?)?;
        if link["snapshot"]["syncedAt"]
            .as_str()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .is_some_and(|last| last > at)
        {
            return Ok(());
        }
        let stack = &input["stack"];
        if !stack.is_null() {
            ensure!(
                stack["kind"] == "native"
                    && stack["number"].as_u64().is_some()
                    && stack["layers"]
                        .as_array()
                        .is_some_and(|layers| layers.iter().all(|l| l["number"].is_u64()
                            && l["headBranch"].is_string()
                            && matches!(l["state"].as_str(), Some("open" | "closed" | "merged")))),
                "Invalid stack"
            );
            for k in ["base", "id", "url"] {
                required(stack, k)?;
            }
            ensure!(
                required(stack, "url")?.starts_with("https://github.com/"),
                "Invalid stack URL"
            );
        }
        if let Some(url) = input.get("url") {
            link["url"] = url.clone();
        }
        link["snapshot"] = snapshot.clone();
        link["stack"] = stack.clone();
        return Ok(());
    }
    allow_only(
        input,
        &[
            "projectId",
            "snapshotSequence",
            "expected",
            "linkedPullRequest",
            "branchPullRequest",
        ],
    )?;
    let expected = &input["expected"];
    let seq = input["snapshotSequence"]
        .as_u64()
        .context("Missing sequence")?;
    let current=db.query_row("SELECT EXISTS(SELECT 1 FROM projection_projects WHERE project_id=?1 AND workspace_root=?2 AND deleted_at IS NULL)
      AND NOT EXISTS(SELECT 1 FROM orchestration_events WHERE aggregate_kind='thread' AND stream_id=?3 AND sequence>?4)",
      params![required(t,"projectId")?,required(expected,"workspaceRoot")?,required(t,"id")?,seq],|row|row.get::<_,bool>(0))?;
    if !current
        || input["projectId"] != t["projectId"]
        || [
            "branch",
            "worktreePath",
            "linkedPullRequest",
            "branchPullRequest",
        ]
        .iter()
        .any(|k| expected.get(*k).is_none_or(|v| *v != t[*k]))
    {
        return Ok(());
    }
    for k in ["branchPullRequest", "linkedPullRequest"] {
        let Some(pr) = input.get(k) else { continue };
        if !pr.is_null() {
            validate_pr(pr)?;
            ensure!(
                pr["projectId"] == t["projectId"] && pr["url"].is_string(),
                "Invalid project"
            );
        }
        if k == "linkedPullRequest" {
            ensure!(!pr.is_null(), "Invalid link");
            let old = t[k].clone();
            if !old.is_null()
                && old != *pr
                && let Some(links) = t["pullRequests"].as_array_mut()
            {
                links.retain(|l| {
                    !l["watch"].is_null()
                        || !l["stack"].is_null()
                        || l["number"] != old["number"]
                        || l["repository"] != old["repository"]
                });
            }
            crate::git::change_link(
                t,
                &json!({"type":"thread.pull-request.link","host":"github.com","repository":pr["repository"],"number":pr["number"],"url":pr["url"],"source":"manual"}),
                now,
            )?;
        }
        t[k] = pr.clone();
    }
    Ok(())
}
