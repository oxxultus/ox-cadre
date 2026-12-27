pub(crate) mod access;
mod chat_access;
pub(crate) use chat_access::ChatAccess;
mod conversation;
mod definition;
mod engine;
pub(crate) mod forward;
mod history;
mod members;
pub(crate) use members::repair_rooms;
mod hooks;
mod web_apps;
pub(crate) use web_apps::agent_action;

use crate::{App, auth::Permissions, command::required, rpc::ServiceReply};
use anyhow::{Context, Result, bail, ensure};
use chrono::Utc;
use definition::Flow;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::sync::{Notify, broadcast};
use uuid::Uuid;

pub(crate) use engine::start;
pub(crate) use hooks::hook;
fn now() -> String {
    crate::scheduled::time::iso(Utc::now())
}

pub struct Engine {
    serial: Mutex<Streams>,
}
struct Streams {
    replies: std::collections::HashMap<String, engine::RoomReply>,
    full: broadcast::Sender<Arc<Value>>,
    changes: broadcast::Sender<Arc<Value>>,
    counts: broadcast::Sender<Arc<Value>>,
    previous: Option<Arc<Value>>,
    wake: Arc<Notify>,
}
impl Engine {
    pub fn new() -> Self {
        Self {
            serial: Mutex::new(Streams {
                replies: Default::default(),
                full: broadcast::channel(8).0,
                changes: broadcast::channel(8).0,
                counts: broadcast::channel(8).0,
                previous: None,
                wake: Arc::new(Notify::new()),
            }),
        }
    }
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Streams>> {
        self.serial
            .lock()
            .map_err(|_| anyhow::anyhow!("Workflow engine unavailable"))
    }
}
impl Streams {
    fn subscribe(&mut self, initial: Value, changes: bool) -> ServiceReply {
        let feed = if changes {
            // All receivers share one baseline. Snapshot and subscription hold the writer lock.
            if self.changes.receiver_count() == 0 {
                self.previous = Some(Arc::new(initial.clone()));
            }
            self.changes.subscribe()
        } else {
            self.full.subscribe()
        };
        (initial, Some(feed))
    }
    fn publish(&mut self, db: &Connection) -> Result<()> {
        if self.counts.receiver_count() > 0 {
            let _ = self.counts.send(Arc::new(history::counts(db)?));
        }
        let changes = self.changes.receiver_count() > 0;
        if !changes {
            self.previous = None;
        }
        if !changes && self.full.receiver_count() == 0 {
            return Ok(());
        }
        let next = Arc::new(history::snapshot(db, self.previous.as_deref())?);
        if self.full.receiver_count() > 0 {
            let _ = self.full.send(next.clone());
        }
        if changes && self.previous.as_ref() != Some(&next) {
            let update = self
                .previous
                .as_ref()
                .and_then(|previous| history::diff(previous, &next))
                .map(Arc::new)
                .unwrap_or_else(|| next.clone());
            let _ = self.changes.send(update);
            self.previous = Some(next);
        }
        Ok(())
    }
    fn changed(&mut self, db: &Connection) -> Result<()> {
        self.wake.notify_one();
        self.publish(db)
    }
}

fn script(path: &str) -> Result<Value, &'static str> {
    use std::{io::Read, path::Path};
    let requested = Path::new(path);
    if !requested.is_absolute()
        || requested
            .components()
            .any(|x| matches!(x, std::path::Component::ParentDir))
    {
        return Err("invalid-path");
    }
    if requested.extension().is_none_or(|v| v != "js") {
        return Err("not-js");
    }
    let home = std::env::home_dir().ok_or("root-unavailable")?;
    let root = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| home.join(".claude"))
        .join("projects")
        .canonicalize()
        .map_err(|_| "root-unavailable")?;
    let local = requested.strip_prefix(&root).map_err(|_| "outside-root")?;
    let file = crate::files::open_asset(&root, local).map_err(|_| "not-found")?;
    let meta = file.metadata().map_err(|_| "read-failed")?;
    if !meta.is_file() {
        return Err("not-regular-file");
    }
    let mut data = vec![];
    const MAX: usize = 256 * 1024;
    file.take(MAX as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|_| "read-failed")?;
    let truncated = data.len() > MAX;
    data.truncate(MAX);
    Ok(json!({"scriptPath":path,"contents":String::from_utf8_lossy(&data),"truncated":truncated}))
}

