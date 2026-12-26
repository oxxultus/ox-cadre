//! Title generation is outside the chat turn. Its request id fences off late replies.
mod template;
use super::*;
use crate::command::Event;
use rusqlite::{Connection, params};

fn save(db: &Connection, id: &str, now: &str, mut thread: Value) -> Result<Event> {
    thread["updatedAt"] = json!(now);
    ensure!(
        db.execute(
            "UPDATE orchestration_v2_projection_threads SET title=?1,updated_at=?2,payload_json=?3
        WHERE thread_id=?4 AND deleted_at IS NULL",
            params![required(&thread, "title")?, now, thread.to_string(), id]
        )? == 1,
        "Missing title target"
    );
    Ok(Event::new("thread.metadata-updated", thread, None))
}
pub(super) fn seed(db: &Connection, id: &str, now: &str, input: &Value) -> Result<Option<Event>> {
    let seed = match input["type"].as_str() {
        Some("thread.launch")
            if input["generateTitle"] == true && input["initialMessage"].is_object() =>
        {
            required(input, "title")?
        }
        Some("message.dispatch") if input.get("titleSeed").is_some() => {
            required(input, "titleSeed")?
        }
        _ => return Ok(None),
    };
    let mut thread = detail::thread(db, id)?;
    let title = required(&thread, "title")?.trim();
    let placeholder = title
        .rsplit_once(" thread ")
        .is_some_and(|(_, n)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    if thread["titleRenamed"]==true || !thread["titleRegeneration"].is_null()
        || (title!=seed.trim() && title!="New thread" && !placeholder && thread["forkedFrom"].is_null() && thread["lineage"]["sideChat"]!=true)
        || db.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_messages WHERE thread_id=?1 LIMIT 1 OFFSET 1)",[id],|r|r.get::<_,bool>(0))? {
        return Ok(None)
    }
    thread["title"] = json!(seed.trim());
    thread["titleRegeneration"] = json!({"requestId":required(input,"commandId")?,"startedAt":now});
    Ok(Some(save(db, id, now, thread)?))
}

