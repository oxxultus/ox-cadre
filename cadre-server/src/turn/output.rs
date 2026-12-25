//! Command tails are live only for open rows. Persist one bounded result when the tool finishes.
use super::*;
use crate::{App, rpc::ServiceReply};
use cadre_provider_core::{Activity, CommandEvent};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::broadcast;

const LIMIT: usize = 16 * 1024;
const TRUNCATED: &str = "[… earlier output omitted …]\n";

#[derive(Default)]
pub(crate) struct Hub(Mutex<HashMap<String, Live>>);

struct Live {
    thread: String,
    text: String,
    truncated: bool,
    sent: Instant,
    updates: broadcast::Sender<Arc<Value>>,
}

fn trim(text: &mut String) -> bool {
    if text.len() <= LIMIT {
        return false;
    }
    let start = text.ceil_char_boundary(text.len() - LIMIT);
    *text = text[start..].to_owned();
    true
}

impl Live {
    fn frame(&self, running: bool) -> Value {
        json!({"kind":"replace","text":self.text,"running":running,"truncated":self.truncated})
    }
    fn append(&mut self, data: &str) {
        self.text.push_str(data);
        self.truncated |= trim(&mut self.text);
        if self.updates.receiver_count() > 0 && self.sent.elapsed() >= Duration::from_millis(80) {
            let _ = self.updates.send(Arc::new(self.frame(true)));
            self.sent = Instant::now();
        }
    }
}

impl Hub {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Live>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn close(&self, key: &str) {
        if let Some(live) = self.lock().remove(key) {
            let _ = live.updates.send(Arc::new(live.frame(false)));
        }
    }
}

pub(crate) async fn subscribe(app: App, input: Value) -> Result<ServiceReply, Value> {
    let error = json!({"_tag":"OrchestrationV2CommandOutputError","threadId":input["threadId"],"message":"Command output unavailable."});
    tokio::task::spawn_blocking(move || -> Result<ServiceReply> {
        let thread = required(&input, "threadId")?;
        let key = required(&input, "itemId")?;
        if let Some(live) = app.commands.lock().get(key) {
            ensure!(live.thread == thread, "Wrong thread");
            return Ok((live.frame(true), Some(live.updates.subscribe())));
        }
        let item = &app.store.item(thread, key)?["item"];
        ensure!(item["type"] == "command_execution", "Unknown command");
        let raw = item["output"].as_str().unwrap_or_default();
        let mut text = raw.strip_prefix(TRUNCATED).unwrap_or(raw).to_owned();
        let truncated = trim(&mut text) || raw.starts_with(TRUNCATED);
        Ok((
            json!({"kind":"replace","text":text,"running":false,"truncated":truncated}),
            None,
        ))
    })
    .await
    .ok()
    .and_then(Result::ok)
    .ok_or(error)
}

pub(crate) struct Tracker<'a> {
    app: &'a App,
    job: &'a Job,
    active: HashMap<String, String>,
    tools: HashMap<String, String>,
    pub(crate) apps: Vec<(String, cadre_provider_core::McpApp)>,
}

impl Drop for Tracker<'_> {
    fn drop(&mut self) {
        for key in self.active.values() {
            self.app.commands.close(key)
        }
    }
}

impl<'a> Tracker<'a> {
    pub(crate) fn new(app: &'a App, job: &'a Job) -> Self {
        Self {
            app,
            job,
            active: HashMap::new(),
            tools: HashMap::new(),
            apps: Vec::new(),
        }
    }