fn denied(scope: &str) -> Value {
    json!({"_tag":"EnvironmentAuthorizationError","requiredScope":scope,"message":"Workflow permission required"})
}
fn permissions(access: Permissions, tag: &str) -> Result<(), Value> {
    match tag {
        "workflows.saveDefinition" | "workflows.deleteDefinition" | "workflows.hook"
            if !access.terminal_operate =>
        {
            Err(denied("terminal:operate"))
        }
        "workflows.answer" | "workflows.cancel" | "workflows.resume" | "workflows.start"
            if !access.editable =>
        {
            Err(denied("orchestration:operate"))
        }
        "workflows.changeWebApp" if !access.terminal_operate => Err(denied("terminal:operate")),
        "workflows.webApps" | "workflows.changeWebApp" | "workflows.getDefinition"
            if !access.file_read =>
        {
            Err(denied("filesystem:read"))
        }
        _ => Ok(()),
    }
}
pub async fn call(
    app: App,
    access: Permissions,
    current: Uuid,
    tag: String,
    input: Value,
) -> Result<ServiceReply, Value> {
    permissions(access, &tag)?;
    tokio::task::spawn_blocking(move || {
        if tag == "workflows.saveDefinition" && input.get("removeMemberId").is_some() && !access.editable {
            return Err(denied("orchestration:operate"));
        }
        let grant = crate::extensions::authorize(access);
        let authorized = grant.is_ok();
        if let Err(error) = grant && (
            tag == "workflows.start" && input["input"]["chatTools"] == true ||
            tag == "workflows.resume" && engine::load(
                &*app.store.connection().map_err(|_|denied("providers:manage"))?,
                input["runId"].as_str().unwrap_or(""),
            ).is_ok_and(|s| s["chatTools"] == true || s["automaticTools"] == true) ||
            tag == "workflows.answer" && input["name"].as_str().is_some_and(|s|s.starts_with("mcp:")) ||
            tag == "workflows.saveDefinition" && input["source"].as_str()
            .and_then(|s| serde_json::from_str::<Flow>(s).ok())
            .and_then(|f| f.access)
            .is_some_and(|a| !a.chat_tools().is_empty() || !a.disabled_connectors.is_empty())
        ) {
            return Err(error);
        }
        if tag == "orchestration.getWorkflowScript" {
            let path = input["scriptPath"].as_str().unwrap_or_default();
            return script(path).map(|v| (v, None)).map_err(|reason| {
                json!({"_tag":"OrchestrationGetWorkflowScriptError","reason":reason,"scriptPath":path})
            });
        }
        if tag=="workflows.deleteDefinition" && input["name"].as_str().and_then(conversation::kind).is_some() && !access.editable {
            return Err(denied("orchestration:operate"));
        }
        if tag=="workflows.start" && input["input"].get("miniApp").is_some() {
            if !access.file_read {return Err(denied("filesystem:read"))}
            if input["input"]["append"]==true && !access.terminal_operate {return Err(denied("terminal:operate"))}
        }
        invoke(&app,current,&tag,&input, access.file_read && access.terminal_operate, authorized)
            .map_err(|err|json!({"_tag":"WorkflowRequestError","message":err.to_string()}))
    }).await.map_err(|_|denied("orchestration:operate"))?
}

