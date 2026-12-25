use super::*;
use crate::shell;
use rusqlite::{OptionalExtension, params};
use std::{collections::BTreeSet, sync::Weak, time::Duration};

fn phase(thread: &Value) -> Option<(&'static str, &'static str)> {
    if !thread["archivedAt"].is_null()
        || !thread["deletedAt"].is_null()
        || thread["lineage"]["relationshipToParent"] == "subagent"
        || thread["lineage"]["sideChat"] == true
    {
        return None;
    }
    match thread["pendingRuntimeRequest"]["kind"].as_str() {
        Some("user_input") => return Some(("waiting_for_input", "Waiting for input")),
        Some("auth_refresh") | None => {}
        _ => return Some(("waiting_for_approval", "Approval needed")),
    }
    match thread["activityRunStatus"]
        .as_str()
        .or_else(|| thread["status"].as_str())?
    {
        "starting" | "preparing" => Some(("starting", "Starting agent")),
        "running" | "waiting" => Some(("running", "Agent is working")),
        "completed"
            if thread["latestRunStopRequested"] != true
                && thread["latestRunQuiet"] != true
                && thread["delegatedFrom"].is_null() =>
        {
            Some(("completed", "Agent finished"))
        }
        "failed" if thread["delegatedFrom"].is_null() => Some(("failed", "Agent failed")),
        _ => None,
    }
}

fn state(db: &rusqlite::Connection, env: &str, id: &str, thread: &Value) -> Result<Value> {
    let Some((phase, headline)) = phase(thread) else {
        return Ok(Value::Null);
    };
    let Some(project) = db.query_row("SELECT title FROM projection_projects WHERE project_id=?1 AND archived_at IS NULL AND deleted_at IS NULL", [field(thread,"projectId")?], |r| r.get::<_,String>(0)).optional()? else {return Ok(Value::Null)};
    let mut url = url::Url::parse("https://localhost/threads")?;
    url.path_segments_mut().unwrap().extend([env, id]);
    Ok(
        json!({"environmentId":env,"threadId":id,"projectTitle":project,"threadTitle":thread["title"],
        "phase":phase,"headline":headline,"modelTitle":thread["modelSelection"]["model"],"updatedAt":thread["updatedAt"],"deepLink":url.path()}),
    )
}

pub(super) fn enabled(app: &App) -> Result<bool> {
    Ok(crate::connect::publishes_activity(
        &*app.store.connection()?,
    )?)
}

