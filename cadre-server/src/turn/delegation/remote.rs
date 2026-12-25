//! A linked task is owned by the parent run. Never resume it through a replacement authorization.
use super::*;
use crate::peers::LinkedPeer;
use std::time::Duration;

pub(crate) fn allowed(t: &Value) -> bool {
    t["runtimeMode"] == "full-access"
        && t["interactionMode"] == "default"
        && t["lineage"]["relationshipToParent"] != "subagent"
        && t["workflowRun"].is_null()
        && t["guestShare"].is_null()
        && t["delegatedFrom"].is_null()
        && (t["linkOrigin"].is_null() || t["linkOrigin"]["adopted"] == true)
}

fn owner(db: &Connection, q: &Value) -> Result<Value> {
    let t = validate(db, q)?;
    ensure!(allowed(&t), "Remote delegation needs owner access");
    Ok(t)
}

async fn destination(
    app: &App,
    peer: &mut LinkedPeer,
    t: &Value,
    target: &Value,
) -> Result<String> {
    if target.get("projectId").is_some() {
        return Ok(required(target, "projectId")?.into());
    }
    let mut project = app.store.projects()?["projects"]
        .as_array()
        .and_then(|ps| ps.iter().find(|p| p["id"] == t["projectId"]))
        .cloned()
        .context("Missing project")?;
    crate::git::identity::project(app, &mut project).await;
    let identity = required(&project["repositoryIdentity"], "canonicalKey")
        .context("Choose a project on this environment")?;
    let mut cursor = 0;
    let mut matched = None;
    loop {
        let page = peer
            .call(app, "t3_project_list", json!({"cursor":cursor,"limit":100}))
            .await?;
        for project in page["projects"].as_array().context("Invalid projects")? {
            if project["archivedAt"].is_null()
                && project["repositoryIdentity"]["canonicalKey"] == identity
            {
                ensure!(
                    matched.is_none(),
                    "Multiple remote checkouts. Specify projectId"
                );
                matched = Some(required(project, "id")?.to_owned());
            }
        }
        let Some(next) = page["nextCursor"].as_u64() else {
            break;
        };
        ensure!(next > cursor, "Invalid project cursor");
        cursor = next;
    }
    matched.context("No matching remote project")
}

