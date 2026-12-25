//! MCP apps are bound to a completed tool item and the actual Codex session that created it.
use super::{App, Job, Session, execution::record, required, thread_provider};
use crate::{auth::Permissions, command::Event, turn::save_item};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use cadre_provider_core::McpApp;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::time::timeout;
use uuid::Uuid;

const MAX_HTML: usize = 5 * 1024 * 1024;
const MAX_NOTE: usize = 16 * 1024;

pub(super) async fn capture(
    app: &App,
    job: &Arc<Job>,
    session: &mut cadre_codex::Session,
    id: String,
    info: McpApp,
) -> Result<()> {
    let result = session.mcp_resource(&info.server, &info.uri).await?;
    let doc = result["contents"]
        .as_array()
        .context("Missing resource")?
        .iter()
        .find(|doc| {
            (doc.get("uri").is_none() || doc["uri"] == info.uri)
                && doc["mimeType"].as_str().is_some_and(|mime| {
                    mime.split_whitespace()
                        .collect::<String>()
                        .eq_ignore_ascii_case("text/html;profile=mcp-app")
                })
        })
        .context("No MCP app document")?;
    let html = if let Some(text) = doc["text"].as_str() {
        text.as_bytes().to_vec()
    } else {
        STANDARD.decode(doc["blob"].as_str().context("No app HTML")?)?
    };
    ensure!(
        html.len() <= MAX_HTML && !std::str::from_utf8(&html)?.trim().is_empty(),
        "Invalid app HTML"
    );
    let ui = &doc["_meta"]["ui"];
    let (policy, csp) = crate::assets::app_policy(&ui["csp"]);
    let attachment = Uuid::new_v4().to_string();
    let mut reference = json!({"server":info.server,"tool":info.tool,"resourceUri":info.uri,"attachmentId":attachment,"csp":csp});
    if ui["prefersBorder"].is_boolean() {
        reference["prefersBorder"] = ui["prefersBorder"].clone();
    }
    let native = session.id().to_owned();
    record(app,job,move |db,job,now|{
        let raw:String=db.query_row("SELECT i.payload_json FROM orchestration_v2_projection_turn_items i
            JOIN cadre_acp_active a ON a.thread_id=i.thread_id AND a.run_id=i.run_id
            WHERE i.thread_id=?1 AND i.run_id=?2 AND i.turn_item_id=?3 AND i.type='dynamic_tool' AND i.status='completed'",
            [&job.thread,&job.run,&id],|row|row.get(0))?;
        let mut item:Value=serde_json::from_str(&raw)?;
        ensure!(item["toolName"]==format!("mcp__{}__{}",info.server,info.tool),"Tool mismatch");
        let changed=db.execute("INSERT INTO cadre_mcp_apps(thread_id,item_id,native_id,binding,attachment_id,server,tool,document,policy)
            SELECT thread_id,?2,native_id,binding,?4,?5,?6,?7,?8 FROM cadre_acp_sessions WHERE thread_id=?1 AND native_id=?3",
            params![job.thread,id,native,attachment,info.server,info.tool,html,policy])?;
        ensure!(changed==1,"No provider session");
        if !item["output"].is_object(){item["output"]=json!({});}
        item["output"]["t3McpApp"]=reference;
        item["updatedAt"]=json!(now);
        save_item(db,&item,false)?;
        Ok(vec![Event::new("turn-item.updated",item,Some(&job.run))])
    }).await
}

pub(crate) fn context(db: &Connection, thread: &str) -> Result<Value> {
    let mut stmt=db.prepare("SELECT a.item_id,a.note FROM cadre_mcp_apps a
      JOIN cadre_acp_sessions s USING(thread_id,binding,native_id)
      JOIN orchestration_v2_projection_turn_items i ON i.thread_id=a.thread_id AND i.turn_item_id=a.item_id
      WHERE a.thread_id=?1 AND a.note IS NOT NULL ORDER BY a.updated_at DESC LIMIT 8")?;
    let mut entries = Value::Null;
    let mut remaining = MAX_NOTE;
    let mut rows = stmt.query([thread])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let note = row.get_ref(1)?.as_str()?;
        if note.len() > remaining {
            break;
        }
        remaining -= note.len();
        // Codex truncates large entries. Keep notes untrusted even when sent in parts.
        let mut rest = note;
        let mut index = 0;
        while !rest.is_empty() {
            let (part, tail) = rest.split_at(rest.floor_char_boundary(4000));
            entries[format!("mcp_app_{id}_{index}")] = json!({"kind":"untrusted","value":part});
            rest = tail;
            index += 1;
        }
    }
    Ok(entries)
}

struct Target {
    server: String,
    native: String,
}
fn resolve(app: &App, thread: &str, item: &str) -> Result<Target> {
    let db = app.store.connection()?;
    Ok(db.query_row("SELECT a.server,a.native_id FROM cadre_mcp_apps a
      JOIN cadre_acp_sessions s USING(thread_id,binding,native_id)
      JOIN orchestration_v2_projection_threads t ON a.thread_id=t.thread_id AND t.deleted_at IS NULL
      JOIN orchestration_v2_projection_turn_items i ON i.thread_id=a.thread_id AND i.turn_item_id=a.item_id
      WHERE a.thread_id=?1 AND a.item_id=?2 AND i.status='completed'
        AND json_extract(i.payload_json,'$.output.t3McpApp.attachmentId')=a.attachment_id",
        [thread,item],|row|Ok(Target{server:row.get(0)?,native:row.get(1)?}))?)
}