fn load(app: &App, link: &Link, all: bool) -> Result<BTreeSet<String>> {
    let db = app.store.connection()?;
    let mut stmt = db.prepare("SELECT thread_id FROM cadre_connect_activity WHERE link_id=?1")?;
    let mut ids = stmt
        .query_map([link.id()], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<BTreeSet<_>>>()?;
    if all && crate::connect::publishes_activity(&db)? {
        for t in shell::thread_rows(&db, false, None)? {
            if phase(&t).is_some_and(|(p, _)| !matches!(p, "completed" | "failed")) {
                ids.insert(field(&t, "id")?.into());
            }
        }
    }
    Ok(ids)
}

async fn send(app: &App, host: &Host, link: &Link, id: &str, heartbeat: bool) -> Result<()> {
    let data = {
        let db = app.store.connection()?;
        let old: Option<String> = db
            .query_row(
                "SELECT fingerprint FROM cadre_connect_activity WHERE link_id=?1 AND thread_id=?2",
                params![link.id(), id],
                |r| r.get(0),
            )
            .optional()?;
        let next = if crate::connect::publishes_activity(&db)? {
            let thread = shell::thread_rows(&db, false, Some(id))?
                .pop()
                .unwrap_or_default();
            state(&db, &host.env, id, &thread)?
        } else {
            Value::Null
        };
        if next.is_null() && old.is_none() {
            return Ok(());
        }
        let mut comparable = next.clone();
        if let Some(v) = comparable.as_object_mut() {
            v.remove("updatedAt");
        }
        let fingerprint = if next.is_null() {
            None
        } else {
            Some(format!("{:x}", Sha256::digest(comparable.to_string())))
        };
        if old.is_some()
            && old == fingerprint
            && (!heartbeat || !matches!(next["phase"].as_str(), Some("starting" | "running")))
        {
            return Ok(());
        }
        // Record the obligation to clear before I/O, even if the relay accepts and the reply is lost.
        db.execute("INSERT INTO cadre_connect_activity(link_id,thread_id) VALUES(?1,?2) ON CONFLICT(link_id,thread_id) DO UPDATE SET fingerprint=NULL",params![link.id(),id])?;
        (next, fingerprint)
    };
    let (mut next, fingerprint) = data;
    if !host.matches(link) || !next.is_null() && !enabled(app)? {
        return Ok(());
    }
    if heartbeat && !next.is_null() {
        next["updatedAt"] = json!(Utc::now())
    }
    let mut claims = host.claims(link.issuer(), Utc::now().timestamp(), 60);
    claims["threadId"] = json!(id);
    claims["state"] = next.clone();
    let proof = host.identity.sign("t3-env-activity+jwt", claims);
    let ack = link
        .post_segments(
            host,
            &["threads", id, "agent-activity"],
            json!({"state":next,"proof":proof}),
        )
        .await?;
    ensure!(ack["ok"] == true, "Relay did not accept activity");
    let db = app.store.connection()?;
    if let Some(key) = fingerprint {
        db.execute(
            "UPDATE cadre_connect_activity SET fingerprint=?3 WHERE link_id=?1 AND thread_id=?2",
            params![link.id(), id, key],
        )?;
    } else {
        db.execute(
            "DELETE FROM cadre_connect_activity WHERE link_id=?1 AND thread_id=?2",
            params![link.id(), id],
        )?;
    }
    Ok(())
}

pub(super) async fn run(weak: &Weak<crate::Server>, link: &Link) {
    let Some(app) = weak.upgrade() else { return };
    let Some(tx) = app.store.changes.as_ref() else {
        return;
    };
    let mut changes = tx.subscribe();
    let mut active = enabled(&app).unwrap_or(false);
    let mut dirty = load(&app, link, true).unwrap_or_default();
    drop(app);
    let mut heartbeat = tokio::time::interval(Duration::from_secs(60));
    heartbeat.tick().await;
    let mut flush = tokio::time::interval(Duration::from_millis(200));
    flush.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut repeat = false;
    loop {
        tokio::select! {
            _=link.preference.notified()=>{
                let Some(app)=weak.upgrade() else{return};
                active=enabled(&app).unwrap_or(false);
                dirty=load(&app,link,true).unwrap_or_default();
                changes=changes.resubscribe();
            },
            _=heartbeat.tick()=>{
                let Some(app)=weak.upgrade() else{return};
                dirty.extend(load(&app,link,false).unwrap_or_default());
                repeat=true;
            }
            _=flush.tick(),if !dirty.is_empty()=>{
                let Some(app)=weak.upgrade() else{return};
                let Some(host)=app.cloud.as_ref().filter(|h|h.matches(link)) else{return};
                for id in std::mem::take(&mut dirty) {
                    if send(&app,host,link,&id,repeat).await.is_err(){break}
                }
                repeat=false;
            }
            event=changes.recv(), if active=> match event {
                Ok(change) if change.event.is_some()=>{
                    if let Some(id)=change.shell["id"].as_str().or_else(||change.shell["removed"].as_str()){dirty.insert(id.into());}
                }
                Ok(_)|Err(tokio::sync::broadcast::error::RecvError::Lagged(_))=>{
                    let Some(app)=weak.upgrade() else{return};
                    dirty.extend(load(&app,link,true).unwrap_or_default());
                }
                Err(_)=>return
            }
        }
    }
}
