use super::*;
use crate::project::managed;
use chrono::DateTime;

pub(super) fn update(
    db: &Connection,
    agent: Option<(&crate::provider::Provider, &str)>,
    thread: &mut Value,
    input: &Value,
    now: &str,
) -> Result<()> {
    let id = required(input, "threadId")?;
    if let Some(color) = input.get("threadColor") {
        allow_only(input, &["threadColor"])?;
        if !color.is_null() {
            crate::project::metadata::validate_color(required(input, "threadColor")?)?;
        }
        thread["threadColor"] = color.clone();
        return Ok(());
    }
    allow_only(
        input,
        &[
            "title",
            "expectedEmpty",
            "regenerateTitle",
            "branch",
            "worktreePath",
            "expectedBranch",
            "expectedWorktreePath",
            "linkedPullRequest",
            "limitRecovery",
            "continuation",
        ],
    )?;
    for key in ["expectedEmpty", "regenerateTitle"] {
        ensure!(
            input.get(key).is_none_or(Value::is_boolean),
            "Invalid metadata flag"
        );
    }
    if input["expectedEmpty"] == true {
        ensure_empty(db, id, thread)?;
    }
    for (guard, field) in [
        ("expectedBranch", "branch"),
        ("expectedWorktreePath", "worktreePath"),
    ] {
        ensure!(
            input.get(guard).is_none_or(|v| *v == thread[field]),
            "Workspace changed"
        );
    }
    let mut changed = false;
    if let Some(path) = input
        .get("worktreePath")
        .filter(|v| **v != thread["worktreePath"])
    {
        let project = required(thread, "projectId")?.to_owned();
        let root:String=db.query_row("SELECT workspace_root FROM projection_projects WHERE project_id=?1 AND archived_at IS NULL AND deleted_at IS NULL",[&project],|r|r.get(0))?;
        ensure!(
            std::path::Path::new(&root) != managed::scratch(db)?,
            "Managed scratch workspace"
        );
        let folder = if path.is_null() {
            None
        } else {
            let path = required(input, "worktreePath")?;
            ensure!(
                managed::owned_worktree(db, &root, path)?,
                "Unregistered worktree"
            );
            Some(std::path::Path::new(path))
        };
        *thread = managed::relocate(db, agent, thread, now, &project, folder, &root)?.payload;
        changed = true;
    }
    if let Some(branch) = input.get("branch") {
        ensure!(
            branch.is_null()
                || branch.as_str().is_some_and(|s| !s.is_empty()
                    && !s.starts_with('-')
                    && s.len() <= 4096
                    && !s.chars().any(|c| c.is_control() || c.is_whitespace())),
            "Invalid branch"
        );
        changed |= *branch != thread["branch"];
        thread["branch"] = branch.clone();
    }
    if changed {
        thread["branchPullRequest"] = Value::Null;
    }
    ensure!(
        input.get("continuation").is_none() || changed,
        "Missing workspace change"
    );
    if let Some(pr) = input.get("linkedPullRequest") {
        if !pr.is_null() {
            ensure!(pr["projectId"] == thread["projectId"], "Wrong project");
            crate::git::change_link(
                thread,
                &json!({"type":"thread.pull-request.link","host":"github.com","repository":pr["repository"],"number":pr["number"],"url":pr["url"],"source":"manual"}),
                now,
            )?;
        }
        thread["linkedPullRequest"] = pr.clone();
    }
    if let Some(value) = input.get("limitRecovery") {
        recovery(db, thread, input, value, now)?;
    }
    if input.get("title").is_some() {
        thread["title"] = json!(required(input, "title")?);
        thread["titleRenamed"] = json!(true);
        thread["titleRegeneration"] = Value::Null;
    }
    if let Some(regenerate) = input["regenerateTitle"].as_bool() {
        thread["titleRegeneration"] = if regenerate {
            json!({"requestId":required(input,"commandId")?,"startedAt":now})
        } else {
            Value::Null
        };
    }
    ensure!(
        input["expectedEmpty"] == true
            || [
                "title",
                "branch",
                "worktreePath",
                "linkedPullRequest",
                "regenerateTitle",
                "limitRecovery"
            ]
            .iter()
            .any(|k| input.get(*k).is_some()),
        "Missing metadata"
    );
    Ok(())
}

fn recovery(
    db: &Connection,
    thread: &mut Value,
    input: &Value,
    value: &Value,
    now: &str,
) -> Result<()> {
    let previous = &thread["limitRecovery"];
    let wake = previous["snooze"] == true && thread["snoozedUntil"] == previous["resetAt"];
    let mut next = Value::Null;
    if !value.is_null() {
        let run = required(value, "runId")?;
        let reset = required(value, "resetAt")?;
        let time = DateTime::parse_from_rfc3339(reset)?;
        ensure!(db.query_row("SELECT run_id=?2 AND status='failed' FROM orchestration_v2_projection_runs WHERE thread_id=?1 ORDER BY ordinal DESC LIMIT 1",params![required(thread,"id")?,run],|r|r.get::<_,bool>(0))?,"Stale recovery");
        ensure!(
            value.get("autoResume").is_some() || value.get("snooze").is_some(),
            "Missing recovery preference"
        );
        let same = previous["runId"] == run && previous["resetAt"] == reset;
        next = json!({"requestId":required(input,"commandId")?,"runId":run,"resetAt":reset});
        for key in ["autoResume", "snooze"] {
            ensure!(
                value.get(key).is_none_or(Value::is_boolean),
                "Invalid recovery preference"
            );
            next[key] = json!(
                value[key]
                    .as_bool()
                    .unwrap_or(same && previous[key] == true)
            );
        }
        if next["snooze"] == true && time <= DateTime::parse_from_rfc3339(now)? {
            next["snooze"] = json!(false);
        }
        if next["snooze"] == true {
            thread["snoozedUntil"] = json!(reset);
            thread["snoozedAt"] = json!(now);
        }
    }
    if wake && next["snooze"] != true {
        thread["snoozedUntil"] = Value::Null;
        thread["snoozedAt"] = Value::Null;
    }
    thread["limitRecovery"] = next;
    Ok(())
}