fn invoke(
    app: &App,
    current: Uuid,
    tag: &str,
    input: &Value,
    web_access: bool,
    automatic_tools: bool,
) -> Result<ServiceReply> {
    let mut streams = app.workflows.lock()?;
    if tag == "workflows.counts" {
        let value = if app.store.can_edit() {
            history::counts(&*app.store.connection()?)?
        } else {
            json!({"active":0,"total":0,"needsYou":0})
        };
        return Ok((value, Some(streams.counts.subscribe())));
    }
    if tag == "workflows.subscribe" {
        let value = if app.store.can_edit() {
            history::snapshot(&*app.store.connection()?, streams.previous.as_deref())?
        } else {
            json!({"runs":[],"questions":[],"workflows":[]})
        };
        return Ok(streams.subscribe(value, input["changes"] == true));
    }
    ensure!(app.store.can_edit(), "Workspace not writable");
    if matches!(
        tag,
        "workflows.resume" | "workflows.answer" | "workflows.cancel"
    ) {
        engine::action(app, current, tag, input, &mut streams)?;
        streams.changed(&*app.store.connection()?)?;
        return Ok((Value::Null, None));
    }
    if tag == "workflows.deleteDefinition"
        && input["name"].as_str().and_then(conversation::kind) == Some(true)
    {
        let mut delete = |check: &dyn Fn(&str) -> Result<()>| {
            let db = app.store.connection()?;
            let version = input["expectedVersion"]
                .as_i64()
                .context("Confirm group history deletion")?;
            let changes = conversation::delete_room(&db, required(input, "name")?, version, check)?;
            let mut removed = Vec::new();
            for change in changes {
                if let Some(id) = change.shell["removed"].as_str() {
                    removed.push(id.to_owned());
                }
                if let Some(sender) = &app.store.changes {
                    let _ = sender.send(Arc::new(change));
                }
            }
            streams.changed(&db)?;
            Ok(removed)
        };
        let result = match &app.terminals {
            Some(manager) => manager.with_deletion_guard(delete),
            None => delete(&|_| Ok(())),
        };
        let changes = match result {
            Ok(changes) => changes,
            Err(e) => {
                return Ok((
                    json!({"changed":false,"problems":[{"message":e.to_string()}]}),
                    None,
                ));
            }
        };
        drop(streams);
        for id in changes {
            crate::provider::forget_thread(app, &id);
        }
        return Ok((json!({"changed":true,"problems":[]}), None));
    }
    let db = app.store.connection()?;
    let res = match tag {
        "workflows.webApps" => web_apps::library(&db, input)?,
        "workflows.changeWebApp" => {
            let result = web_apps::change(&db, input)?;
            streams.publish(&db)?;
            result
        }
        "workflows.getDefinition" => definition::files(&db, true)?,
        "workflows.get" => history::get(&db, required(input, "runId")?)?,
        "workflows.about" => history::about(&db, input)?,
        "workflows.hook" => definition::hook_path(&db, input)?,
        "workflows.start" => {
            let name = required(input, "name")?;
            let req = required(input, "requestId")?;
            ensure!(definition::valid_id(req), "Invalid request ID");
            let id = engine::start_manual(
                &db,
                name,
                &input["input"],
                &format!("manual:{name}:{req}"),
                web_access,
                automatic_tools,
            )?;
            streams.changed(&db)?;
            json!({"runId":id})
        }
        "workflows.saveDefinition" | "workflows.deleteDefinition" => {
            match definition::change(&db, input, tag == "workflows.deleteDefinition") {
                Ok(interrupted) => {
                    streams.changed(&db)?;
                    drop(db);
                    engine::stop_steps(app, &mut streams, &interrupted)?;
                    return Ok((json!({"changed":true,"problems":[]}), None));
                }
                Err(e) => json!({"changed":false,"problems":[{"message":e.to_string()}]}),
            }
        }
        _ => bail!("Unsupported workflow action"),
    };
    Ok((res, None))
}