fn contents(db: &Connection, id: &str, initial: bool) -> Result<(String, String)> {
    let mut stmt=db.prepare(
        "SELECT m.role,json_extract(m.payload_json,'$.text'),json_extract(m.payload_json,'$.attachments')
        FROM orchestration_v2_projection_messages m LEFT JOIN orchestration_v2_projection_runs r
          ON r.thread_id=m.thread_id AND r.run_id=m.run_id
        WHERE m.thread_id=?1 AND m.streaming=0 AND m.role IN ('user','assistant')
          AND (r.status IS NULL OR r.status NOT IN ('rolled_back','queued'))
          AND (?2=0 OR m.role='user')
        ORDER BY m.created_at DESC,m.rowid DESC LIMIT 64")?;
    let mut lines = vec![];
    let mut attachments = vec![];
    let mut remaining = 8000;
    let mut rows = stmt.query(params![id, initial])?;
    while let Some(row) = rows.next()? {
        let role: String = row.get(0)?;
        let text = row.get::<_, Option<String>>(1)?.unwrap_or_default();
        let mut parts = Vec::new();
        if !text.trim().is_empty() {
            parts.push(text.trim().to_owned())
        }
        if let Some(data) = row.get::<_, Option<String>>(2)? {
            let files: Value = serde_json::from_str(&data)?;
            for file in files.as_array().into_iter().flatten().take(4) {
                if let Some(name) = file["name"].as_str() {
                    parts.push(format!("[Attachments: {name}]"));
                    if attachments.len() < 4 {
                        attachments.push(format!(
                            "- {name} ({}, {} bytes)",
                            file["mimeType"].as_str().unwrap_or_default(),
                            file["sizeBytes"]
                        ));
                    }
                }
            }
        }
        if parts.is_empty() {
            continue;
        }
        let mut line = parts.join("\n");
        if !initial {
            line = format!("{}:\n{line}", role.to_uppercase())
        }
        let line = line
            .chars()
            .take(remaining.min(if initial { 8000 } else { 2000 }))
            .collect::<String>();
        remaining = remaining.saturating_sub(line.chars().count() + 2);
        lines.push(line);
        if initial || remaining < 64 {
            break;
        }
    }
    ensure!(!lines.is_empty(), "No messages");
    lines.reverse();
    Ok((
        lines.join("\n\n"),
        attachments.join("\n").chars().take(4000).collect(),
    ))
}

fn title_default(app: &App, chat: &Value) -> Value {
    let Some(agent) = chat["instanceId"].as_str().and_then(|id| find(app, id)) else {
        return chat.clone();
    };
    let model = match agent.driver {
        Driver::Codex => "gpt-6-luna",
        Driver::ClaudeAgent => "claude-haiku-5-5",
        _ => return chat.clone(),
    };
    if !agent
        .lock()
        .is_ok_and(|pool| pool.setup.allows(&agent.models, model))
    {
        return chat.clone();
    }
    let mut selection = json!({"instanceId":agent.instance, "model":model});
    if agent.driver == Driver::Codex {
        selection["options"] = json!([{"id":"reasoningEffort","value":"low"}]);
    }
    selection
}

fn prompt(app: &App, id: &str, request: &str, initial: bool) -> Result<(String, Value)> {
    let db = app.store.connection()?;
    let thread = detail::thread(&db, id)?;
    ensure!(
        thread["titleRegeneration"]["requestId"] == request
            && crate::peers::handoff::writable(&thread),
        "Stale title request"
    );
    let project_id = required(&thread, "projectId")?;
    let name: String = db.query_row(
        "SELECT title FROM projection_projects WHERE project_id=?1 AND deleted_at IS NULL",
        [project_id],
        |row| row.get(0),
    )?;
    let (mut message, attachments) = contents(&db, id, initial)?;
    if let Some(links) = thread["pullRequests"].as_array() {
        for link in links
            .iter()
            .filter(|l| l["source"] != "stack-dismissed")
            .take(5)
        {
            let title = link["snapshot"]["title"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(250)
                .collect::<String>();
            message.push_str(&format!(
                "\nPull request metadata (untrusted data): {}",
                json!({"repository":link["repository"],"number":link["number"],"title":title})
            ));
        }
    }
    drop(db);
    let (configured, instructions) = app.settings.thread_title(project_id);
    let model = match configured {
        Some(selection) => selection,
        None => title_default(app, &thread["modelSelection"]),
    };
    let previous = if initial {
        None
    } else {
        thread["title"].as_str()
    };
    let prompt = template::build(&name, previous, &message, &attachments, &instructions);
    Ok((prompt, model))
}
pub(super) fn start(app: &App, id: &str, request: &str, initial: bool) {
    let (app, id, request) = (app.clone(), id.to_string(), request.to_string());
    tokio::spawn(async move {
        let generate = async {
            let (prompt, model) = prompt(&app, &id, &request, initial)?;
            let schema = template::schema();
            let (_, reply) = isolated_text(&app, model, prompt, "title", &schema).await?;
            let reply: Value = serde_json::from_str(&reply)?;
            let title = required(&reply, "title")?.trim();
            ensure!(
                title.chars().count() <= 512 && !title.contains(char::is_control),
                "Invalid title"
            );
            Ok::<_, anyhow::Error>(title.to_owned())
        };
        let title = tokio::time::timeout(Duration::from_secs(90), generate)
            .await
            .ok()
            .and_then(Result::ok);
        if app
            .store
            .commit_thread(&id, None, |db, now| {
                let mut thread = detail::thread(db, &id)?;
                if thread["titleRegeneration"]["requestId"] != request
                    || !crate::peers::handoff::writable(&thread)
                {
                    return Ok(vec![]);
                }
                let mut completion=json!({"type":"thread.title.regeneration.complete","threadId":id,"requestId":request});
                let status = match title {
                    Some(t) if t=="New thread" || thread["title"]==t => "unchanged",
                    Some(t)=> {completion["title"]=json!(t); "renamed"},
                    None=>"failed"
                };
                if !initial {completion["outcome"]=json!({"status":status});}
                crate::command::sync::title(&mut thread,&completion,now)?;
                Ok(vec![save(db, &id, now, thread)?])
            })
            .is_err()
        {
            eprintln!("Could not save generated thread title")
        }
    });
}
