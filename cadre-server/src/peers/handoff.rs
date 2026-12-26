//! Moves a settled conversation. The sender stays read-only until the receiver
//! confirms its durable import. Retries always send the same bytes and transfer ID.
pub(crate) mod mcp;
mod receive;
mod scratch;
mod send;
mod targets;

pub(crate) use receive::{import, import_chat};
use send::{deliver, enqueue};
pub(crate) use targets::projects;
use targets::{choices, options};

use super::*;
use crate::{
    command::{self, Event},
    detail, turn,
};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use futures_util::{StreamExt, stream};
use rusqlite::{Connection, OptionalExtension, params};
use tokio::task::spawn_blocking;

fn fail(reason: &str, message: &str) -> Value {
    json!({"_tag":"ThreadHandoffError","reason":reason,"message":message})
}
fn refused() -> Value {
    fail(
        "refused",
        "Choose a standalone chat and a receiver that supports its message history and attachments.",
    )
}
fn missing() -> Value {
    fail(
        "not_found",
        "This chat or linked environment no longer exists.",
    )
}
fn key(v: &Value, k: &str) -> Result<String, Value> {
    required(v, k).map(str::to_owned).map_err(|_| missing())
}

pub(crate) fn writable(t: &Value) -> bool {
    let origin = &t["linkOrigin"];
    !matches!(
        t["handoff"]["state"].as_str(),
        Some("departing" | "departed" | "pending")
    ) && (origin.is_null() || origin["adopted"] == true || origin["access"] == "full-access")
}
fn eligible(t: &Value) -> bool {
    writable(t)
        && t["lineage"]["parentThreadId"].is_null()
        && t["lineage"]["workflowStep"] != true
        && [
            "forkedFrom",
            "guestShare",
            "archivedAt",
            "delegatedFrom",
            "rollbackRequestId",
        ]
        .iter()
        .all(|k| t[*k].is_null())
}
fn metadata(db: &Connection, mut t: Value, now: &str) -> Result<Vec<Event>> {
    t["updatedAt"] = json!(now);
    ensure!(db.execute("UPDATE orchestration_v2_projection_threads SET updated_at=?1,payload_json=?2 WHERE thread_id=?3 AND deleted_at IS NULL",
        params![now,t.to_string(),required(&t,"id")?])?==1,"Missing thread");
    Ok(vec![Event::new("thread.metadata-updated", t, None)])
}
async fn change(
    app: App,
    id: String,
    edit: impl FnOnce(&Connection, &mut Value, &str) -> Result<()> + Send + 'static,
) -> Result<Value, Value> {
    change_with_card(app, id, None, edit).await
}
async fn change_with_card(
    app: App,
    id: String,
    card: Option<(String, bool)>,
    edit: impl FnOnce(&Connection, &mut Value, &str) -> Result<()> + Send + 'static,
) -> Result<Value, Value> {
    spawn_blocking(move || {
        let mut result = Value::Null;
        app.store.commit_thread(&id, None, |db, now| {
            let mut t = detail::thread(db, &id)?;
            edit(db, &mut t, now)?;
            result = t["handoff"].clone();
            let mut events=metadata(db,t,now)?;
            if let Some((key,accept))=card{
                let raw:String=db.query_row("SELECT payload_json FROM orchestration_v2_projection_turn_items WHERE turn_item_id=?1 AND thread_id=?2 AND type='handoff_request' AND status='waiting'",params![key,id],|r|r.get(0))?;
                let mut item:Value=serde_json::from_str(&raw)?;
                ensure!(item["handoffStatus"]=="pending","Handoff already resolved");
                if accept{
                    item["acceptedEnvironmentId"]=result["environmentId"].clone();
                    item["acceptedLabel"]=result["label"].clone();
                    item["acceptedHandoffId"]=result["handoffId"].clone();
                }
                item["status"]=json!("completed");
                item["handoffStatus"]=json!(if accept{"accepted"}else{"declined"});
                item["updatedAt"]=json!(now);item["completedAt"]=json!(now);
                crate::turn::save_item(db,&item,false)?;
                let run=required(&item,"runId")?.to_owned();
                events.push(Event::new("turn-item.updated",item,Some(&run)));
            }
            Ok(events)
        })?;
        Ok::<_, anyhow::Error>(result)
    })
    .await
    .ok()
    .and_then(Result::ok)
    .ok_or_else(refused)
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Transfer {
    handoff_id: Uuid,
    project_id: String,
    title: String,
    selection: Value,
    label: String,
    turns: Vec<(String, String)>,
}
const MAX_TEXT: usize = 4 * 1024 * 1024;
const MAX_FILES: u64 = 16 * 1024 * 1024;
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Source {
    environment_id: String,
    thread_id: String,
    handoff_id: String,
}
impl Source {
    fn destination(&self) -> Result<String> {
        for field in [&self.environment_id, &self.thread_id, &self.handoff_id] {
            ensure!(
                !field.trim().is_empty() && field.len() <= 512 && !field.contains(char::is_control),
                "Invalid source"
            );
        }
        let hash = Sha256::digest(format!(
            "{}\n{}\n{}",
            self.environment_id, self.thread_id, self.handoff_id
        ));
        let hex = format!("{hash:x}");
        Ok(format!("thread:import:{:.32}", hex))
    }
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Message {
    role: String,
    text: String,
    created_at: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    attachments: Vec<Value>,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Import {
    source: Source,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scratch: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    project_id: String,
    title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    worktree_path: Option<String>,
    model_selection: Value,
    messages: Vec<Message>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thread_color: Option<String>,
    #[serde(default)]
    runtime_mode: Option<String>,
    #[serde(default)]
    interaction_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    continuation_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bundle: Option<crate::git::handoff::Bundle>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    subagent_branches: Vec<crate::git::handoff::Extra>,
}
fn conversation(app: &App, db: &Connection, id: &str) -> Result<Vec<Message>> {
    let mut stmt=db.prepare("SELECT m.payload_json FROM orchestration_v2_projection_turn_items i
        JOIN orchestration_v2_projection_messages m ON m.message_id=json_extract(i.payload_json,'$.messageId') AND m.thread_id=i.thread_id
        WHERE i.thread_id=?1 AND i.type IN ('user_message','assistant_message') ORDER BY i.ordinal")?;
    let mut rows = stmt.query([id])?;
    let mut messages = Vec::new();
    let (mut total, mut remaining) = (0, MAX_FILES);
    while let Some(r) = rows.next()? {
        let v: Value = serde_json::from_str(&r.get::<_, String>(0)?)?;
        ensure!(v["streaming"] == false, "Unfinished message");
        let text = v["text"].as_str().context("Missing text")?.to_owned();
        total += text.len();
        ensure!(
            messages.len() < 2000 && total <= MAX_TEXT && text.chars().count() <= 200000,
            "Conversation too large"
        );
        let mut attachments = vec![];
        for meta in v["attachments"]
            .as_array()
            .context("Invalid attachment list")?
        {
            attachments.push(app.assets.transfer(db, meta, &mut remaining)?);
        }
        messages.push(Message {
            role: required(&v, "role")?.into(),
            text,
            created_at: required(&v, "createdAt")?.into(),
            attachments,
        });
    }
    let count:usize=db.query_row("SELECT count(*) FROM orchestration_v2_projection_messages WHERE thread_id=?1 AND role IN ('user','assistant')",[id],|row|row.get(0))?;
    ensure!(count == messages.len(), "Incomplete conversation");
    Ok(messages)
}

pub async fn call(app: &App, p: Permissions, tag: &str, input: &Value) -> Result<Value, Value> {
    let id = key(input, "threadId")?;
    if tag == "threadHandoff.options" {
        return options(app, id).await;
    }
    if !p.editable {
        return Err(denied("orchestration:operate"));
    }
    let card = input["turnItemId"].as_str().map(str::to_owned);
    if card.is_some() && tag == "threadHandoff.cancel" {
        change_with_card(app.clone(), id, card.map(|k| (k, false)), |_, _, _| Ok(())).await?;
        return Ok(json!({}));
    }
    match tag {
        "threadHandoff.adopt" => {
            change(app.clone(), id, |_, t, _| {
                ensure!(t["linkOrigin"].is_object(), "Not a moved chat");
                t["linkOrigin"]["adopted"] = json!(true);
                Ok(())
            })
            .await?;
            Ok(json!({}))
        }
        "threadHandoff.cancel" => {
            let expected = input.get("handoffId").cloned();
            change(app.clone(), id, move |db, t, _| {
                let h = &t["handoff"];
                ensure!(
                    matches!(h["state"].as_str(), Some("pending" | "failed"))
                        && expected.is_none_or(|id| h["handoffId"] == id),
                    "Transfer already started"
                );
                db.execute(
                    "DELETE FROM cadre_peer_moves WHERE thread_id=?1",
                    [required(t, "id")?],
                )?;
                t.as_object_mut().unwrap().remove("handoff");
                Ok(())
            })
            .await?;
            Ok(json!({}))
        }
        "threadHandoff.start" => {
            let environment = key(input, "environmentId")?;
            let project = input.get("projectId").cloned().unwrap_or(Value::Null);
            let lease = app.peers.lease(&environment).map_err(|_| missing())?;
            let (allowed, transport) = choices(&app.peers, &lease.entry)
                .await
                .map_err(|_| missing())?;
            if !project.is_null() && !allowed.iter().any(|p| p["id"] == project) {
                return Err(fail("project_required", "Choose an available project."));
            }
            let transport = if p.file_read
                && p.git_write
                && lease.entry.link.access == "full-access"
                && app.git.as_ref().is_some_and(|g| g.write)
            {
                match transport {
                    "cadre" => "cadre+git",
                    "mcp" => "mcp+git",
                    other => other,
                }
            } else {
                transport
            };
            let label = lease.entry.link.label.clone();
            let source = key(&app.config["environment"], "label")?;
            let local = app.clone();
            let h=change_with_card(app.clone(),id.clone(),card.map(|k|(k,true)),move|db,t,now|{
                if t["handoff"]["state"]=="departing"{
                    ensure!(t["handoff"]["environmentId"]==environment&&t["handoff"]["projectId"]==project,"Cannot change destination");
                    return Ok(())
                }
                ensure!(eligible(t),"Ineligible thread");
                ensure!(scratch::folder(&local,t).is_some()==project.is_null(),"Select a destination project");
                let mut transfer=json!({"state":"pending","handoffId":Uuid::new_v4(),"label":label,"projectId":project,"environmentId":environment,"acceptedAt":now});
                if project.is_null(){transfer.as_object_mut().unwrap().remove("projectId");}
                if command::ensure_idle(db,required(t,"id")?).is_ok(){enqueue(&local,db,t,&transfer,source,transport)?}
                else{db.execute("INSERT INTO cadre_peer_moves(thread_id,body) VALUES(?1,?2)",[required(t,"id")?,transport])?;t["handoff"]=transfer}
                Ok(())
            }).await?;
            if h["state"] == "pending" {
                resume(app, id, h.clone());
                return Ok(h);
            }
            let task = tokio::spawn(deliver(app.clone(), id, h, lease));
            task.await.map_err(|_| missing())?
        }
        _ => Err(refused()),
    }
}

// Watch first, then read: a turn that finishes while the move is being queued cannot be missed.
fn resume(app: &App, id: String, h: Value) {
    let Some(mut events) = app.store.changes.as_ref().map(|v| v.subscribe()) else {
        return;
    };
    let app = app.clone();
    tokio::spawn(async move {
        loop {
            let local = app.clone();
            let thread = id.clone();
            let Ok(Ok((current, idle))) = spawn_blocking(move || {
                let db = local.store.connection()?;
                let t = detail::thread(&db, &thread)?;
                Ok::<_, anyhow::Error>((
                    t["handoff"].clone(),
                    command::ensure_idle(&db, &thread).is_ok(),
                ))
            })
            .await
            else {
                return;
            };
            if current["handoffId"] != h["handoffId"] {
                return;
            }
            if current["state"] == "departing" {
                if let Ok(lease) = app
                    .peers
                    .lease(current["environmentId"].as_str().unwrap_or_default())
                {
                    let _ = deliver(app, id, current, lease).await;
                }
                return;
            }
            if current["state"] != "pending" {
                return;
            }
            if idle {
                let source = app.config["environment"]["label"]
                    .as_str()
                    .unwrap_or("Cadre")
                    .to_owned();
                let expected = current.clone();
                let local = app.clone();
                let result = change(app.clone(), id.clone(), move |db, t, _| {
                    ensure!(t["handoff"] == expected, "Move cancelled");
                    command::ensure_idle(db, required(t, "id")?)?;
                    let transport: Option<String> = db.query_row(
                        "SELECT body FROM cadre_peer_moves WHERE thread_id=?1",
                        [required(t, "id")?],
                        |r| r.get(0),
                    )?;
                    enqueue(
                        &local,
                        db,
                        t,
                        &expected,
                        source,
                        transport.as_deref().unwrap_or("legacy"),
                    )
                })
                .await;
                if result.is_err() {
                    let _=change(app,id,move|db,t,_|{
                        ensure!(t["handoff"]==current,"Move changed");
                        db.execute("DELETE FROM cadre_peer_moves WHERE thread_id=?1",[required(t,"id")?])?;
                        t["handoff"]=json!({"state":"failed","handoffId":current["handoffId"],"environmentId":current["environmentId"],"label":current["label"],"lastError":"This conversation contains unsupported content."});
                        Ok(())
                    }).await;
                    return;
                }
                continue;
            }
            loop {
                match events.recv().await {
                    Ok(change) if change.event.as_ref().is_none_or(|v| v["threadId"] != id) => {
                        continue;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                    _ => break,
                }
            }
        }
    });
}
pub fn recover(app: &App) -> Result<()> {
    if !app.store.can_edit() {
        return Ok(());
    }
    let db = app.store.connection()?;
    let mut stmt = db.prepare("SELECT thread_id FROM cadre_peer_moves")?;
    for row in stmt.query_map([], |row| row.get::<_, String>(0))? {
        let id = row?;
        let t = detail::thread(&db, &id)?;
        resume(app, id, t["handoff"].clone());
    }
    Ok(())
}
