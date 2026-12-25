//! Guest credentials only authorize one share at its configured HTTPS origin.
//! An invite is atomically replaced with a cookie digest on first redemption.
mod read;
mod submit;
use crate::{
    App, auth,
    command::{Event as DomainEvent, required},
    detail,
};
use anyhow::{Context, Result, ensure};
use axum::{
    Json,
    extract::{Multipart, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use chrono::{DateTime, TimeDelta, Utc};
pub(crate) use read::{Media, load, output};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, convert::Infallible, time::Duration};
pub(crate) use submit::submit;
use tokio::{sync::mpsc, task::spawn_blocking};
use tokio_stream::wrappers::ReceiverStream;
use uuid::Uuid;

fn disabled() -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({"message":"This guest link has expired or is no longer available."})),
    )
        .into_response()
}
fn error(reason: &str) -> Value {
    json!({"_tag":"GuestShareCreateError","reason":reason})
}
fn digest(value: &str) -> Vec<u8> {
    Sha256::digest(value.as_bytes()).to_vec()
}
fn valid(thread: &Value, share: &str, host: &str) -> bool {
    let current = &thread["guestShare"];
    current["id"] == share
        && current["host"] == host
        && thread["archivedAt"].is_null()
        && thread["deletedAt"].is_null()
        && current["expiresAt"]
            .as_str()
            .and_then(|s| s.parse::<DateTime<Utc>>().ok())
            .is_some_and(|e| e > Utc::now())
}
fn save(db: &Connection, t: &mut Value, now: &str) -> Result<DomainEvent> {
    t["updatedAt"] = json!(now);
    ensure!(db.execute("UPDATE orchestration_v2_projection_threads SET updated_at=?1,payload_json=?2 WHERE thread_id=?3 AND deleted_at IS NULL",params![now,t.to_string(),required(t,"id")?])?==1,"Missing chat");
    Ok(DomainEvent::new(
        "thread.guest-share-updated",
        t.clone(),
        None,
    ))
}
pub(crate) fn revoke_all(app: &App) -> Result<()> {
    let sessions = {
        let db = app.store.connection()?;
        let mut stmt = db.prepare("SELECT thread_id FROM cadre_guest_sessions")?;
        stmt.query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    if sessions.is_empty() {
        return Ok(());
    }
    // Revoke credentials first, including shares on deleted threads.
    app.store
        .connection()?
        .execute("DELETE FROM cadre_guest_sessions", [])?;
    for id in sessions {
        let _ = app.store.commit_thread(&id, None, |db, now| {
            let mut t = detail::thread(db, &id)?;
            t["guestShare"] = Value::Null;
            Ok(vec![save(db, &mut t, now)?])
        });
    }
    Ok(())
}

pub async fn create(app: App, p: auth::Permissions, input: Value) -> Result<Value, Value> {
    if !p.access_write {
        return Err(
            json!({"_tag":"EnvironmentAuthorizationError","requiredScope":"access:write","message":"Guest links require access management."}),
        );
    }
    if !app.settings.guests() {
        return Err(error("disabled"));
    }
    let host = active_host(&app).ok_or_else(|| error("connect_unavailable"))?;
    let id = required(&input, "threadId")
        .map_err(|_| error("thread_unavailable"))?
        .to_owned();
    spawn_blocking(move||{
        let _guard=app.guest_changes.lock().unwrap_or_else(|e|e.into_inner());
        ensure!(app.settings.guests(),"Guest sharing disabled");
        let share=Uuid::new_v4().simple().to_string();
        let code=auth::random_token();
        let mut result=Value::Null;
        app.store.commit_thread(&id,None,|db,now|{
            let mut t=detail::thread(db,&id)?;
            ensure!(t["lineage"]["parentThreadId"].is_null()&&t["archivedAt"].is_null()&&(t["forkedFrom"].is_null()||t["forkedFrom"]["type"]=="run")
                &&t["delegatedFrom"].is_null()&&t["workflowRun"].is_null()&&crate::peers::handoff::writable(&t),"Cannot share this chat");
            let expires=Utc::now()+TimeDelta::hours(24);
            t["guestShare"]=json!({"id":share,"host":host,"createdAt":now,"expiresAt":expires,"guestName":null,"messages":[]});
            db.execute("INSERT INTO cadre_guest_sessions(thread_id,share_id,invite) VALUES(?1,?2,?3)
                ON CONFLICT(thread_id) DO UPDATE SET share_id=excluded.share_id,invite=excluded.invite,cookie=NULL",params![id,share,digest(&code)])?;
            result=json!({"url":format!("https://{host}/guest#{share}.{code}"),"share":t["guestShare"]});
            Ok(vec![save(db,&mut t,now)?])
        })?;
        Ok::<_,anyhow::Error>(result)
    }).await.ok().and_then(Result::ok).ok_or_else(||error("thread_unavailable"))
}
pub(crate) fn dismiss(db: &Connection, t: &mut Value, id: &str) -> Result<()> {
    let message = resolve(t, id, "dismissed")?;
    for attachment in message["attachments"].as_array().into_iter().flatten() {
        db.execute("UPDATE cadre_attachments SET pending_since=unixepoch()-86401 WHERE id=?1 AND pending_since IS NOT NULL", [required(attachment,"id")?])?;
    }
    Ok(())
}
fn resolve(t: &mut Value, id: &str, status: &str) -> Result<Value> {
    let items = t["guestShare"]["messages"]
        .as_array_mut()
        .context("Missing guest link")?;
    let msg = items
        .iter_mut()
        .find(|m| m["id"] == id && m["status"] == "pending")
        .context("Guest message is not pending")?;
    msg["status"] = json!(status);
    let value = msg.clone();
    if status == "dismissed"
        && let Some(fields) = msg.as_object_mut()
    {
        fields.remove("attachments");
    }
    let mut drop_count = items
        .iter()
        .filter(|i| i["status"] != "pending")
        .count()
        .saturating_sub(20);
    items.retain(|v| {
        if drop_count > 0 && v["status"] != "pending" {
            drop_count -= 1;
            false
        } else {
            true
        }
    });
    Ok(value)
}
pub fn approve(
    db: &Connection,
    t: &mut Value,
    id: &str,
    now: &str,
    events: &mut Vec<DomainEvent>,
) -> Result<(Value, Vec<Value>)> {
    let message = resolve(t, id, "sent")?;
    let share = &t["guestShare"];
    let guest = json!({"guestMessageId":id,"name":required(share,"guestName")?,"text":message["text"],"shareId":share["id"]});
    events.push(save(db, t, now)?);
    let files = match message.get("attachments") {
        Some(items) => crate::assets::claim(db, items)?,
        None => Vec::new(),
    };
    Ok((guest, files))
}

type Params = Query<HashMap<String, String>>;
struct Session {
    thread: String,
    id: String,
    host: String,
    expires: Duration,
}
fn active_host(app: &App) -> Option<String> {
    app.guest_host
        .clone()
        .or_else(|| app.cloud.as_ref()?.hostname())
}
fn session(app: &App, headers: &HeaderMap, q: &HashMap<String, String>) -> Option<Session> {
    let host = active_host(app)?;
    if headers.get(header::HOST)?.to_str().ok()? != host
        || headers.get("x-forwarded-proto")? != "https"
    {
        return None;
    }
    if !app.settings.guests() {
        return None;
    }
    let id = q.get("share")?;
    if id.len() != 32 || !id.bytes().all(|v| v.is_ascii_hexdigit()) {
        return None;
    }
    let cookie = format!("t3_guest_{id}=");
    let key = headers
        .get(header::COOKIE)?
        .to_str()
        .ok()?
        .split(';')
        .find_map(|v| v.trim().strip_prefix(&cookie))?;
    let db = app.store.connection().ok()?;
    let thread: String = db
        .query_row(
            "SELECT thread_id FROM cadre_guest_sessions WHERE share_id=?1 AND cookie=?2",
            params![id, digest(key)],
            |r| r.get(0),
        )
        .ok()?;
    let t = detail::thread(&db, &thread).ok()?;
    if !valid(&t, id, &host) {
        return None;
    }
    let expires = (t["guestShare"]["expiresAt"]
        .as_str()?
        .parse::<DateTime<Utc>>()
        .ok()?
        - Utc::now())
    .to_std()
    .ok()?;
    Some(Session {
        thread,
        id: id.clone(),
        host,
        expires,
    })
}
pub async fn check(State(app): State<App>, headers: HeaderMap, Query(q): Params) -> Response {
    if session(&app, &headers, &q).is_some() {
        StatusCode::NO_CONTENT.into_response()
    } else {
        disabled()
    }
}
fn same_site(app: &App, headers: &HeaderMap) -> bool {
    active_host(app).is_some_and(|host| {
        headers
            .get(header::HOST)
            .is_some_and(|v| v == host.as_str())
            && headers
                .get("x-forwarded-proto")
                .is_some_and(|v| v == "https")
            && headers
                .get(header::ORIGIN)
                .is_some_and(|v| v == format!("https://{host}").as_str())
    })
}
pub async fn redeem(State(app): State<App>, headers: HeaderMap, Json(v): Json<Value>) -> Response {
    if !same_site(&app, &headers) || !app.settings.guests() {
        return disabled();
    }
    let Some(host) = active_host(&app) else {
        return disabled();
    };
    let Some((id, secret)) = v["credential"].as_str().and_then(|s| s.split_once('.')) else {
        return disabled();
    };
    let Some(name)=v["name"].as_str().map(str::trim).filter(|s|!s.is_empty()&&s.encode_utf16().count()<=40
        &&!s.chars().any(|c|c.is_control()||matches!(c,'\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}')))else{return StatusCode::BAD_REQUEST.into_response()};
    let invite = digest(secret);
    let Some(thread) = app.store.connection().ok().and_then(|db| {
        db.query_row(
            "SELECT thread_id FROM cadre_guest_sessions WHERE share_id=?1 AND invite=?2",
            params![id, invite],
            |r| r.get::<_, String>(0),
        )
        .ok()
    }) else {
        return disabled();
    };
    let cookie = auth::random_token();
    let result=app.store.commit_thread(&thread,None,|db,now|{
        let mut t=detail::thread(db,&thread)?;
        ensure!(valid(&t,id,&host)&&t["guestShare"]["guestName"].is_null(),"Expired guest link");
        ensure!(db.execute("UPDATE cadre_guest_sessions SET invite=NULL,cookie=?1 WHERE share_id=?2 AND invite=?3",params![digest(&cookie),id,invite])?==1,"Guest link was replaced");
        t["guestShare"]["guestName"]=json!(name);
        Ok(vec![save(db,&mut t,now)?])
    });
    if result.is_err() {
        return disabled();
    }
    (StatusCode::NO_CONTENT,[(header::SET_COOKIE,format!("t3_guest_{id}={cookie}; Secure; HttpOnly; Path=/api/guest; SameSite=Strict; Max-Age=86400"))]).into_response()
}
fn view(app: &App, t: &Value) -> Value {
    let driver = t["modelSelection"]["instanceId"]
        .as_str()
        .and_then(|instance| crate::provider::driver_name(app, instance));
    let share = &t["guestShare"];
    json!({"type":"view","view":{"shareId":share["id"],"title":t["title"],"guestName":share["guestName"],
        "expiresAt":share["expiresAt"],"messages":share["messages"],"model":{"driver":driver,"name":t["modelSelection"]["model"]}}})
}
fn scrub(item: &mut Value, share: &str) {
    if let Some(fields) = item.as_object_mut() {
        if let Some(context) = fields.remove("context")
            && let Some(guest) = context.get("guest").filter(|v| v.is_object())
        {
            if guest["shareId"] == share {
                fields.insert("context".into(),json!({"version":1,"records":[],"guest":{
                    "guestMessageId":guest["guestMessageId"],"shareId":share,"name":guest["name"],"text":guest["text"]
                }}));
            } else {
                fields.insert("attachments".into(), json!([]));
            }
        }
        fields.remove("scheduledTaskId");
        if let Some(path) = fields.get_mut("savedOutputPath") {
            *path = Value::Null;
        }
        if fields.get("type").is_some_and(|v| v == "file_change") {
            for key in ["diffStr", "oldStr", "newStr", "diff", "patch"] {
                fields.remove(key);
            }
        }
    }
}
fn reduce(snapshot: &mut Value, share: &str) {
    let p = &mut snapshot["projection"];
    if let Some(obj) = p.as_object_mut() {
        for (key, value) in obj {
            let Some(rows) = value.as_array_mut() else {
                continue;
            };
            match key.as_str() {
                "runs" => {}
                "turnItems" => {
                    rows.iter_mut().for_each(|row| scrub(row, share));
                }
                "visibleTurnItems" => {
                    for row in rows {
                        scrub(&mut row["item"], share)
                    }
                }
                "messages" => rows.iter_mut().for_each(|row| scrub(row, share)),
                _ => rows.clear(),
            }
        }
    }
    let thread = &mut p["thread"];
    thread["worktreePath"] = Value::Null;
    if let Some(fields) = thread.as_object_mut() {
        for key in [
            "guestShare",
            "linkOrigin",
            "toolOverrides",
            "linkedPullRequest",
            "linkedIssues",
            "group",
            "tags",
        ] {
            fields.remove(key);
        }
    }
    thread["pullRequests"] = json!([]);
}
type Output = mpsc::Sender<Result<Event, Infallible>>;
async fn send(tx: &Output, value: Value) -> bool {
    let Ok(event) = Event::default().json_data(value) else {
        return false;
    };
    tx.send(Ok(event)).await.is_ok()
}
pub async fn stream(State(app): State<App>, headers: HeaderMap, Query(q): Params) -> Response {
    let Some(mut changes) = app.store.changes.as_ref().map(|c| c.subscribe()) else {
        return disabled();
    };
    let mut config = app.settings.events.subscribe();
    let Some(s) = session(&app, &headers, &q) else {
        return disabled();
    };
    let Ok(permit) = app.readers.clone().try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let thread = s.thread.clone();
    let local = app.clone();
    let deadline = tokio::time::Instant::now() + s.expires;
    let Ok(Ok(mut snapshot)) = spawn_blocking(move || {
        let _permit = permit;
        local.store.bounded(thread, None)
    })
    .await
    else {
        return disabled();
    };
    let t = &snapshot["projection"]["thread"];
    if !valid(t, &s.id, &s.host)
        || !app.settings.guests()
        || active_host(&app).as_ref() != Some(&s.host)
    {
        return disabled();
    }
    let initial = view(&app, t);
    let seq = snapshot["snapshotSequence"].as_u64().unwrap_or_default();
    reduce(&mut snapshot, &s.id);
    app.guest_media
        .rows(&s.id, &snapshot["projection"]["visibleTurnItems"]);
    snapshot["kind"] = json!("snapshot");
    let (tx, rx) = mpsc::channel(2);
    tokio::spawn(async move {
        let forward = async {
            if !send(&tx, initial).await
                || !send(&tx, json!({"type":"thread","item":snapshot})).await
            {
                return;
            }
            let mut check = tokio::time::interval(Duration::from_secs(5));
            loop {
                tokio::select! {biased;
                    _=check.tick()=>if active_host(&app).as_ref()!=Some(&s.host){break},
                    _=tokio::time::sleep_until(deadline)=>break,
                    status=config.recv()=>{if status.is_err()||!app.settings.guests(){break}},
                    value=changes.recv()=>{
                        let Ok(change)=value else{return};
                        if change.sequence<=seq{continue}
                        if active_host(&app).as_ref()!=Some(&s.host){break}
                        let Some(mut event)=change.event.as_ref().filter(|e|e["threadId"]==s.thread).cloned()else{continue};
                        match event["type"].as_str(){
                            Some("thread.guest-share-updated"|"thread.metadata-updated")=>{
                                if !valid(&event["payload"],&s.id,&s.host){break}
                                if !send(&tx,view(&app,&event["payload"])).await{return}
                                continue
                            }
                            Some("thread.deleted"|"thread.archived")=>break,
                            Some("message.updated")=>scrub(&mut event["payload"],&s.id),
                            Some("turn-item.updated")=>{scrub(&mut event["payload"],&s.id);app.guest_media.remember(&s.id,&event["payload"]);},
                            Some("run.created"|"run.updated")=>{},
                            _=>continue,
                        }
                        if !send(&tx,json!({"type":"thread","item":{"kind":"event","sequence":change.sequence,"event":event}})).await{return}
                    }
                }
            }
            send(&tx, json!({"type":"ended"})).await;
        };
        tokio::select! {_=tx.closed()=>{},_=forward=>{}}
    });
    Sse::new(ReceiverStream::new(rx))
        .keep_alive(KeepAlive::default())
        .into_response()
}