pub(crate) async fn launch(app: App, mut q: Value, target: Value) -> Result<Value> {
    let id = required(&q, "parentThreadId")?.to_owned();
    let env = required(&target, "environmentId")?;
    let key = format!(
        "task:{:x}",
        Sha256::digest(serde_json::to_vec(&(
            &id,
            required(&q, "parentRunId")?,
            required(&q, "commandId")?
        ))?)
    );
    let t = owner(&*app.store.connection()?, &q)?;
    q["type"] = json!("delegated_task.remote.request");
    q["taskId"] = json!(key);
    q["target"] = target.clone();
    let old: Option<String> = app
        .store
        .connection()?
        .query_row(
            "SELECT request FROM cadre_commands WHERE command_id=?1",
            [required(&q, "commandId")?],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(raw) = old {
        let mut stored: Value = serde_json::from_str(&raw)?;
        stored
            .as_object_mut()
            .context("Invalid receipt")?
            .remove("remoteChild");
        ensure!(stored == q, "Conflicting task id");
        return Ok(json!({"taskId":key}));
    }
    let mut link = app.peers.linked_peer(env).await?;
    let project = destination(&app, &mut link, &t, &target).await?;
    let title = q["title"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("Delegated task")
        .trim()
        .to_string();
    let request = json!({"projectId":project,"title":title,"clientRequestId":key,"message":required(&q,"task")?,
        "modelSelection":q["modelSelection"],"runtimeMode":q["runtimeMode"],"interactionMode":q["interactionMode"],
        "workspaceStrategy":q.get("workspaceStrategy").cloned().unwrap_or(json!({"type":"root"})),
        "delegatedFrom":{"environmentId":app.config["environment"]["environmentId"],"threadId":id,"title":t["title"]}});
    owner(&*app.store.connection()?, &q)?;
    let child = link.call(&app, "t3_thread_launch", request).await?;
    let thread = required(&child, "threadId")?;
    let run = required(&child, "runId")?;
    q["remoteChild"] = json!({"environmentId":env,"threadId":thread,"runId":run,"title":title,"label":link.label()});
    let mut inserted = false;
    let saved = app.store.commit_thread(&id, Some(&q), |db, now| {
        let current = owner(db, &q)?;
        ensure!(current["projectId"] == t["projectId"], "Project changed");
        let driver = provider::driver_name(&app, required(&q["modelSelection"], "instanceId")?)
            .unwrap_or("acpRegistry");
        db.execute(
            "INSERT INTO cadre_remote_tasks(task_id,thread_id,generation) VALUES(?1,?2,?3)",
            params![key, id, link.generation()],
        )?;
        inserted = true;
        register(db, &q, thread, driver, now)
    });
    if let Err(error) = saved {
        if task(&*app.store.connection()?, &id, &key).is_err() {
            let _=link.call(&app,"t3_thread_interrupt",json!({"threadId":thread,"runId":run,"clientRequestId":format!("abandon:{key}")})).await;
        }
        return Err(error);
    }
    if inserted {
        spawn(&app, id, key.clone());
    }
    Ok(json!({"taskId":key}))
}

fn finish(
    app: &App,
    id: &str,
    key: &str,
    status: &str,
    result: Option<String>,
    answered: Option<&str>,
    stopped: bool,
) -> Result<()> {
    app.store.commit_thread(id, None, |db, now| {
        let Some(stop) = db
            .query_row(
                "SELECT stop_requested FROM cadre_remote_tasks WHERE task_id=?1",
                [key],
                |r| r.get::<_, bool>(0),
            )
            .optional()?
        else {
            return Ok(vec![]);
        };
        ensure!(!stop || status == "interrupted" || !stopped, "Stop pending");
        let mut child = task(db, id, key)?;
        let parent = run(db, id, required(&child, "runId")?)?;
        let disposed = stop
            || status == "interrupted"
            || matches!(
                parent["status"].as_str(),
                Some("interrupted" | "cancelled" | "failed")
            );
        child["status"] = json!(if stop { "interrupted" } else { status });
        child["result"] = json!(result);
        child["remoteChild"]["stoppedThere"] = json!(stopped);
        if let Some(answered) = answered {
            child["remoteResultRunId"] = json!(answered);
        }
        child["completionDelivery"] =
            json!({"state":if disposed{"disposed"}else{"pending"},"observedByRunId":null});
        let mut events = vec![];
        subagent::persist(db, &parent, now, child, false, &mut events)?;
        db.execute("DELETE FROM cadre_remote_tasks WHERE task_id=?1", [key])?;
        Ok(events)
    })?;
    Ok(())
}

async fn follow(app: &App, id: &str, key: &str, stop_only: bool) -> Result<()> {
    let row=app.store.connection()?.query_row("SELECT generation,stop_requested FROM cadre_remote_tasks WHERE thread_id=?1 AND task_id=?2",[id,key],|r|Ok((r.get::<_,String>(0)?,r.get::<_,bool>(1)?))).optional()?;
    let Some((generation, stop)) = row else {
        return Ok(());
    };
    if stop_only && !stop {
        return Ok(());
    }
    let child = task(&*app.store.connection()?, id, key)?;
    let dest = &child["remoteChild"];
    let env = required(dest, "environmentId")?;
    if !app.peers.matches_grant(env, &generation) {
        return finish(
            app,
            id,
            key,
            "failed",
            Some("Link expired or revoked".into()),
            None,
            false,
        );
    }
    let mut link = app.peers.linked_peer(env).await?;
    ensure!(link.generation() == generation, "Replaced authorization");
    let thread = &dest["threadId"];
    let run = required(dest, "runId")?;
    if stop {
        let cancel = json!({"threadId":thread,"runId":run,"clientRequestId":format!("stop:{key}")});
        if link.call(app, "t3_thread_interrupt", cancel).await.is_ok() {
            return finish(app, id, key, "interrupted", None, None, true);
        }
    }

    let waited=link.call(app,"t3_thread_wait",json!({"threadId":thread,"runId":run,"timeoutMs":30000,"untilDelegatedWorkSettled":true})).await?;
    if waited["timedOut"] == true {
        if !app.store.connection()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM cadre_remote_tasks WHERE task_id=?1)",
            [key],
            |r| r.get::<_, bool>(0),
        )? {
            return Ok(());
        }
        anyhow::bail!("Remote work continues")
    }
    let result = waited.get("resultRun").unwrap_or(&waited);
    let rid = result["runId"].as_str().unwrap_or(run);
    let status = match result["status"].as_str() {
        Some("completed") => "completed",
        Some("interrupted" | "cancelled" | "rolled_back") => "interrupted",
        _ => "failed",
    };
    let answer = if status == "completed" && !stop {
        let text = reply(&mut link, app, thread, rid).await?;
        Some(text.chars().take(12000).collect())
    } else {
        None
    };
    finish(
        app,
        id,
        key,
        if stop { "interrupted" } else { status },
        answer,
        Some(rid),
        true,
    )
}

