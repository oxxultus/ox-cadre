use super::*;
use chrono::DateTime;
use std::{collections::BTreeMap, sync::Arc};
use tokio::time::timeout;

fn scan_error() -> Value {
    json!({"_tag":"AgentSessionScanError","operation":"read-projects","cause":"Could not inspect the isolated Codex profiles."})
}

pub(super) async fn call(app: App, import: bool, input: Value) -> Result<Value, Value> {
    let target = if import {
        let id = required(&input, "projectId").map_err(|_| scan_error())?;
        let missing = || json!({"_tag":"AgentSessionImportProjectNotFoundError","projectId":id});
        let cwd =
            root(&*app.store.connection().map_err(|_| scan_error())?, id).map_err(|_| missing())?;
        if input
            .get("expectedWorkspaceRoot")
            .is_some_and(|v| v != &cwd)
        {
            return Err(json!({"_tag":"AgentSessionImportProjectChangedError","projectId":id}));
        }
        crate::git::registered(&app, &cwd)
            .await
            .map_err(|_| missing())?;
        Some((id, cwd))
    } else {
        None
    };
    timeout(Duration::from_secs(60), read(&app, target))
        .await
        .map_err(|_| scan_error())?
        .map_err(|_| scan_error())
}

async fn read(app: &App, target: Option<(&str, String)>) -> Result<Value> {
    let mut groups = BTreeMap::<String, (usize, i64)>::new();
    let mut truncated = false;
    let (mut imported, mut skipped) = (0usize, 0usize);
    for agent in app
        .providers
        .iter()
        .filter(|agent| agent.driver == Driver::Codex && agent.manage_sessions)
    {
        let _slot = app.agent_slots.clone().try_acquire_owned()?;
        let lease = Arc::new(agent.sessions.clone().try_write_owned()?);
        let epoch = agent.lock()?.setup.epoch.clone();
        let work = agent.directory.join("work");
        let mut session = agent.connect(&work, false).await?;
        ensure!(
            session.authenticated().await? != Some(false),
            "Codex requires login"
        );
        let Session::Codex(client) = &mut session else {
            unreachable!()
        };
        let (list, partial) = client
            .conversations(target.as_ref().map(|(_, cwd)| cwd.as_str()))
            .await?;
        truncated |= partial;
        let Some((project, cwd)) = &target else {
            for entry in list {
                let group = groups.entry(entry.cwd).or_default();
                group.0 += 1;
                group.1 = group.1.max(entry.updated);
            }
            continue;
        };
        if list.is_empty() {
            continue;
        }
        let refreshed = session.discover(&work).await;
        agent.observe(&session, &refreshed, true, "default")?;
        refreshed?;
        let Session::Codex(client) = &mut session else {
            unreachable!()
        };
        for entry in list {
            if imported >= 100 || owner(&*app.store.connection()?, &agent, &entry.id)?.is_some() {
                skipped += 1;
                continue;
            }
            let Ok(turns) = client.history(&entry).await else {
                skipped += 1;
                continue;
            };
            let transcript = Transcript {
                instance: agent.instance.clone(),
                epoch: epoch.clone(),
                project: (*project).to_owned(),
                cwd: cwd.clone(),
                native: entry.id,
                title: entry.title,
                model: entry.model,
                turns,
            };
            if transcript.save(app.clone(), lease.clone()).await.is_ok() {
                imported += 1
            } else {
                skipped += 1
            }
        }
    }
    if target.is_some() {
        return Ok(json!({"importedCount":imported,"skippedCount":skipped}));
    }
    let projects = app.store.projects()?;
    let mut candidates = Vec::new();
    for (path, (count, last)) in groups {
        let Some(title) = Path::new(&path)
            .file_name()
            .and_then(|s| s.to_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let project = projects["projects"]
            .as_array()
            .context("No projects")?
            .iter()
            .find(|p| p["workspaceRoot"] == path && p["archivedAt"].is_null());
        let mut candidate = json!({"title":title,"path":path,"threadCount":count,"sources":["codex"],"alreadyImported":project.is_some(),
            "lastActiveAt":DateTime::from_timestamp(last,0).map(|t|t.to_rfc3339_opts(SecondsFormat::Millis,true))});
        if let Some(p) = project {
            candidate["projectId"] = p["id"].clone()
        }
        candidates.push(candidate);
    }
    candidates.sort_by(|a, b| b["lastActiveAt"].as_str().cmp(&a["lastActiveAt"].as_str()));
    Ok(
        json!({"scannedAt":Utc::now().to_rfc3339_opts(SecondsFormat::Millis,true),"candidates":candidates,"truncated":truncated}),
    )
}
