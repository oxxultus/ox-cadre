//! Local message search. Results use message ids and occurrence counts from the visible timeline.
use crate::{App, command::required, detail, store::Store};
use anyhow::{Context, Result, ensure};
mod messages;
use messages::pattern;
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub fn handles(tag: &str) -> bool {
    matches!(
        tag,
        "orchestration.searchThread"
            | "orchestration.searchThreadStream"
            | "orchestration.searchThreads"
            | "orchestration.getThreadFamily"
            | "orchestration.getOlderSettledThreads"
    )
}

pub async fn call(app: &App, tag: String, input: Value) -> Result<Value, Value> {
    let fail = match tag.as_str() {
        "orchestration.searchThreads" => {
            json!({"_tag":"OrchestrationSearchThreadsError","message":"Failed to search threads"})
        }
        "orchestration.searchThread" | "orchestration.searchThreadStream" => {
            json!({"_tag":"OrchestrationV2SearchThreadError","cause":"Thread unavailable"})
        }
        _ => {
            json!({"_tag":"OrchestrationV2GetShellSnapshotError","message":"Could not read thread metadata"})
        }
    };
    let app = app.clone();
    let permit = app
        .readers
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| fail.clone())?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        match tag.as_str() {
            "orchestration.searchThreads" => messages(&app.store, &input),
            "orchestration.searchThread" | "orchestration.searchThreadStream" => {
                find(&app.store, &input)
            }
            _ => group(&app.store, &input, tag == "orchestration.getThreadFamily"),
        }
    })
    .await
    .map_err(|_| fail.clone())?
    .map_err(|_| fail)
}

fn project_matches(input: &Value, id: &Value) -> bool {
    input
        .get("projectIds")
        .is_none_or(|projects| projects.as_array().is_some_and(|ids| ids.contains(id)))
}

fn group(store: &Store, input: &Value, family: bool) -> Result<Value> {
    let mut snapshot = store.snapshot(false)?;
    let seq = snapshot["snapshotSequence"].clone();
    let threads = snapshot["threads"].as_array_mut().context("No threads")?;
    if family {
        let id = required(input, "threadId")?;
        let root = if store.db.is_none() {
            None
        } else {
            use rusqlite::OptionalExtension;
            store
                .connection()?
                .query_row(
                    "SELECT coalesce(json_extract(payload_json,'$.lineage.rootThreadId'),thread_id)
                FROM orchestration_v2_projection_threads WHERE thread_id=?1",
                    [id],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
        };
        threads.retain(|t| {
            root.as_ref()
                .is_some_and(|id| t["lineage"]["rootThreadId"] == *id || t["id"] == *id)
        });
        return Ok(json!({"snapshotSequence":seq,"threads":threads}));
    }
    let cursor = &input["before"];
    let before = chrono::DateTime::parse_from_rfc3339(required(cursor, "settledAt")?)?;
    let limit = input["limit"]
        .as_u64()
        .filter(|n| *n <= 50)
        .context("Invalid page size")? as usize;
    let mut counts = BTreeMap::<String, usize>::new();
    let mut rows = Vec::new();
    for thread in threads.drain(..) {
        let Some(date) = thread["settledAt"].as_str() else {
            continue;
        };
        let date = chrono::DateTime::parse_from_rfc3339(date)?;
        if !project_matches(input, &thread["projectId"])
            || date > before
            || date == before
                && cursor["threadId"]
                    .as_str()
                    .is_none_or(|id| thread["id"].as_str().is_none_or(|s| s <= id))
        {
            continue;
        }
        if limit == 0 {
            *counts
                .entry(required(&thread, "projectId")?.to_owned())
                .or_default() += 1;
        } else {
            rows.push((
                std::cmp::Reverse(date),
                required(&thread, "id")?.to_owned(),
                thread,
            ));
        }
    }
    rows.sort_unstable_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    let rows: Vec<_> = rows.into_iter().take(limit).map(|r| r.2).collect();
    let counts: Vec<_> = counts
        .into_iter()
        .map(|(project_id, count)| json!({"projectId":project_id,"count":count}))
        .collect();
    Ok(json!({"snapshotSequence":seq,"threads":rows,"counts":counts}))
}

fn find(store: &Store, input: &Value) -> Result<Value> {
    let query = pattern(required(input, "query")?)?;
    let id = required(input, "threadId")?;
    let state = store.projection(&detail::Request::full(id.to_owned()), true)?;
    let mut docs = Vec::new();
    let mut total = 0u64;
    let mut start = 0;
    for visible in state["projection"]["visibleTurnItems"]
        .as_array()
        .context("No timeline")?
    {
        let item = &visible["item"];
        if !matches!(
            item["type"].as_str(),
            Some("user_message" | "assistant_message")
        ) {
            continue;
        }
        let Some(text) = item["text"].as_str() else {
            continue;
        };
        let count = query.find_iter(text).count() as u64;
        if count == 0 {
            continue;
        }
        let entry = required(item, "messageId")?;
        if input["start"]["entryId"] == entry {
            start = total
                + input["start"]["occurrence"]
                    .as_u64()
                    .unwrap_or(0)
                    .min(count);
        }
        docs.push(json!({"entryId":entry,"runId":item["runId"],"count":count,"startIndex":total}));
        total += count;
    }
    let active = if let Some(index) = input["index"].as_u64() {
        index.min(total.saturating_sub(1))
    } else {
        let offset = input["offset"].as_i64().unwrap_or(0);
        (start as i128 + offset as i128).rem_euclid(total.max(1) as i128) as u64
    };
    let selected = docs
        .iter()
        .rposition(|row| row["startIndex"].as_u64().unwrap() <= active);
    let hit=selected.map(|index|{
        let row=&docs[index];
        json!({"entryId":row["entryId"],"runId":row["runId"],"occurrence":active-row["startIndex"].as_u64().unwrap()})
    });
    if docs.len() > 17 {
        let first = (selected.unwrap() + docs.len() - 8) % docs.len();
        docs.rotate_left(first);
        docs.truncate(17);
    }
    Ok(
        json!({"complete":true,"snapshotSequence":state["snapshotSequence"],"totalMatches":total,"activeIndex":active,"match":hit,"navigation":docs}),
    )
}

fn messages(store: &Store, input: &Value) -> Result<Value> {
    let query = required(input, "query")?;
    ensure!(query.encode_utf16().count() >= 2, "Short query");
    let limit = input["limit"].as_u64().unwrap_or(50);
    ensure!((1..=50).contains(&limit), "Bad limit");
    if store.db.is_none() || input["titlesOnly"] == true {
        return Ok(json!({"matches":[]}));
    }
    messages::find(
        &*store.connection()?,
        query,
        limit,
        input.get("projectIds").map(Value::to_string),
    )
}
