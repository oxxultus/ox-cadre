//! One loopback endpoint per provider session. A request belongs to the active
//! turn and its live caller. Only the card and its disposition enter the event log.
pub(crate) mod bridge;
pub(crate) mod mcp;
pub(crate) use bridge::review_target;
pub(crate) mod output;
mod tasks;
use crate::{
    App,
    auth::{self, Permissions},
    command::{Event, required},
    settings, turn,
};
use anyhow::{Context, Result, ensure};
pub(crate) use mcp::Session;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio::sync::oneshot;

#[derive(Default)]
pub struct Requests(
    Mutex<HashMap<String, Arc<Card>>>,
    Mutex<HashMap<String, bridge::Deferred>>,
);
struct Run {
    session: uuid::Uuid,
    lease: Arc<()>,
    thread: String,
    id: String,
    files: Mutex<Vec<tempfile::NamedTempFile>>,
    secret_refs: Mutex<std::collections::HashMap<String, String>>,
}
struct Card {
    run: Arc<Run>,
    item: Value,
    reply: tokio::sync::Mutex<Option<oneshot::Sender<Value>>>,
}
fn field(kind: &str) -> &'static str {
    match kind {
        "secret_request" => "secretStatus",
        "feedback_request" => "feedbackStatus",
        _ => "linkStatus",
    }
}
fn close(db: &Connection, mut item: Value, now: &str, answer: &Value) -> Result<Event> {
    let kind = required(&item, "type")?.to_owned();
    let id = required(&item, "id")?;
    let run = required(&item, "runId")?.to_string();
    ensure!(db.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_turn_items WHERE turn_item_id=?1 AND status='waiting' AND run_id=?2)",params![id,run],|r|r.get::<_,bool>(0))?,"Resolved request");
    let status = required(answer, "status")?;
    if status == "sent" {
        db.execute(
            "INSERT INTO cadre_agent_feedback(report_id,submitted_at,preview) VALUES(?1,?2,?3)",
            params![id, now, item["preview"].to_string()],
        )?;
    }
    item[field(&kind)] = json!(status);
    item["status"] = json!(match status {
        "cancelled" => "cancelled",
        "failed" => "failed",
        _ => "completed",
    });
    item["updatedAt"] = json!(now);
    item["completedAt"] = json!(now);
    if status == "linked" {
        item["linkedEnvironmentId"] = answer["environmentId"].clone();
        item["linkedLabel"] = answer["label"].clone();
        item["linkedAccess"] = answer["access"].clone();
    } else if status == "failed" {
        item["failure"] = answer["failure"].clone()
    }
    turn::save_item(db, &item, false)?;
    Ok(Event::new("turn-item.updated", item, Some(&run)))
}
pub(crate) fn cancel(db: &Connection, run: &str, now: &str, events: &mut Vec<Event>) -> Result<()> {
    let mut stmt=db.prepare_cached("SELECT payload_json FROM orchestration_v2_projection_turn_items WHERE run_id=?1 AND status='waiting' AND type IN ('secret_request','link_request','feedback_request')")?;
    let rows = stmt
        .query_map([run], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for row in rows {
        events.push(close(
            db,
            serde_json::from_str(&row)?,
            now,
            &json!({"status":"cancelled"}),
        )?)
    }
    Ok(())
}

struct Registration(App, String);
impl Drop for Registration {
    fn drop(&mut self) {
        let app = self.0.clone();
        let Some(cards) = &app.requests else { return };
        let card = cards
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.1);
        if let Some(card) = card
            && card.reply.try_lock().is_ok_and(|g| g.is_some())
        {
            tokio::task::spawn_blocking(move || {
                let _ = app.store.commit_thread(&card.run.thread, None, |db, now| {
                    Ok(vec![close(
                        db,
                        card.item.clone(),
                        now,
                        &json!({"status":"cancelled"}),
                    )?])
                });
            });
        }
    }
}
fn register(
    app: App,
    run: Arc<Run>,
    spec: Value,
) -> Result<(Registration, oneshot::Receiver<Value>)> {
    let pending = app.requests.as_ref().context("Agent cards disabled")?;
    let mut entries = pending.0.lock().unwrap_or_else(|e| e.into_inner());
    ensure!(
        entries.len() < 64 && !entries.values().any(|e| e.run.id == run.id),
        "Another request is open"
    );
    let mut item = Value::Null;
    app.store.commit_thread(&run.thread, None, |db, now| {
        ensure!(
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM cadre_acp_active WHERE thread_id=?1 AND run_id=?2)",
                params![run.thread, run.id],
                |r| r.get::<_, bool>(0)
            )?,
            "Turn ended"
        );
        item = turn::new_item(db, &run.thread, &run.id, now)?;
        item.as_object_mut()
            .unwrap()
            .extend(spec.as_object().context("Missing request")?.clone());
        item[field(required(&spec, "type")?)] = json!("pending");
        item["status"] = json!("waiting");
        item["completedAt"] = Value::Null;
        turn::save_item(db, &item, true)?;
        Ok(vec![Event::new(
            "turn-item.updated",
            item.clone(),
            Some(&run.id),
        )])
    })?;
    let id = required(&item, "id")?.to_owned();
    let (tx, rx) = oneshot::channel();
    entries.insert(
        id.clone(),
        Arc::new(Card {
            run,
            item,
            reply: tokio::sync::Mutex::new(Some(tx)),
        }),
    );
    drop(entries);
    Ok((Registration(app, id), rx))
}
pub fn handles(tag: &str) -> bool {
    matches!(
        tag,
        "secrets.answerRequest" | "agentFeedback.answerRequest" | "peerLinks.answerRequest"
    )
}
pub async fn answer(app: &App, p: Permissions, tag: &str, v: &Value) -> Result<Value, Value> {
    let (kind, name, scope) = match tag {
        "secrets.answerRequest" => ("secret_request", "SecretRequestError", None),
        "agentFeedback.answerRequest" => ("feedback_request", "AgentFeedbackRequestError", None),
        _ => ("link_request", "PeerLinkRequestError", Some("access:write")),
    };
    let fail = |reason: &str| json!({"_tag":name,"reason":reason});
    if !if scope.is_some() {
        p.access_write
    } else {
        p.editable
    } {
        return Err(
            json!({"_tag":"EnvironmentAuthorizationError","requiredScope":scope.unwrap_or("orchestration:operate"),"message":"Missing permission to answer this request."}),
        );
    }
    let card = app
        .requests
        .as_ref()
        .and_then(|r| r.0.lock().ok()?.get(v["turnItemId"].as_str()?).cloned())
        .filter(|c| v["threadId"] == c.run.thread && c.item["type"] == kind)
        .ok_or_else(|| fail("not_found"))?;
    let mut guard = card
        .reply
        .try_lock()
        .map_err(|_| fail("already_answered"))?;
    let sender = guard
        .as_ref()
        .filter(|s| !s.is_closed())
        .ok_or_else(|| fail("already_answered"))?;
    let answer = &v["answer"];
    let mut files = Vec::new();
    let mut refs = std::collections::HashMap::new();
    let result = match (kind, answer["type"].as_str()) {
        ("feedback_request", _) if answer == "decline" => json!({"status":"declined"}),
        ("feedback_request", _) if answer == "send" => {
            if !app.settings.feedback_enabled() {
                return Err(fail("feedback_off"));
            }
            json!({"status":"sent","destination":"local"})
        }
        ("feedback_request", _) => return Err(fail("record_failed")),
        (_, Some("decline")) => json!({"status":"declined"}),
        ("secret_request", Some("save" | "reference")) => {
            let (value, created) = secrets(app, p, &card.item, answer, &mut refs).await?;
            files = created;
            value
        }
        ("link_request", Some("link" | "use-existing")) => {
            let linked = if answer["type"] == "use-existing" {
                crate::peers::existing(app, &answer["environmentId"])
            } else {
                let mut input = json!({"url":answer["urls"][0],"alternateUrls":answer["urls"],"access":answer["access"],"pairingCode":answer["pairingCode"]});
                if let Some(id) = answer.get("environmentId") {
                    input["expectedEnvironmentId"] = id.clone()
                }
                crate::peers::call(app, p, "peerLinks.link", &input).await
            };
            match linked {
                Ok(link) => {
                    json!({"status":"linked","environmentId":link["environmentId"],"label":link["label"],"access":link["access"]})
                }
                Err(e) => json!({"status":"failed","failure":e["message"]}),
            }
        }
        _ => {
            return Err(fail(if kind == "secret_request" {
                "fields_mismatch"
            } else {
                "record_failed"
            }));
        }
    };
    if sender.is_closed() {
        return Err(fail("not_found"));
    }
    app.store
        .commit_thread(&card.run.thread, None, |db, now| {
            Ok(vec![close(db, card.item.clone(), now, &result)?])
        })
        .map_err(|_| fail("record_failed"))?;
    if !refs.is_empty() {
        card.run
            .secret_refs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend(refs);
    }
    card.run
        .files
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .extend(files);
    if let Some(tx) = guard.take() {
        let _ = tx.send(result);
    }
    Ok(Value::Null)
}
async fn secrets(
    app: &App,
    p: Permissions,
    item: &Value,
    answer: &Value,
    refs: &mut std::collections::HashMap<String, String>,
) -> Result<(Value, Vec<tempfile::NamedTempFile>), Value> {
    let fail = |reason: &str| json!({"_tag":"SecretRequestError","reason":reason});
    let invalid = || fail("fields_mismatch");
    let mut values = vec![];
    if let Some(fields) = item["fields"].as_array() {
        let map = answer["values"].as_object().ok_or_else(invalid)?;
        for f in fields {
            let name = f["name"].as_str().ok_or_else(invalid)?;
            match map.get(name) {
                Some(value) => values.push((
                    name.to_owned(),
                    value.as_str().ok_or_else(invalid)?.to_owned(),
                )),
                None if f["optional"] == true => {}
                _ => return Err(invalid()),
            }
        }
        if values.len() != map.len() {
            return Err(invalid());
        }
    } else if answer["type"] == "reference" {
        if !p.providers_manage {
            return Err(settings::generators::denied());
        }
        if !answer["reference"].is_object() {
            return Err(invalid());
        }
        let secret = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            settings::generators::resolve(app, &answer["reference"]),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| fail("reference_unreadable"))?;
        values.push((String::new(), secret));
    } else {
        values.push((
            String::new(),
            required(answer, "secret")
                .map_err(|_| invalid())?
                .to_owned(),
        ));
    }
    if values.is_empty()
        || values
            .iter()
            .any(|(_, v)| v.trim().is_empty() || v.len() > 16384 || v.contains('\0'))
    {
        return Err(invalid());
    }
    let mut files = vec![];
    let mut result = json!({"status":"saved"});
    for (name, value) in values {
        if item.get("delivery").is_none() {
            let key = uuid::Uuid::new_v4().to_string();
            refs.insert(key.clone(), value);
            if name.is_empty() {
                result["secretRef"] = json!(key);
            } else {
                result["secretRefs"][name] = json!(key);
            }
            continue;
        }
        let file = settings::pasted::temporary(app, &value).map_err(|_| fail("store_failed"))?;
        if name.is_empty() {
            result["file"] = json!(file.path())
        } else {
            result["files"][name] = json!(file.path())
        }
        files.push(file);
    }
    Ok((result, files))
}
