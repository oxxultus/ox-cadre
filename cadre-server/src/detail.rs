pub(crate) mod history;
pub(crate) mod wire;
use crate::store::Store;
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Request {
    pub thread_id: String,
    fields: Option<Vec<String>>,
    subagent_id: Option<String>,
    #[serde(default)]
    omit_checkpoint_files: bool,
    #[serde(skip)]
    compact: bool,
}

pub fn thread(db: &Connection, id: &str) -> Result<Value> {
    let raw: String = db.query_row(
        "SELECT payload_json FROM orchestration_v2_projection_threads
         WHERE thread_id=?1 AND deleted_at IS NULL",
        [id],
        |r| r.get(0),
    )?;
    let thread: Value = serde_json::from_str(&raw)?;
    ensure!(
        thread["id"] == id && thread["deletedAt"].is_null(),
        "Invalid thread"
    );
    Ok(thread)
}

// All SQL identifiers come from this list. Filter in SQLite before reading any payloads.
const RECORDS: &[(&str, &str, &str)] = &[
    ("runs", "runs", "ordinal, run_id"),
    ("attempts", "run_attempts", "run_id, attempt_ordinal"),
    ("nodes", "nodes", "started_at, node_id"),
    ("subagents", "subagents", "started_at, subagent_id"),
    (
        "providerSessions",
        "provider_sessions",
        "updated_at, provider_session_id",
    ),
    (
        "providerThreads",
        "provider_threads",
        "updated_at, provider_thread_id",
    ),
    (
        "providerTurns",
        "provider_turns",
        "ordinal, provider_turn_id",
    ),
    (
        "runtimeRequests",
        "runtime_requests",
        "created_at, runtime_request_id",
    ),
    ("messages", "messages", "created_at, message_id"),
    ("plans", "plans", "plan_id"),
    ("turnItems", "turn_items", "ordinal, turn_item_id"),
    (
        "checkpointScopes",
        "checkpoint_scopes",
        "created_at, scope_id",
    ),
    ("checkpoints", "checkpoints", "captured_at, checkpoint_id"),
    (
        "contextHandoffs",
        "context_handoffs",
        "updated_at, context_handoff_id",
    ),
    (
        "contextTransfers",
        "context_transfers",
        "updated_at, context_transfer_id",
    ),
];