pub(super) fn stop(app: &App, id: &str, key: &str) {
    let (app, id, key) = (app.clone(), id.to_owned(), key.to_owned());
    tokio::spawn(async move {
        let _ = follow(&app, &id, &key, true).await;
    });
}
fn spawn(app: &App, id: String, key: String) {
    let owner = std::sync::Arc::downgrade(app);
    tokio::spawn(async move {
        while let Some(app) = owner.upgrade() {
            if follow(&app, &id, &key, false).await.is_ok() {
                break;
            }
            drop(app);
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    });
}
pub(crate) fn resume(app: &App) -> Result<()> {
    if !app.store.can_edit() {
        return Ok(());
    }
    let db = app.store.connection()?;
    let mut stmt = db.prepare("SELECT thread_id,task_id FROM cadre_remote_tasks")?;
    for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (id, key) = row?;
        spawn(app, id, key);
    }
    Ok(())
}

async fn reply(link: &mut LinkedPeer, app: &App, thread: &Value, run: &str) -> Result<String> {
    let mut args = json!({"threadId":thread,"view":"messages","limit":100});
    let mut answer = None;
    loop {
        let page = link.call(app, "t3_thread_read", args.clone()).await?;
        if let Some(last) = page["items"]
            .as_array()
            .context("Invalid messages")?
            .iter()
            .rev()
            .find(|i| i["type"] == "assistant_message" && i["runId"] == run)
        {
            answer = Some(last.clone());
        }
        if args.get("afterPosition").is_none()
            && let Some(pos) = page["earlierPosition"].as_u64()
        {
            if answer.is_some() {
                break;
            }
            ensure!(
                args["beforePosition"].as_u64().is_none_or(|v| v > pos),
                "Invalid cursor"
            );
            args["beforePosition"] = json!(pos);
            continue;
        }
        if args.get("beforePosition").is_some() || page["hasMore"] != true {
            break;
        }
        let pos = page["nextPosition"].as_u64().context("Missing cursor")?;
        ensure!(
            args["afterPosition"].as_u64().is_none_or(|v| v < pos),
            "Invalid cursor"
        );
        args["afterPosition"] = json!(pos);
    }
    let Some(mut item) = answer else {
        return Ok(String::new());
    };
    let mut result = String::new();
    let mut previous = 0;
    loop {
        result.push_str(item["text"].as_str().unwrap_or_default());
        ensure!(result.len() <= 200000, "Reply too large");
        if item["textTruncated"] != true {
            return Ok(result);
        }
        let next = item["nextTextOffset"].as_u64().context("Missing offset")?;
        ensure!(next > previous, "Invalid offset");
        previous = next;
        let id = required(&item, "itemId")?;
        let rest=link.call(app,"t3_thread_read",json!({"threadId":thread,"itemId":id,"textOffset":next,"maxCharsPerItem":20000,"runLimit":1})).await?;
        ensure!(
            rest["items"][0]["itemId"] == id && rest["items"][0]["runId"] == run,
            "Item changed"
        );
        item = rest["items"][0].clone();
    }
}
