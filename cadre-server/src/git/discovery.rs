use super::*;

fn option(value: Option<&str>) -> Value {
    value.filter(|v| !v.trim().is_empty()).map_or_else(
        || json!({"_tag":"None"}),
        |value| json!({"_tag":"Some","value":value}),
    )
}

async fn version(git: &Git, root: &Path, gh: bool) -> Option<String> {
    let (success, bytes) = git.run(root, &["--version"], gh, 4096).await.ok()?;
    if !success {
        return None;
    }
    let line = std::str::from_utf8(&bytes).ok()?.lines().next()?;
    Some(line.split_whitespace().nth(2)?.to_owned())
}

pub(super) async fn discover(app: &App) -> Value {
    let root = Path::new(app.config["cwd"].as_str().unwrap_or_default());
    let mut vcs = json!({"kind":"git","label":"Git","implemented":true,"status":"missing","version":option(None),
        "installHint":"Configure --git-command with the absolute Git executable path.","detail":option(None)});
    let mut github = json!({"kind":"github","label":"GitHub","status":"missing","version":option(None),
        "installHint":"Configure --github-cli with the absolute gh executable path.","detail":option(None),"appSignIn":false,
        "auth":{"status":"unknown","host":option(Some("github.com")),"account":option(None),"detail":option(None)}});
    if let Some(git) = &app.git {
        if let Some(v) = version(git, root, false).await {
            vcs["status"] = json!("available");
            vcs["version"] = option(Some(&v));
            vcs["executable"] = json!(git.binary);
        }
        if let Some(path) = &git.github
            && let Some(v) = version(git, root, true).await
        {
            github["status"] = json!("available");
            if git.sign_in.is_some() {
                github["appSignIn"] = json!(true);
                github["auth"]["status"] = json!("unauthenticated");
            }
            github["version"] = option(Some(&v));
            github["executable"] = json!(path);
            if let Ok((true, bytes)) = git
                .run(
                    root,
                    &["api", "--hostname", "github.com", "user"],
                    true,
                    65536,
                )
                .await
                && let Ok(value) = serde_json::from_slice::<Value>(&bytes)
                && let Some(login) = value["login"].as_str().filter(|s| !s.trim().is_empty())
            {
                github["auth"]["status"] = json!("authenticated");
                github["auth"]["account"] = option(Some(login));
            }
        }
    }
    json!({"versionControlSystems":[vcs],"sourceControlProviders":[github]})
}