impl Request {
    pub fn full(thread_id: String) -> Self {
        Self {
            thread_id,
            fields: None,
            subagent_id: None,
            omit_checkpoint_files: false,
            compact: false,
        }
    }
    fn projection(
        &self,
        db: &Connection,
        bounds: Option<(i64, i64, Option<&str>)>,
        mut page: Option<history::Window>,
    ) -> Result<Value> {
        let thread = thread(db, &self.thread_id)?;
        let mut projection =
            json!({"updatedAt":thread["updatedAt"],"thread":thread,"visibleTurnItems":[]});
        // Never label a partial history as complete. Reserve room for local visible rows and framing.
        let mut remaining = 3_800_000usize;
        for &(key, table, order) in RECORDS {
            if key == "turnItems"
                && let Some(window) = page.take()
            {
                remaining = remaining
                    .checked_sub(window.cost)
                    .context("Thread needs history paging")?;
                projection[key] = Value::Array(window.items);
                continue;
            }
            let mut records = Vec::new();
            if self
                .fields
                .as_ref()
                .is_none_or(|fields| fields.iter().any(|name| name == key))
            {
                let filter = match key {
                    "contextTransfers" => "source_thread_id=?1 OR target_thread_id=?1",
                    "providerSessions" => "provider_session_id IN (SELECT provider_session_id
                        FROM orchestration_v2_projection_provider_session_bindings WHERE thread_id=?1)",
                    "subagents" if self.subagent_id.is_some() => "thread_id=?1 AND subagent_id=?2",
                    _ => "thread_id=?1",
                };
                let window = match (bounds, key) {
                    (Some(_), "turnItems") => {
                        " AND ordinal>=?2 AND ordinal<?3 AND (?4 IS NULL OR run_id IS NULL OR run_id IN (SELECT value FROM json_each(?4)))"
                    }
                    (Some(_), "nodes") => {
                        // Keep live work and run roots available even when their items are off-page.
                        " AND (kind='root_turn' OR status IN ('running','pending','waiting') OR node_id IN (
                            SELECT node_id FROM orchestration_v2_projection_turn_items
                            WHERE thread_id=?1 AND ordinal>=?2 AND ordinal<?3
                            AND (?4 IS NULL OR run_id IS NULL OR run_id IN (SELECT value FROM json_each(?4)))))"
                    }
                    (Some(_), "checkpoints") => {
                        " AND (status IN ('pending','running') OR run_id IS NULL OR run_id IN (
                            SELECT run_id FROM orchestration_v2_projection_turn_items
                            WHERE thread_id=?1 AND ordinal>=?2 AND ordinal<?3
                            AND (?4 IS NULL OR run_id IN (SELECT value FROM json_each(?4)))))"
                    }
                    (Some(_), "messages") => {
                        " AND message_id IN (SELECT json_extract(payload_json,'$.messageId') FROM orchestration_v2_projection_turn_items WHERE thread_id=?1 AND ordinal>=?2 AND ordinal<?3 AND type IN ('user_message','assistant_message') AND (?4 IS NULL OR run_id IS NULL OR run_id IN (SELECT value FROM json_each(?4))))"
                    }
                    (Some(_), "subagents") => {
                        " AND ((?4 IS NULL AND status IN ('running','pending','waiting')) OR subagent_id IN (SELECT json_extract(payload_json,'$.subagentId') FROM orchestration_v2_projection_turn_items WHERE thread_id=?1 AND ordinal>=?2 AND ordinal<?3 AND type='subagent' AND (?4 IS NULL OR run_id IS NULL OR run_id IN (SELECT value FROM json_each(?4)))))"
                    }
                    _ => "",
                };
                let sql = format!(
                    "SELECT payload_json FROM orchestration_v2_projection_{table}
                    WHERE ({filter}){window} ORDER BY {order}"
                );
                let mut query = db.prepare_cached(&sql)?;
                query.raw_bind_parameter(1, &self.thread_id)?;
                if !window.is_empty()
                    && let Some((lower, until, runs)) = bounds
                {
                    query.raw_bind_parameter(2, lower)?;
                    query.raw_bind_parameter(3, until)?;
                    query.raw_bind_parameter(4, runs)?;
                } else if key == "subagents"
                    && let Some(id) = &self.subagent_id
                {
                    query.raw_bind_parameter(2, id)?;
                }
                let mut rows = query.raw_query();
                while let Some(row) = rows.next()? {
                    let bytes = row.get_ref(0)?.as_str()?.as_bytes();
                    let cost = if key == "turnItems" {
                        bytes.len() * 2 + 192
                    } else {
                        bytes.len() + 1
                    };
                    remaining = remaining
                        .checked_sub(cost)
                        .context("Thread needs history paging")?;
                    let mut record: Value = serde_json::from_slice(bytes)?;
                    ensure!(record.is_object(), "Invalid projection record");
                    if key == "contextHandoffs" {
                        let handoff = record.as_object_mut().unwrap();
                        handoff.remove("history");
                        handoff.remove("bodyOmitted");
                        record["summaryText"] = json!("");
                        if let Some(delivery) = record.get_mut("delivery").filter(|v| v.is_object())
                        {
                            *delivery = json!({"nativeThreadId":delivery["nativeThreadId"],"status":delivery["status"],"itemIds":[]});
                        }
                    }
                    if key == "checkpoints"
                        || (key == "turnItems" && record["type"] == "checkpoint")
                    {
                        trim_files(&mut record, self.omit_checkpoint_files);
                    }
                    records.push(record);
                }
            }
            projection[key] = Value::Array(records);
        }
        if self.fields.is_none() {
            projection["visibleTurnItems"] = visible_items(&projection)?;
        }
        Ok(projection)
    }
}

fn trim_files(record: &mut Value, omit_files: bool) {
    if let Some(files) = record["files"].as_array()
        && (omit_files || files.len() > 200)
    {
        let count = files.len();
        if record["filesTotal"].is_null() {
            let (additions, deletions) = files.iter().fold((0u64, 0u64), |(a, d), f| {
                (
                    a.saturating_add(f["additions"].as_u64().unwrap_or(0)),
                    d.saturating_add(f["deletions"].as_u64().unwrap_or(0)),
                )
            });
            record["filesTotal"] =
                json!({"count":count,"additions":additions,"deletions":deletions});
        }
        record["files"] = json!([]);
    }
}