// Only the current project's manual workflows are editable through a chat turn. Enabling
// unattended triggers and answering human gates stay explicit client actions.
pub(crate) fn for_chat(app: &App, project: &str, model: &Value, args: &Value) -> Result<Value> {
    ensure!(
        !project.is_empty() && app.store.can_edit(),
        "Select a writable project"
    );
    let mut streams = app.workflows.lock()?;
    let db = app.store.connection()?;
    let out = chat_request(&db, project, model, args)?;
    if matches!(args["action"].as_str(), Some("start" | "save")) {
        streams.changed(&db)?;
    }
    Ok(out)
}
fn chat_request(db: &Connection, project: &str, model: &Value, args: &Value) -> Result<Value> {
    let action = required(args, "action")?;
    if action == "list" {
        let mut list = definition::files(db, false)?;
        list.as_array_mut()
            .unwrap()
            .retain(|f| f["projectId"] == project);
        return Ok(list);
    }
    let name = required(args, "name")?;
    if conversation::kind(name).is_some() {
        ensure!(action == "start", "Manage agent profiles in Agents");
        ensure!(
            args["input"].get("miniApp").is_none()
                && args["input"].get("projectId").is_none_or(|p| p == project),
            "Use the current project"
        );
    }
    let existing: Option<String> = db
        .query_row(
            "SELECT source FROM cadre_flow_definitions WHERE name=?1",
            [name],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(source) = existing.as_deref() {
        let flow: Flow = serde_json::from_str(source)?;
        ensure!(flow.project_id == project, "Unknown workflow");
        if action == "read" {
            return Ok(serde_json::from_str(source)?);
        }
        ensure!(
            matches!(flow.trigger, definition::Trigger::Manual),
            "Automatic workflows are managed in the editor"
        );
    } else {
        ensure!(action == "save", "Unknown workflow")
    }
    let out = match action {
        "save" => {
            let mut steps = args["steps"].clone();
            for step in steps.as_array_mut().context("Missing steps")? {
                if step["kind"] == "agent" && step["modelSelection"].is_null() {
                    step["modelSelection"] = model.clone()
                }
            }
            let flow: Flow = serde_json::from_value(
                json!({"projectId":project,"title":args["title"],"steps":steps}),
            )?;
            let source = serde_json::to_string(&flow)?;
            definition::change(db, &json!({"name":name,"source":source}), false)?;
            json!({"saved":name})
        }
        "start" => {
            let key = required(args, "requestId")?;
            ensure!(definition::valid_id(key), "Invalid request ID");
            json!({"runId":engine::create(db,name,&args["input"],&format!("chat:{project}:{name}:{key}"))?})
        }
        _ => bail!("Unsupported workflow operation"),
    };

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn chat_workflows_keep_project_scope_and_manual_triggers() -> Result<()> {
        let root = tempfile::tempdir()?;
        let store = crate::store::Store::editable(&root.path().canonicalize()?)?;
        let db = store.connection()?;
        db.execute_batch("INSERT INTO projection_projects(project_id,title,workspace_root,scripts_json,created_at,updated_at)
            VALUES('p','project','/tmp','[]','2026-01-01','2026-01-01');")?;
        let model = json!({"instanceId":"devReplay","model":"demo"});
        let request = |project: &str, args: Value| chat_request(&db, project, &model, &args);
        let save = json!({"name":"verify","action":"save","title":"Check","steps":[{"kind":"agent","id":"a","name":"review","prompt":"Review changes"}]});
        request("p", save.clone())?;
        let read = json!({"name":"verify","action":"read"});
        let flow = request("p", read.clone())?;
        assert_eq!(flow["steps"][0]["modelSelection"], model);
        assert_eq!(flow["trigger"]["type"], "manual");
        assert!(request("other", read).is_err());
        assert!(request("other", save).is_err());
        let start = json!({"action":"start","name":"verify","requestId":"repeat"});
        assert!(request("other", start.clone()).is_err());
        assert_eq!(request("p", start.clone())?, request("p", start)?);
        assert!(request("p", json!({"action":"answer","name":"verify"})).is_err());
        Ok(())
    }
    #[test]
    fn agent_conversation_is_bound_to_its_version_and_its_room() -> Result<()> {
        let root = tempfile::tempdir()?;
        let store = crate::store::Store::editable(&root.path().canonicalize()?)?;
        let db = store.connection()?;
        db.execute_batch("INSERT INTO projection_projects(project_id,title,workspace_root,scripts_json,created_at,updated_at)
            VALUES('p','project','/tmp','[]','2026-01-01','2026-01-01');")?;
        let model = json!({"instanceId":"devReplay","model":"demo"});
        let a = json!({"kind":"agent","name":"Alpha","id":"a","after":[],"modelSelection":model,"prompt":"Review"});
        let b = json!({"kind":"agent","name":"Beta","id":"b","after":["a"],"modelSelection":model,"prompt":"Test"});
        let room = format!("cadre-room-{}", Uuid::new_v4());
        let other = format!("cadre-agent-{}", Uuid::new_v4());
        let save = |name: &str, steps: Value| {
            let title = if steps.as_array().unwrap().len() == 1 {
                steps[0]["name"].clone()
            } else {
                json!("Agents")
            };
            definition::change(
                &db,
                &json!({"name":name,"source":json!({"title":title,"projectId":"p","steps":steps}).to_string()}),
                false,
            )
        };
        let send = |name: &str, version: i64, key: &str, rounds: u32| {
            engine::create(
                &db,
                name,
                &json!({"version":version,"message":"hello","rounds":rounds}),
                key,
            )
        };
        assert!(save(&room, json!([a])).is_err());
        let mut a = a;
        a["prompt"] = json!("");
        let mut b = b;
        a["id"] = json!(format!("cadre-agent-{}", Uuid::new_v4()));
        b["id"] = json!(format!("cadre-agent-{}", Uuid::new_v4()));
        save(a["id"].as_str().unwrap(), json!([a]))?;
        let va = definition::revision(&db)?;
        b["after"] = json!([]);
        save(b["id"].as_str().unwrap(), json!([b]))?;
        let vb = definition::revision(&db)?;
        b["after"] = json!([a["id"]]);
        save(&room, json!([a, b]))?;
        let v = definition::revision(&db)?;
        assert!(send(&room, v + 1, "wrong", 1).is_err());
        assert!(send(&room, v, "limit", 3).is_err());
        let id = send(&room, v, "first", 2)?;
        assert_eq!(id, send(&room, v, "first", 2)?);
        let mut debate = engine::load(&db, &id)?;
        assert_eq!(debate["roomChat"], true);
        let flow: Flow = serde_json::from_value(debate["definition"].clone())?;
        assert_eq!(
            web_apps::chat_author(&debate),
            Some(flow.steps[2].id.as_str())
        );
        assert!(engine::rendered(&debate, &flow.steps[0]).contains("opening"));
        assert_eq!(flow.steps.len(), 3);
        assert_eq!(debate["speakers"][2]["name"], a["id"]);
        debate["steps"] = json!([{"id":a["id"],"name":"Alpha","result":"physical AI: field trial A"},{"id":b["id"],"name":"Beta","result":"revised estimate"}]);
        let response = engine::rendered(&debate, &flow.steps[1]);
        assert!(response.contains("field trial A") && response.contains("challenge"));
        let last = engine::rendered(&debate, &flow.steps[2]);
        assert!(last.contains("revised estimate") && last.contains("unresolved"));
        assert!(send(&room, v, "concurrent", 1).is_err());
        let mut state = engine::load(&db, &id)?;
        assert_eq!(
            state["definition"]["steps"][2]["after"],
            json!([a["id"], b["id"]])
        );
        state["run"]["status"] = json!("completed");
        state["steps"] = json!([{"name":"Beta","result":"room only","status":"completed"}]);
        engine::save(&db, &mut state)?;
        let routed = |name: &str, key: &str, input: Value| -> Result<Value> {
            let id = engine::create(&db, name, &input, key)?;
            let mut state = engine::load(&db, &id)?;
            state["run"]["status"] = json!("cancelled");
            engine::save(&db, &mut state)?;
            Ok(state)
        };
        let project_task = routed(
            &room,
            "project",
            json!({"version":v,"message":"work","projectTask":true}),
        )?;
        assert_eq!(project_task["roomChat"], false);
        assert_eq!(project_task["input"], json!([]));
        let private = a["id"].as_str().unwrap();
        let request = json!({"version":va,"message":"a timer","createWebApp":true});
        assert!(engine::create(&db, private, &request, "no-access").is_err());
        let app_id = engine::start_manual(&db, private, &request, "create", true, false)?;
        let mut app_chat = engine::load(&db, &app_id)?;
        assert_eq!(app_chat["roomChat"], true);
        let mut prompt = String::new();
        web_apps::instructions(&db, &app_chat, private, &mut prompt)?;
        assert!(prompt.contains("Create mini app") && !prompt.contains("Prefer cadre_mini_app"));
        app_chat["run"]["status"] = json!("cancelled");
        engine::save(&db, &mut app_chat)?;
        let chat = routed(private, "direct", json!({"version":va,"message":"hello"}))?;
        assert_eq!(chat["roomChat"], true);
        assert_eq!(chat["group"], false);
        let project = routed(
            private,
            "direct-project",
            json!({"version":va,"message":"work","projectTask":true}),
        )?;
        assert_eq!(project["roomChat"], false);
        let parallel = routed(
            &room,
            "parallel",
            json!({"message":"both","version":v,"rounds":2,"parallel":true}),
        )?;
        let nodes = &parallel["definition"]["steps"];
        assert_eq!(web_apps::chat_author(&parallel), a["id"].as_str());
        let mut reviewer = String::new();
        web_apps::instructions(&db, &parallel, b["id"].as_str().unwrap(), &mut reviewer)?;
        assert!(!reviewer.contains("```cadre-app"));
        assert_eq!(
            web_apps::plain_reply("Review\n```cadre-app\n{}\n```"),
            "Review"
        );
        assert_eq!(nodes[1]["after"], json!([]));
        assert_eq!(nodes[2]["after"], json!([a["id"], b["id"]]));
        assert_eq!(nodes[2]["after"], nodes[3]["after"]);
        let single = routed(
            &room,
            "one",
            json!({"message":"one","version":v,"recipientId":b["id"]}),
        )?;
        assert_eq!(single["definition"]["steps"].as_array().unwrap().len(), 1);
        assert_eq!(single["speakers"][0]["name"], b["id"]);
        assert!(
            routed(
                &room,
                "invalid",
                json!({"message":"no","version":v,"recipientId":other})
            )
            .is_err()
        );
        let ask = |id: &Value, v: i64| {
            routed(
                a["id"].as_str().unwrap(),
                "ask",
                json!({"message":"check","version":va,"askAgentId":id,"askAgentVersion":v}),
            )
        };
        assert!(ask(&a["id"], va).is_err());
        assert!(ask(&b["id"], vb + 1).is_err());
        let handoff = ask(&b["id"], vb)?;
        assert_eq!(handoff["roomChat"], true);
        assert_eq!(web_apps::chat_author(&handoff), Some("requested-agent"));
        assert_eq!(handoff["speakers"][1]["name"], b["id"]);
        assert_eq!(handoff["speakers"][2]["name"], a["id"]);
        assert_eq!(
            handoff["definition"]["steps"][2]["after"],
            json!([a["id"], "requested-agent"])
        );
        let next = engine::load(&db, &send(&room, v, "next", 1)?)?;
        assert_eq!(next["input"][0][1]["reply"], "room only");
        let mut third = a.clone();
        third["name"] = json!("ＡLPHA");
        assert!(
            save(&other, json!([third]))
                .unwrap_err()
                .to_string()
                .contains("Name already in use")
        );
        third["name"] = json!("검토 담당");
        save(&other, json!([third]))?;
        assert!(conversation::check_name(&db, &room, "  검토  담당 ").is_err());
        third["name"] = json!("beta");
        assert!(save(&other, json!([third])).is_err());
        let v2 = definition::revision(&db)?;
        let isolated = engine::load(&db, &send(&other, v2, "separate", 1)?)?;
        assert_eq!(isolated["input"], json!([]));
        assert_eq!(history::get(&db, &id)?["agentMessage"], "hello");
        db.execute_batch("INSERT INTO projection_projects(project_id,title,workspace_root,scripts_json,created_at,updated_at) VALUES('q','second','/tmp','[]','2026-01-01','2026-01-01');")?;
        let agent = a["id"].as_str().unwrap();
        let share = |all: bool, project: &str, grant: &str| -> Result<i64> {
            let access = json!({"allProjects":all,"projectIds":[project],"board":grant,"notes":"off","tools":{"q":["cadre"]}});
            let source = json!({"title":"Alpha","steps":[a],"projectId":"p","access":access});
            definition::change(
                &db,
                &json!({"name":agent,"source":source.to_string()}),
                false,
            )?;
            definition::revision(&db)
        };
        let v3 = share(false, "q", "read")?;
        assert!(send(&room, v, "removed", 1).is_err());
        assert!(send(agent, v3, "wrong-project", 1).is_err());
        let post = |version: i64, append: bool| {
            engine::create(
                &db,
                agent,
                &json!({"projectId":"q","miniApp":"board","appRevision":0,"append":append,"version":version,"message":"demo"}),
                "app",
            )
        };
        assert!(post(v3, true).is_err());
        let v4 = share(true, "p", "write")?;
        let app_id = post(v4, true)?;
        let mut state = engine::load(&db, &app_id)?;
        assert_eq!(state["run"]["tags"], json!(["q"]));
        let thread = json!({"projectId":"q","agentProfile":{"name":agent,"projectId":"q"},"providerInstanceId":"devReplay"});
        assert_eq!(access::switches(&db, &thread)?["agentTools"], Value::Null);
        state["run"]["status"] = json!("completed");
        state["run"]["result"] = json!("Verify update");
        engine::save(&db, &mut state)?;
        engine::save(&db, &mut state)?;
        assert_eq!(
            access::list(&db)?["q"]["board"]["body"],
            "- [ ] Verify update"
        );
        let other_project = engine::load(&db, &send(agent, v4, "p-again", 1)?)?;
        assert_eq!(other_project["input"], json!([]));
        share(false, "p", "off")?;
        assert!(access::switches(&db, &thread).is_err());
        let delete = |version| conversation::delete_room(&db, &room, version, &|_| Ok(()));
        assert!(delete(v).is_err());
        let mut finished = next;
        finished["run"]["status"] = json!("cancelled");
        engine::save(&db, &mut finished)?;
        assert!(delete(v + 1).is_err());
        assert_eq!(history::get(&db, &id)?["agentMessage"], "hello");
        delete(v)?;
        assert!(history::get(&db, &id).is_err());
        assert!(engine::load(&db, required(&finished["run"], "runId")?).is_err());
        assert!(engine::load(&db, required(&isolated["run"], "runId")?).is_ok());
        assert!(send(&room, v, "first", 1).is_err());
        Ok(())
    }

    #[test]
    fn agents_only_use_connectors_for_authorized_chat() -> Result<()> {
        let root = tempfile::tempdir()?;
        let store = crate::store::Store::editable(&root.path().canonicalize()?)?;
        let db = store.connection()?;
        let name = format!("cadre-agent-{}", Uuid::new_v4());
        let source = json!({"title":"Solo","projectId":"","steps":[{"kind":"agent","id":name,"name":"Solo","after":[],"modelSelection":{"instanceId":"devReplay","model":"demo"}}],
          "access":{"allProjects":false,"projectIds":[],"board":"off","notes":"off","tools":{"":["mcp:mail:example"]}}});
        definition::change(
            &db,
            &json!({"name":name,"source":source.to_string()}),
            false,
        )?;
        let version = definition::revision(&db)?;
        let input = json!({"version":version,"message":"private lookup","chatTools":true});
        assert!(engine::create(&db, &name, &input, "scheduled:1").is_err());
        for key in [
            "projectTask",
            "createWebApp",
            "recipientId",
            "webAppId",
            "askAgentId",
        ] {
            let mut invalid = input.clone();
            invalid[key] = json!(true);
            assert!(engine::create(&db, &name, &invalid, "manual:1").is_err());
        }
        assert!(engine::start_manual(&db, &name, &input, "manual:1", true, true).is_err());
        for (permitted, delivery) in [(false, "manual:2"), (true, "manual:3")] {
            let id = engine::start_manual(
                &db,
                &name,
                &json!({"version":version,"message":"hello"}),
                delivery,
                true,
                permitted,
            )?;
            let mut state = engine::load(&db, &id)?;
            assert_eq!(state["automaticTools"], permitted);
            assert_ne!(state["chatTools"], true);
            engine::finish(&mut state, "completed");
            engine::save(&db, &mut state)?;
        }
        Ok(())
    }

    #[test]
    fn group_leadership_and_removal_preserve_speakers_and_history() -> Result<()> {
        let root = tempfile::tempdir()?;
        let store = crate::store::Store::editable(&root.path().canonicalize()?)?;
        let db = store.connection()?;
        db.execute_batch("INSERT INTO projection_projects(project_id,title,workspace_root,scripts_json,created_at,updated_at)
            VALUES('p','project','/tmp','[]','2026-01-01','2026-01-01');")?;
        let mut members = vec![];
        let save = |name: &str, title: &str, steps: &[Value]| {
            let source = json!({"title":title,"projectId":"p","steps":steps}).to_string();
            definition::change(&db, &json!({"name":name,"source":source}), false)?;
            definition::revision(&db)
        };
        let mut ids = Vec::new();
        for name in ["Ada", "Bo", "Cam"] {
            let id = format!("cadre-agent-{}", Uuid::new_v4());
            let mut member = json!({"kind":"agent","name":name,"id":id,"after":[],"modelSelection":{"instanceId":"devReplay","model":"demo"}});
            save(&id, name, std::slice::from_ref(&member))?;
            member["after"] = json!(ids);
            ids.push(id);
            members.push(member);
        }
        let room = format!("cadre-room-{}", Uuid::new_v4());
        let pair = format!("cadre-room-{}", Uuid::new_v4());
        save(&pair, "Pair", &members[..2])?;
        let version = save(&room, "Team", &members)?;
        let send = |version, key: &str| {
            engine::create(
                &db,
                &room,
                &json!({"version":version,"message":"debate","rounds":2}),
                key,
            )
        };
        let run = send(version, "one")?;
        let mut s = engine::load(&db, &run)?;
        let mut flow: Flow = serde_json::from_value(s["definition"].clone())?;
        assert!(engine::rendered(&s, &flow.steps[0]).contains("assign a specific question"));
        s["steps"] = json!([{"id":ids[0],"name":"Ada","status":"completed","result":"@Cam, why?"}]);
        conversation::handoff(&mut s, &mut flow)?;
        for (i, idx) in [0, 2, 1, 2, 1, 0].into_iter().enumerate() {
            assert_eq!(s["speakers"][i]["name"], ids[idx]);
            assert_eq!(flow.steps[i].after.len(), i);
            assert!(
                flow.steps[i]
                    .name
                    .starts_with(members[idx]["name"].as_str().unwrap())
            );
        }
        s["steps"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":ids[2],"status":"running","messageId":"in-flight"}));
        engine::save(&db, &mut s)?;
        let drop_agent = |i: usize| definition::change(&db, &json!({"name":ids[i]}), true);
        let kick = |member: &str, rev: i64| {
            definition::change(
                &db,
                &json!({"name":room,"source":"","expectedVersion":rev,"removeMemberId": member}),
                false,
            )
        };
        assert!(kick(&ids[2], version - 1).is_err());
        assert_eq!(kick(&ids[2], version)?[0]["messageId"], "in-flight");
        assert!(kick(&ids[1], version).is_err());
        assert!(kick(&ids[2], definition::revision(&db)?).is_err());
        assert!(access::profile(&db, &ids[2], "p").is_ok());
        assert_eq!(access::profile(&db, &pair, "p")?.0.steps.len(), 2);
        let mut s = engine::load(&db, &run)?;
        assert_eq!(s["steps"].as_array().unwrap().len(), 1);
        assert_eq!(s["speakers"].as_array().unwrap().len(), 3);
        assert_eq!(s["speakers"][2]["name"], ids[0]);
        assert_eq!(s["speakers"][1]["name"], ids[1]);
        assert_eq!(s["definition"]["steps"][1]["after"], json!([ids[0]]));
        kick(&ids[0], definition::revision(&db)?)?;
        assert_eq!(access::profile(&db, &room, "p")?.0.steps[0].id, ids[1]);
        assert_eq!(access::profile(&db, &pair, "p")?.0.steps[0].id, ids[0]);
        let room_version = definition::revision(&db)?;
        drop_agent(0)?;
        s = engine::load(&db, &run)?;
        assert_eq!(s["steps"][0]["result"], "@Cam, why?");
        assert_eq!(
            s["speakers"].as_array().unwrap().last().unwrap()["name"],
            ids[1]
        );
        s["run"]["status"] = json!("completed");
        engine::save(&db, &mut s)?;
        assert!(send(version, "stale").is_err());
        let v = definition::revision(&db)?;
        for group in [&room, &pair] {
            let (d, rev) = access::profile(&db, group, "p")?;
            assert_eq!(rev, if group == &room { room_version } else { v });
            assert_eq!(d.steps.len(), 1);
            assert_eq!(d.steps[0].id, ids[1]);
            assert!(d.steps[0].after.is_empty());
        }
        let single = send(room_version, "next")?;
        let next = engine::load(&db, &single)?;
        assert_eq!(next["input"][0][1]["reply"], "@Cam, why?");
        assert_eq!(next["definition"]["steps"].as_array().unwrap().len(), 1);
        assert_eq!(next["discussion"], false);
        drop_agent(1)?;
        assert_eq!(engine::load(&db, &single)?["run"]["status"], "cancelled");
        assert!(send(definition::revision(&db)?, "empty").is_err());
        assert_eq!(history::get(&db, &run)?["agentMessage"], "debate");
        Ok(())
    }
}