    pub(crate) async fn update(&mut self, event: CommandEvent) -> Result<()> {
        let (native, input, finish) = match event {
            CommandEvent::Start { id, input } => {
                if self.active.contains_key(&id) {
                    return Ok(());
                }
                (id, input, None)
            }
            CommandEvent::Delta { id, text } => {
                if let Some(key) = self.active.get(&id)
                    && let Some(live) = self.app.commands.lock().get_mut(key)
                {
                    live.append(&text)
                }
                return Ok(());
            }
            CommandEvent::Finish {
                id,
                input,
                output,
                exit_code,
                status,
            } => (id, input, Some((output, exit_code, status))),
        };
        ensure!(
            self.active.len() < 64 || self.active.contains_key(&native),
            "Too many active commands"
        );
        let insert = !self.active.contains_key(&native);
        let key = self
            .active
            .entry(native.clone())
            .or_insert_with(|| Uuid::new_v4().to_string())
            .clone();
        let finished = finish.is_some();
        let (output, code, status) = {
            let mut map = self.app.commands.lock();
            let live = map.entry(key.clone()).or_insert_with(|| Live {
                thread: self.job.thread.clone(),
                text: String::new(),
                truncated: false,
                sent: Instant::now() - Duration::from_secs(1),
                updates: broadcast::channel(32).0,
            });
            if let Some((final_text, code, status)) = finish {
                if let Some(text) = final_text.filter(|s| !s.is_empty()) {
                    live.text = text;
                    live.truncated = trim(&mut live.text);
                }
                let prefix = if live.truncated { TRUNCATED } else { "" };
                (Some(format!("{prefix}{}", live.text)), code, status)
            } else {
                (None, None, "running")
            }
        };
        let mut fields = serde_json::Map::new();
        if insert {
            fields.insert("input".to_owned(), json!(input));
        }
        if let Some(output) = output {
            fields.insert("output".to_owned(), json!(output));
        }
        if let Some(code) = code {
            fields.insert("exitCode".to_owned(), json!(code));
        }
        self.persist(key.clone(), "command_execution", insert, status, fields)
            .await?;
        if finished {
            self.active.remove(&native);
            self.app.commands.close(&key);
        }
        Ok(())
    }
    pub(crate) async fn activity(&mut self, event: Activity) -> Result<()> {
        let mut fields = serde_json::Map::new();
        let mut capture = None;
        let (kind, native, status) = match event {
            Activity::Tool {
                id,
                name,
                input,
                output,
                app,
                status,
            } => {
                capture = app;
                let insert = !self.tools.contains_key(&format!("dynamic_tool/{id}"));
                if insert || name.is_some() {
                    fields.insert("toolName".into(), json!(name));
                }
                let bounded = |v: &Value| v.to_string().len() <= LIMIT;
                if let Some(input) = input.filter(bounded) {
                    fields.insert("input".into(), input);
                } else if insert {
                    fields.insert("input".into(), Value::Null);
                }
                if let Some(mut output) = output.filter(bounded) {
                    // Only the verified resource capture may mint an app reference.
                    if let Some(fields) = output.as_object_mut() {
                        fields.remove("t3McpApp");
                    }
                    fields.insert("output".into(), output);
                }
                ("dynamic_tool", id, status)
            }
            Activity::File {
                id,
                path,
                operation,
                old_path,
                diff,
                status,
            } => {
                fields.insert("fileName".into(), json!(path));
                fields.insert("operation".into(), json!(operation));
                if let Some(before) = old_path {
                    fields.insert(
                        "changes".into(),
                        json!([{"operation":operation,"path":path,"oldPath":before}]),
                    );
                }
                if let Some(diff) = diff {
                    fields.insert("diffStr".into(), json!(diff));
                }
                ("file_change", id, status)
            }
        };
        let native = format!("{kind}/{native}");
        let previous = self.tools.remove(&native);
        let insert = previous.is_none();
        let key = previous.unwrap_or_else(|| Uuid::new_v4().to_string());
        if status == "running" {
            ensure!(self.tools.len() < 64, "Too many active tools");
            self.tools.insert(native, key.clone());
        }
        if let Some(info) = capture
            && self.apps.len() < 8
        {
            self.apps.push((key.clone(), info));
        }
        self.persist(key, kind, insert, status, fields).await
    }

    async fn persist(
        &self,
        id: String,
        kind: &'static str,
        insert: bool,
        status: &'static str,
        fields: serde_json::Map<String, Value>,
    ) -> Result<()> {
        let app = self.app.clone();
        let thread = self.job.thread.clone();
        let run = self.job.run.clone();
        let finished = status != "running";
        tokio::task::spawn_blocking(move || {
            app.store.commit_thread(&thread, None, |db, now| {
                let active: bool = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM cadre_acp_active WHERE thread_id=?1 AND run_id=?2)",
                    [&thread, &run],
                    |r| r.get(0),
                )?;
                ensure!(active, "Run ended");
                let mut item = if insert {
                    let mut value = new_item(db, &thread, &run, now)?;
                    value["id"] = json!(id);
                    value["type"] = json!(kind);
                    value
                } else {
                    let raw: String = db.query_row(
                        "SELECT payload_json FROM orchestration_v2_projection_turn_items
                         WHERE turn_item_id=?1 AND run_id=?2 AND thread_id=?3 AND type=?4 AND status='running'",
                        [id.as_str(), &run, &thread, kind],
                        |r| r.get(0),
                    )?;
                    serde_json::from_str(&raw)?
                };
                item["status"] = json!(status);
                item["updatedAt"] = json!(now);
                item["completedAt"] = json!(finished.then_some(now));
                item.as_object_mut().context("Invalid item")?.extend(fields);
                save_item(db, &item, insert)?;
                Ok(vec![Event::new("turn-item.updated", item, Some(&run))])
            })
        }).await??;
        Ok(())
    }
}

pub(super) fn interrupt(db: &Connection, thread: &str, run: &str, now: &str) -> Result<Vec<Event>> {
    let mut stmt=db.prepare("SELECT payload_json FROM orchestration_v2_projection_turn_items WHERE run_id=?1 AND thread_id=?2 AND type IN ('command_execution','dynamic_tool') AND status='running'")?;
    let pending = stmt
        .query_map([run, thread], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut events = vec![];
    for raw in pending {
        let mut item: Value = serde_json::from_str(&raw)?;
        item["status"] = json!("interrupted");
        item["updatedAt"] = json!(now);
        item["completedAt"] = json!(now);
        save_item(db, &item, false)?;
        events.push(Event::new("turn-item.updated", item, Some(run)));
    }
    Ok(events)
}