// Same visibility rules as createOrchestrationV2TurnItemVisibility in the shared client.
fn visible_items(p: &Value) -> Result<Value> {
    let mut rolled_back = HashSet::new();
    let mut held = HashSet::new();
    for run in p["runs"].as_array().unwrap() {
        let id = run["id"].as_str().context("Invalid run")?;
        if run["status"] == "rolled_back" {
            rolled_back.insert(id);
        }
        if run["status"] == "queued" || (run["status"] == "cancelled" && run["startedAt"].is_null())
        {
            held.insert(id);
        }
    }
    let superseded: HashSet<_> = p["attempts"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| a["status"] == "superseded")
        .filter_map(|a| Some((a["runId"].as_str()?, a["rootNodeId"].as_str()?)))
        .collect();
    let items = p["turnItems"].as_array().unwrap();
    let interrupted: HashSet<_> = items
        .iter()
        .filter(|i| i["type"] == "run_interrupt_request" && i["status"] != "cancelled")
        .filter_map(|i| i["runId"].as_str())
        .collect();
    let mut visible = Vec::new();
    for item in items {
        ensure!(item["threadId"] == p["thread"]["id"], "Invalid item owner");
        if let Some(run) = item["runId"].as_str()
            && (rolled_back.contains(run)
                || (held.contains(run)
                    && item["type"] == "user_message"
                    && item["inputIntent"] == "queued_turn")
                || (item["type"] == "run_interrupt_result"
                    && !interrupted.contains(run)
                    && item["nodeId"]
                        .as_str()
                        .is_some_and(|node| superseded.contains(&(run, node)))))
        {
            continue;
        }
        visible.push(json!({"position":visible.len(),"visibility":"local",
            "sourceThreadId":item["threadId"],"sourceItemId":item["id"],"item":item}));
    }
    Ok(Value::Array(visible))
}

impl Store {
    pub fn projection(&self, request: &Request, snapshot: bool) -> Result<Value> {
        self.timeline(request, snapshot, false, None)
    }
    pub(crate) fn bounded(&self, id: String, cursor: Option<&str>) -> Result<Value> {
        self.timeline(&Request::full(id), true, true, cursor)
    }
    pub(crate) fn page(
        &self,
        id: String,
        cursor: Option<&str>,
        options: wire::Options,
    ) -> Result<Value> {
        let mut request = Request::full(id);
        request.compact = options.bodies;
        let mut result = self.timeline(&request, true, true, cursor)?;
        options.encode(&mut result);
        Ok(result)
    }
    fn timeline(
        &self,
        request: &Request,
        snapshot: bool,
        bounded: bool,
        cursor: Option<&str>,
    ) -> Result<Value> {
        if self.db.is_none() {
            return Err(rusqlite::Error::QueryReturnedNoRows.into());
        }
        let connection = self.connection()?;
        // Immutable backups already hold a read transaction for their entire lifetime.
        let transaction = connection
            .is_autocommit()
            .then(|| connection.unchecked_transaction())
            .transpose()?;
        let db = transaction.as_deref().unwrap_or(&connection);
        if request.fields.is_some() {
            return request.projection(db, None, None);
        }
        history::read(db, request, bounded, cursor, snapshot)
    }

    pub fn item(&self, thread_id: &str, item_id: &str) -> Result<Value> {
        let db = self.connection()?;
        let raw: Option<String> = db
            .query_row(
                "SELECT i.payload_json FROM orchestration_v2_projection_turn_items i
            JOIN orchestration_v2_projection_threads t ON t.thread_id=i.thread_id
            WHERE i.thread_id=?1 AND i.turn_item_id=?2 AND t.deleted_at IS NULL",
                [thread_id, item_id],
                |row| row.get(0),
            )
            .optional()?;
        let item: Option<Value> = raw.as_deref().map(serde_json::from_str).transpose()?;
        Ok(json!({"item":item}))
    }
}