fn note(input: &Value) -> Result<String> {
    let mut parts = Vec::new();
    if let Some(content) = input.get("content") {
        for block in content.as_array().context("Invalid content")? {
            ensure!(block["type"] == "text", "Non-text content");
            parts.push(block["text"].as_str().context("Invalid text")?.to_owned());
        }
    }
    if let Some(value) = input.get("structuredContent") {
        ensure!(value.is_object(), "Invalid structured content");
        parts.push(value.to_string());
    }
    Ok(parts.join("\n"))
}

pub(crate) async fn call(
    app: &App,
    access: Permissions,
    tag: &str,
    input: Value,
) -> Result<Value, Value> {
    if matches!(tag, "mcpApps.updateModelContext" | "mcpApps.callTool") && !access.editable {
        return Err(
            json!({"_tag":"EnvironmentAuthorizationError","requiredScope":"orchestration:operate","message":"Read-only app access."}),
        );
    }
    let fail = |reason: &str| json!({"_tag":"McpAppRequestError","threadId":input["threadId"],"reason":reason});
    let failed = || fail("request-failed");
    let stopped = || fail("session-stopped");
    let thread = required(&input, "threadId").map_err(|_| failed())?;
    let item = required(&input, "itemId").map_err(|_| failed())?;
    let target = resolve(app, thread, item).map_err(|_| fail("not-an-app"))?;
    if tag == "mcpApps.updateModelContext" {
        // Native subagents do not currently own independently writable conversations.
        if input["conversationThreadId"] != thread {
            return Err(fail("not-an-app"));
        }
        let text = note(&input).map_err(|_| fail("unsupported-content"))?;
        if text.len() > MAX_NOTE {
            return Err(failed());
        }
        let db = app.store.connection().map_err(|_| failed())?;
        let updated=db.execute("UPDATE cadre_mcp_apps SET note=?3,updated_at=?4 WHERE thread_id=?1 AND item_id=?2
            AND EXISTS(SELECT 1 FROM cadre_acp_sessions s WHERE s.thread_id=?1 AND s.native_id=cadre_mcp_apps.native_id AND s.binding=cadre_mcp_apps.binding)",
            params![thread,item,(!text.trim().is_empty()).then_some(text),chrono::Utc::now().to_rfc3339()]).map_err(|_|failed())?;
        return if updated == 1 {
            Ok(Value::Null)
        } else {
            Err(stopped())
        };
    }
    let provider = thread_provider(app, thread)
        .map_err(|_| failed())?
        .ok_or_else(stopped)?;
    let _lease = provider.sessions.try_read().map_err(|_| stopped())?;
    let cached = || {
        provider
            .lock()
            .ok()
            .and_then(|pool| pool.idle.get(thread).map(|i| i.client.clone()))
    };
    let slot = cached().ok_or_else(stopped)?;
    let mut guard = timeout(Duration::from_secs(10), slot.lock())
        .await
        .map_err(|_| failed())?;
    if !Arc::ptr_eq(&slot, &cached().ok_or_else(stopped)?) {
        return Err(stopped());
    }
    let Some(Session::Codex(session)) = guard.as_mut().map(|live| &mut live.client) else {
        return Err(fail("provider-unsupported"));
    };
    if session.id() != target.native || !session.running() {
        return Err(stopped());
    }
    match timeout(
        Duration::from_secs(25),
        request(session, &target.server, tag, &input),
    )
    .await
    {
        Ok(value) => value.map_err(fail),
        Err(_) => {
            *guard = None;
            Err(failed())
        }
    }
}

async fn request(
    session: &mut cadre_codex::Session,
    server: &str,
    tag: &str,
    input: &Value,
) -> Result<Value, &'static str> {
    let failure = "request-failed";
    if tag == "mcpApps.readResource" {
        let uri = required(input, "uri").map_err(|_| failure)?;
        let response = session
            .mcp_resource(server, uri)
            .await
            .map_err(|_| failure)?;
        return response["contents"]
            .is_array()
            .then(|| json!({"contents":response["contents"]}))
            .ok_or(failure);
    }
    let name = required(input, "name").map_err(|_| failure)?;
    let tool = session
        .mcp_tool(server, name)
        .await
        .map_err(|_| failure)?
        .unwrap_or(Value::Null);
    let callable = !tool.is_null()
        && tool["_meta"]["ui"]["visibility"]
            .as_array()
            .is_none_or(|v| v.iter().any(|name| name == "app"));
    if tag == "mcpApps.toolInfo" {
        let mut info =
            json!({"callable":callable,"readOnly":tool["annotations"]["readOnlyHint"]==true});
        if let Some(title) = tool["annotations"]["title"].as_str() {
            info["title"] = json!(title);
        }
        if !tool.is_null() {
            info["tool"] = tool;
        }
        return Ok(info);
    }
    if !callable {
        return Err("tool-not-callable");
    }
    if !input["arguments"].is_object() {
        return Err(failure);
    }
    let response = session
        .mcp_call(server, name, &input["arguments"])
        .await
        .map_err(|_| failure)?;
    if !response["content"].is_array() {
        return Err(failure);
    }
    Ok(response)
}
