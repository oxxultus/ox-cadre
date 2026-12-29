//! Import a complete text replay in one transaction, without dispatching prompts.
use super::{Driver, Provider, Session, find};
use crate::{
    App, auth,
    command::{self, Event, required},
    rpc::ServiceReply,
    turn::{self, Progress},
};
use anyhow::{Context, Result, bail, ensure};
use chrono::{SecondsFormat, Utc};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::{collections::HashSet, path::Path, time::Duration};
use uuid::Uuid;

mod codex;
mod endpoints;
const SCAN: &str = "agentSessions.scan";
const BULK: &str = "agentSessions.import";
const LIST: &str = "server.listAcpRegistrySessions";
const IMPORT: &str = "server.importAcpRegistrySession";
const DELETE: &str = "server.deleteAcpRegistrySession";

pub fn handles(method: &str) -> bool {
    matches!(method, LIST | IMPORT | DELETE | SCAN | BULK) || endpoints::handles(method)
}

pub async fn call(
    app: App,
    access: auth::Permissions,
    tag: String,
    input: Value,
) -> Result<ServiceReply, Value> {
    let denied = |scope: &str| json!({"_tag":"EnvironmentAuthorizationError","requiredScope":scope,"message":"Missing session permission."});
    if endpoints::handles(&tag) {
        return endpoints::call(&app, access, &tag, &input)
            .await
            .map(|v| (v, None));
    }
    if !access.providers_manage {
        return Err(denied(auth::PROVIDERS_MANAGE));
    }
    if !matches!(tag.as_str(), LIST | SCAN) && !access.editable {
        return Err(denied("orchestration:operate"));
    }
    if matches!(tag.as_str(), SCAN | BULK) {
        return codex::call(app, tag == BULK, input)
            .await
            .map(|v| (v, None));
    }
    let result = tokio::time::timeout(Duration::from_secs(30), manage(&app, &tag, input)).await;
    match result {
        Ok(Ok(reply)) => Ok((reply, None)),
        _ => {
            let reason = match tag.as_str() {
                LIST => "session_list_unsupported",
                DELETE => "session_delete_failed",
                _ => "session_import_failed",
            };
            Err(
                json!({"_tag":"AcpRegistryOperationError","reason":reason,"message":"Check the provider capabilities, project folder and native session. Only complete text histories are importable. A linked session cannot be deleted."}),
            )
        }
    }
}

fn root(db: &Connection, project: &str) -> Result<String> {
    Ok(db.query_row("SELECT workspace_root FROM projection_projects WHERE project_id=?1 AND deleted_at IS NULL AND archived_at IS NULL",[project],|r|r.get(0))?)
}

