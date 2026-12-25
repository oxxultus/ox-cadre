//! GitHub CLI operations. No GitHub App installation is shared with this server.
use super::*;

pub(super) async fn star(git: &Git, input: &Value, write: bool) -> Result<bool> {
    ensure!(
        input["provider"] == "github" && input["host"] == "github.com",
        "Unsupported forge"
    );
    ensure!(!write || git.repositories_write, "Star changes disabled");
    let raw = required(input, "repository")?;
    ensure!(
        raw.len() <= 256 && github::repository(&format!("https://github.com/{raw}"))? == raw,
        "Invalid repository"
    );
    let (ok, _) = git
        .run(
            git.worktrees.parent().context("Missing server directory")?,
            &[
                "api",
                "--hostname",
                "github.com",
                &format!("user/starred/{raw}"),
                "--method",
                if write { "PUT" } else { "GET" },
                "--silent",
            ],
            true,
            65536,
        )
        .await?;
    Ok(ok)
}

pub(super) async fn publish(app: &App, git: &Git, input: &Value) -> Result<Value> {
    ensure!(
        git.repositories_write && git.publish && git.write,
        "Publishing disabled"
    );
    ensure!(
        input["provider"] == "github"
            && input["visibility"] == "private"
            && input.get("expectedHost").is_none_or(|v| v == "github.com")
            && input.get("remoteName").is_none_or(|v| v == "origin"),
        "Only private GitHub.com origin is supported"
    );
    let ssh = match input.get("protocol").map(Value::as_str) {
        None | Some(Some("auto" | "https")) => false,
        Some(Some("ssh")) => true,
        _ => bail!("Unsupported protocol"),
    };
    let raw = required(input, "repository")?;
    let (owner, name) = raw
        .split_once('/')
        .map_or((None, raw), |(org, n)| (Some(org), n));
    ensure!(
        name.len() <= 100
            && !name.starts_with('-')
            && !name.ends_with(".git")
            && owner.is_none_or(|s| s.len() <= 39),
        "Invalid repository"
    );
    let (cwd, base) = registered(app, required(input, "cwd")?).await?;
    ensure!(
        base.is_none() && cwd.join(".git").is_dir(),
        "Expected a registered repository root"
    );
    let repo = Repo {
        git,
        cwd: &cwd,
        base: None,
    };
    let _lock = git.access.write().await;
    repo.ensure_idle(app)?;
    ensure!(
        repo.line(&["remote"]).await?.is_empty(),
        "Repository already has a remote"
    );
    let branch = repo.line(&["symbolic-ref", "--short", "HEAD"]).await?;
    repo.validate_branch(&branch).await?;
    let head = repo.head().await?;
    let viewer = repo
        .gh(&["api", "--hostname", "github.com", "user"])
        .await?;
    let login = required(&viewer, "login")?;
    let owner = owner.unwrap_or(login);
    let full = format!("{owner}/{name}");
    ensure!(
        github::repository(&format!("https://github.com/{full}"))? == full,
        "Invalid repository name"
    );
    let endpoint = if owner.eq_ignore_ascii_case(login) {
        "user/repos".to_owned()
    } else {
        format!("orgs/{owner}/repos")
    };
    let result = repo
        .gh(&[
            "api",
            "--hostname",
            "github.com",
            &endpoint,
            "--method",
            "POST",
            "-f",
            &format!("name={name}"),
            "-F",
            "private=true",
        ])
        .await?;
    let created = required(&result, "full_name")?;
    ensure!(
        created.eq_ignore_ascii_case(&full) && result["private"] == true,
        "Unexpected GitHub response"
    );
    let remote = if ssh {
        format!("git@github.com:{created}.git")
    } else {
        format!("https://github.com/{created}.git")
    };
    repo.git(&["remote", "add", "origin", &remote]).await?;
    // After creation the repository belongs to the user. Never remove it on a failed push.
    let pushed = if let Some(sha) = head {
        async {
            let (destination, setup) = repo.destination(&branch).await?;
            ensure!(destination == remote && setup, "Origin changed");
            repo.confirm(&branch, Some(&sha)).await?;
            repo.push_commit(&branch, &sha).await?;
            let _ = repo
                .git(&[
                    "branch",
                    &format!("--set-upstream-to=refs/remotes/origin/{branch}"),
                    "--",
                    &branch,
                ])
                .await;
            Ok::<_, anyhow::Error>(())
        }
        .await
        .is_ok()
    } else {
        false
    };
    git.feeds.invalidate(&cwd).await;
    git.pull_requests.lock().await.remove(&cwd);
    Ok(
        json!({"repository":clone::info(created),"remoteName":"origin","remoteUrl":remote,"branch":branch,
        "status":if pushed{"pushed"}else{"remote_added"}}),
    )
}
