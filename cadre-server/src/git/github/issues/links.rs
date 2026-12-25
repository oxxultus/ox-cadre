use super::*;

fn identity(input: &Value) -> Result<(&str, &str, String, String)> {
    let tracker = required(input, "tracker")?;
    let host = match tracker {
        "github" => return Ok(("github", "github.com", scope(input)?, key(input)?)),
        "jira" => "atlassian.net",
        "linear" => "linear.app",
        _ => anyhow::bail!("Unsupported issue tracker"),
    };
    let scope = required(input, "scope")?;
    let id = required(input, "key")?;
    ensure!(
        input.get("host").is_none_or(|v| v == host)
            && trackers::valid_scope(scope)
            && trackers::valid_key(scope, id),
        "Invalid issue"
    );
    Ok((tracker, host, scope.to_owned(), id.to_owned()))
}

fn link_url(input: &Value, tracker: &str, scope: &str, id: &str) -> Result<String> {
    let url = required(input, "url")?;
    if tracker == "github" {
        let canonical = format!("https://github.com/{scope}/issues/{id}");
        ensure!(
            url.eq_ignore_ascii_case(&canonical) && input["displayKey"] == format!("#{id}"),
            "Invalid GitHub link"
        );
        return Ok(canonical);
    }
    let parsed = reqwest::Url::parse(url)?;
    let host = parsed.host_str().context("Invalid tracker host")?;
    ensure!(
        url.len() <= 4096
            && url.starts_with("https://")
            && parsed.username().is_empty()
            && parsed.password().is_none()
            && parsed.port().is_none()
            && input["displayKey"] == id,
        "Invalid issue link"
    );
    let parts = parsed
        .path()
        .trim_start_matches('/')
        .split('/')
        .collect::<Vec<_>>();
    let valid = match tracker {
        "linear" => {
            host == "linear.app"
                && matches!(parts.as_slice(),[site,"issue",key,..] if trackers::valid_scope(site)&&key.eq_ignore_ascii_case(id))
        }
        "jira" => {
            host.strip_suffix(".atlassian.net")
                .is_some_and(trackers::valid_scope)
                && matches!(parts.as_slice(),["browse",key] if key.eq_ignore_ascii_case(id))
        }
        _ => false,
    };
    ensure!(valid, "Invalid issue URL");
    Ok(url.to_owned())
}

pub(crate) fn change(thread: &mut Value, input: &Value, now: &str) -> Result<()> {
    let unlink = input["type"] == "thread.issue.unlink";
    if unlink {
        crate::command::allow_only(input, &["tracker", "host", "scope", "key"])?;
    } else {
        crate::command::allow_only(
            input,
            &[
                "tracker",
                "host",
                "scope",
                "key",
                "projectId",
                "url",
                "title",
                "displayKey",
                "source",
            ],
        )?;
    }
    let (tracker, host, scope, id) = identity(input)?;
    if thread["issues"].is_null() {
        thread["issues"] = json!([]);
    }
    let links = thread["issues"]
        .as_array_mut()
        .context("Invalid issue list")?;
    let index = links.iter().position(|l| {
        l["tracker"] == tracker
            && l["host"] == host
            && l["scope"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case(&scope))
            && l["key"]
                .as_str()
                .is_some_and(|key| key.eq_ignore_ascii_case(&id))
    });
    if unlink {
        links.remove(index.context("Missing issue link")?);
    } else {
        let url = link_url(input, tracker, &scope, &id)?;
        let title = required(input, "title")?;
        let project = required(input, "projectId")?;
        ensure!(
            title.len() <= 4096
                && project.len() <= 512
                && matches!(input["source"].as_str(), Some("manual" | "agent")),
            "Invalid issue link"
        );
        let mut link = json!({"tracker":tracker,"host":host,"scope":scope,"key":id,"projectId":project,
            "url":url,"source":input["source"],"linkedAt":now,"displayKey":input["displayKey"],"title":title});
        if let Some(i) = index {
            link["linkedAt"] = links[i]["linkedAt"].clone();
            links[i] = link;
        } else {
            ensure!(links.len() < 128, "Too many linked issues");
            links.push(link);
        }
    }
    Ok(())
}

pub(super) async fn query(app: &App, input: &Value) -> Result<Value> {
    let (tracker, host, scope, id) = identity(input)?;
    let tracker = tracker.to_owned();
    let host = host.to_owned();
    let app = app.clone();
    tokio::task::spawn_blocking(move||{
        let db=app.store.connection()?;
        let mut stmt=db.prepare("SELECT t.thread_id,t.project_id,t.title,t.archived_at,
            (json_extract(t.payload_json,'$.settledAt') IS NOT NULL OR json_extract(t.payload_json,'$.settledOverride') IS 'settled')
            FROM orchestration_v2_projection_threads t WHERE t.deleted_at IS NULL AND EXISTS(
              SELECT 1 FROM json_each(t.payload_json,'$.issues') i WHERE json_extract(i.value,'$.tracker')=?3
              AND json_extract(i.value,'$.host')=?4 AND json_extract(i.value,'$.scope')=?1 COLLATE NOCASE
              AND json_extract(i.value,'$.key')=?2 COLLATE NOCASE) ORDER BY t.updated_at DESC,t.thread_id")?;
        let threads=stmt.query_map(rusqlite::params![scope,id,tracker,host],|row|Ok(json!({
            "id":row.get::<_,String>(0)?,"projectId":row.get::<_,String>(1)?,
            "title":row.get::<_,String>(2)?,"archivedAt":row.get::<_,Option<String>>(3)?,"settled":row.get::<_,bool>(4)?
        })))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(json!({"threads":threads}))
    }).await?
}