fn owner(
    db: &Connection,
    agent: &Provider,
    id: &str,
) -> Result<Option<(String, String, String, String)>> {
    Ok(db.query_row("SELECT t.thread_id,t.project_id,s.binding,json_extract(t.payload_json,'$.modelSelection.model')
        FROM cadre_acp_sessions s JOIN orchestration_v2_projection_threads t ON t.thread_id=s.thread_id
        WHERE t.provider_instance_id=?1 AND s.native_id=?2 LIMIT 1",[&agent.instance,id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?)
}

fn entries(page: &Value, cwd: &str) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    let mut seen = HashSet::new();
    for item in page["sessions"].as_array().context("Missing sessions")? {
        if item["cwd"] != cwd
            || item
                .get("additionalDirectories")
                .is_some_and(|v| !v.is_null() && v.as_array().is_none_or(|paths| !paths.is_empty()))
        {
            continue;
        }
        let id = required(item, "sessionId")?;
        ensure!(
            id.len() <= 1024 && seen.insert(id) && seen.len() <= 256,
            "Invalid session page"
        );
        rows.push(json!({"sessionId":id,"cwd":cwd,"additionalDirectories":[],
            "title":item["title"].as_str().filter(|v|v.len()<=1024),
            "updatedAt":item["updatedAt"].as_str().filter(|v|v.len()<=128),"importedThreadId":null}));
    }
    Ok(rows)
}

fn next(page: &Value) -> Result<Option<&str>> {
    if page["nextCursor"].is_null() {
        return Ok(None);
    }
    Ok(Some(
        page["nextCursor"]
            .as_str()
            .filter(|v| v.len() <= 65536 && !v.is_empty())
            .context("Invalid session cursor")?,
    ))
}

async fn manage(app: &App, tag: &str, input: Value) -> Result<Value> {
    let instance = required(&input, "instanceId")?;
    let agent = find(app, instance).context("Missing provider")?;
    ensure!(
        agent.driver == Driver::AcpRegistry && agent.manage_sessions,
        "Disabled"
    );
    let project = required(&input, "projectId")?;
    let cwd = root(&*app.store.connection()?, project)?;
    let (path, _) = crate::git::registered(app, &cwd).await?;
    ensure!(path == Path::new(&cwd), "Project path changed");
    let exclusive = agent.sessions.clone().try_write_owned()?;
    let epoch = agent.lock()?.setup.epoch.clone();
    let Session::Acp(mut client) = agent.connect(&path, false).await? else {
        unreachable!()
    };
    if tag == LIST {
        let cursor = input
            .get("cursor")
            .map(|v| v.as_str().context("Invalid cursor"))
            .transpose()?;
        let page = client.list(&path, cursor).await?;
        let mut sessions = entries(&page, &cwd)?;
        let db = app.store.connection()?;
        for item in &mut sessions {
            if let Some((id, p, binding, model)) = owner(&db, &agent, required(item, "sessionId")?)?
                && p == project
                && binding == agent.workspace_binding(project, &model, &cwd, &epoch)?
            {
                item["importedThreadId"] = json!(id)
            }
        }
        let mut result = json!({"sessions":sessions,"nextCursor":null,"canLoad":client.supports_load(),"canResume":false,"canDelete":client.can_delete()});
        if let Some(cursor) = next(&page)? {
            result[if cursor.len() > 2048 {
                "longNextCursor"
            } else {
                "nextCursor"
            }] = json!(cursor);
        }
        return Ok(result);
    }
    let native = required(&input, "sessionId")?;
    ensure!(native.len() <= 1024, "Invalid native id");
    if let Some((id, p, binding, model)) = owner(&*app.store.connection()?, &agent, native)? {
        ensure!(
            tag == IMPORT
                && p == project
                && binding == agent.workspace_binding(project, &model, &cwd, &epoch)?,
            "Session already linked"
        );
        return Ok(json!({"threadId":id,"imported":false}));
    }
    // Do not trust a caller-provided path or a bare native id, even for deletion.
    let mut cursor = None;
    let mut seen = HashSet::new();
    let entry = loop {
        ensure!(seen.len() < 32, "Session too far down the list");
        let page = client.list(&path, cursor.as_deref()).await?;
        if let Some(item) = entries(&page, &cwd)?
            .into_iter()
            .find(|v| v["sessionId"] == native)
        {
            break item;
        }
        let Some(next) = next(&page)? else {
            bail!("Session not listed for this project")
        };
        ensure!(seen.insert(next.to_owned()), "Repeated cursor");
        cursor = Some(next.to_owned());
    };
    if tag == DELETE {
        {
            let db = app.store.connection()?;
            ensure!(
                root(&db, project)? == cwd && owner(&db, &agent, native)?.is_none(),
                "Session in use"
            );
        }
        client.delete(native).await?;
        return Ok(json!({"deleted":true}));
    }
    let turns = client.history(&path, native).await?;
    let model = client
        .models()
        .iter()
        .find(|m| m.selected)
        .map(|m| m.id.clone())
        .unwrap_or_else(|| "default".to_owned());
    agent.observe(&Session::Acp(client), &Ok(()), false, &model)?;
    let title = entry["title"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .unwrap_or("Imported ACP session")
        .to_owned();
    Transcript {
        instance: instance.to_owned(),
        epoch,
        project: project.to_owned(),
        cwd,
        native: native.to_owned(),
        title,
        model,
        turns,
    }
    .save(app.clone(), std::sync::Arc::new(exclusive))
    .await
}

struct Transcript {
    instance: String,
    epoch: String,
    project: String,
    cwd: String,
    native: String,
    title: String,
    model: String,
    turns: Vec<(String, String)>,
}

impl Transcript {
    // A timeout cannot release the provider lease while SQLite is still committing.
    async fn save(
        self,
        app: App,
        lease: std::sync::Arc<tokio::sync::OwnedRwLockWriteGuard<()>>,
    ) -> Result<Value> {
        tokio::task::spawn_blocking(move || {
            let _guard = lease;
            self.persist(&app)
        })
        .await?
    }

    fn persist(self, app: &App) -> Result<Value> {
        let Self {
            instance,
            epoch,
            project,
            cwd,
            native,
            title,
            model,
            turns,
        } = self;
        let agent = find(app, &instance).context("Missing provider")?;
        {
            let state = agent.lock()?;
            ensure!(
                state.setup.epoch == epoch && state.setup.allows(&agent.models, &model),
                "Provider configuration changed"
            );
        }
        let id = Uuid::new_v4().to_string();
        let binding = agent.workspace_binding(&project, &model, &cwd, &epoch)?;
        app.store.commit_thread(&id, None, |db, _| {
            ensure!(
                owner(db, &agent, &native)?.is_none() && root(db, &project)? == cwd,
                "Workspace changed"
            );
            let create = json!({
                "projectId":project, "title":title, "modelSelection":{"instanceId":instance,"model":model},
                "createdBy":"user", "creationSource":"web", "runtimeMode":"approval-required",
                "interactionMode":"default", "branch":null, "worktreePath":null
            });
            let started = Utc::now() - chrono::Duration::milliseconds((turns.len() * 2) as i64);
            let at = |offset: usize| {
                (started + chrono::Duration::milliseconds(offset as i64))
                    .to_rfc3339_opts(SecondsFormat::Millis, true)
            };
            let thread = command::create(db, &create, &id, &at(0))?;
            ensure!(thread["worktreePath"].is_null(), "Unsupported project");
            let mut events = vec![Event::new("thread.created", thread, None)];
            for (index, (user, text)) in turns.into_iter().enumerate() {
                let request = json!({
                    "type":"message.dispatch", "messageId":Uuid::new_v4(), "createdBy":"user",
                    "creationSource":"web", "text":user, "attachments":[],
                    "dispatchMode":{"type":"start_immediately"}
                });
                let now = at(index * 2);
                let (created, job) = turn::begin(db, &request, &id, &now, &instance, None, |m| m == model)?;
                let job = job.context("Unexpected queue")?;
                events.extend(created);
                events.extend(turn::advance(db, &id, &job.run, &now, Progress::Started {
                    binding: &binding, start: turn::SessionStart {
                        session: &native, driver: agent.driver.name(), sign_ins: &[],
                        steering: agent.steering(None),
                    },
                })?);
                events.extend(turn::advance(db, &id, &job.run, &at(index * 2 + 1),
                    Progress::Completed(&text))?);
            }
            Ok(events)
        })?;
        Ok(json!({"threadId":id,"imported":true}))
    }
}
