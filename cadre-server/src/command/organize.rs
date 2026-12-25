//! Thread organization changes use the same transaction and receipts as edits.
//! Visits, tags and ordering must not promote a thread by changing its activity time.
use super::*;
use chrono::{DateTime, TimeDelta};
use regex::Regex;
use std::sync::LazyLock;

fn timestamp(value: &Value) -> Result<DateTime<Utc>> {
    Ok(DateTime::parse_from_rfc3339(value.as_str().context("Expected timestamp")?)?.to_utc())
}

fn wire(at: DateTime<Utc>) -> Value {
    Value::String(at.to_rfc3339_opts(SecondsFormat::Millis, true))
}

fn label(text: &str, max: usize) -> bool {
    text.encode_utf16().count() <= max && !text.chars().any(char::is_control)
}

pub(super) fn validate_group(group: &Value) -> Result<()> {
    let id = required(group, "id")?;
    ensure!(
        id.len() <= 64
            && id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
            && label(required(group, "name")?, 80)
            && group
                .as_object()
                .unwrap()
                .keys()
                .all(|k| matches!(k.as_str(), "id" | "name" | "icon")),
        "Invalid group"
    );
    let Some(icon) = group.get("icon") else {
        return Ok(());
    };
    let kind = required(icon, "kind")?;
    static LUCIDE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new("^[a-z0-9]+(-[a-z0-9]+)*$").unwrap());
    static MONOGRAM: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[\p{L}\p{N}][\p{L}\p{N}\p{M}\x{200c}\x{200d}]*$").unwrap());
    if kind == "emoji" {
        ensure!(
            label(required(icon, "emoji")?, 32) && icon.as_object().unwrap().len() == 2,
            "Invalid emoji"
        );
        return Ok(());
    }
    ensure!(
        icon.as_object().unwrap().len() == 3
            && matches!(
                required(icon, "color")?,
                "gray"
                    | "red"
                    | "orange"
                    | "amber"
                    | "yellow"
                    | "lime"
                    | "green"
                    | "emerald"
                    | "teal"
                    | "cyan"
                    | "sky"
                    | "blue"
                    | "indigo"
                    | "violet"
                    | "purple"
                    | "fuchsia"
                    | "pink"
                    | "rose"
            ),
        "Invalid icon color"
    );
    let (field, limit, pattern) = match kind {
        "lucide" => ("name", 64, &LUCIDE),
        "monogram" => ("text", 32, &MONOGRAM),
        _ => anyhow::bail!("Unsupported icon"),
    };
    let text = required(icon, field)?;
    ensure!(
        label(text, limit) && pattern.is_match(text),
        "Invalid group icon"
    );
    Ok(())
}

fn opens(old: &Value, now: i64, query: &str) -> Value {
    const DAY: i64 = 86_400_000;
    let query = query
        .trim()
        .trim_matches('"')
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let query: String = char::decode_utf16(query.encode_utf16().take(32))
        .map_while(Result::ok)
        .collect();
    let query = query.trim();
    let mut picks = Vec::new();
    if !query.is_empty() {
        picks.push(json!({"query":query,"at":now}));
    }
    for entry in old["picks"].as_array().into_iter().flatten() {
        if picks.len() >= 3 {
            break;
        }
        if entry["query"] != query && entry["at"].as_i64().is_some_and(|at| at >= now - 21 * DAY) {
            picks.push(entry.clone());
        }
    }
    let previous = old["openedAt"].as_i64();
    let last = old["scoredAt"].as_i64().or(previous);
    let opened = previous.unwrap_or(now).max(now);
    let mut score = old["score"].as_f64().unwrap_or_default();
    let mut scored = now;
    if let Some(at) = last {
        let age = now.saturating_sub(at);
        if age < 600_000 {
            scored = at;
        } else {
            score = score * 2f64.powf(-(age as f64) / (14 * DAY) as f64) + 1.0;
        }
    } else {
        score = 1.0;
    }
    let mut value = json!({"openedAt":opened,"score":score,"picks":picks});
    if scored != opened {
        value["scoredAt"] = json!(scored);
    }
    value
}

fn wake(thread: &mut Value, now: &str) {
    if !thread["snoozedUntil"].is_null() {
        thread["lastSnoozeWakeAt"] = json!(now);
    }
    thread["snoozedUntil"] = Value::Null;
    thread["snoozedAt"] = Value::Null;
}

fn settle(db: &Connection, input: &Value, thread: &mut Value, now: &str) -> Result<()> {
    allow_only(input, &["expectedLatestRunId", "settledAt"])?;
    let id = required(thread, "id")?;
    ensure_idle(db, id)?;
    ensure_no_open_tasks(db, id)?;
    ensure!(
        thread["pullRequests"]
            .as_array()
            .is_none_or(|links| links.iter().all(|link| link["watch"].is_null())),
        "A watch must be stopped first"
    );
    if input.get("expectedLatestRunId").is_some() {
        let latest:Option<String>=db.query_row("SELECT run_id FROM orchestration_v2_projection_runs WHERE thread_id=?1 ORDER BY ordinal DESC LIMIT 1",[id],|row|row.get(0)).optional()?;
        ensure!(
            latest.as_deref() == Some(required(input, "expectedLatestRunId")?),
            "Newer run"
        );
    }
    let at = input
        .get("settledAt")
        .map(timestamp)
        .transpose()?
        .map(wire)
        .unwrap_or_else(|| json!(now));
    let settled = thread["settledOverride"] == "settled"
        && !thread["settledAt"].is_null()
        && thread["pinnedAt"].is_null();
    if !settled || !thread["snoozedUntil"].is_null() || !thread["snoozedAt"].is_null() {
        thread["updatedAt"] = json!(now);
    }
    if !settled {
        thread["settledAt"] = at;
    }
    thread["settledOverride"] = json!("settled");
    if !thread["limitRecovery"].is_null() {
        thread["limitRecovery"]["autoResume"] = json!(false);
        thread["limitRecovery"]["snooze"] = json!(false);
    }
    if !thread["activeOrderKey"].is_null() {
        thread["unsettledAt"] = Value::Null;
    }
    for field in [
        "pinnedAt",
        "pinOrderKey",
        "activeOrderAt",
        "activeOrderKey",
        "snoozedAt",
        "snoozedUntil",
    ] {
        thread[field] = Value::Null;
    }
    Ok(())
}

pub(super) fn apply(
    db: &Connection,
    input: &Value,
    kind: &str,
    thread: &mut Value,
    now: &str,
) -> Result<&'static str> {
    let id = required(input, "threadId")?;
    ensure!(
        thread["archivedAt"].is_null()
            || matches!(
                kind,
                "thread.visit" | "thread.mark-unread" | "thread.tag.set" | "thread.group.set"
            ),
        "Archived thread"
    );
    let event = match kind {
        "thread.visit" => {
            allow_only(input, &["visitedAt", "opened", "searchQuery"])?;
            let at = timestamp(&input["visitedAt"])?;
            if thread["lastVisitedAt"].is_null() || at > timestamp(&thread["lastVisitedAt"])? {
                thread["lastVisitedAt"] = wire(at);
            }
            ensure!(
                input.get("opened").is_none_or(Value::is_boolean),
                "Invalid open"
            );
            if input["opened"] == true {
                let query = input
                    .get("searchQuery")
                    .map(|q| q.as_str().context("Invalid query"))
                    .transpose()?
                    .unwrap_or_default();
                ensure!(query.encode_utf16().count() <= 200, "Long query");
                thread["opens"] = opens(
                    &thread["opens"],
                    timestamp(&json!(now))?.timestamp_millis(),
                    query,
                );
            }
            "thread.visit-recorded"
        }
        "thread.mark-unread" => {
            allow_only(input, &[])?;
            let shell = shell::thread_rows(db, !thread["archivedAt"].is_null(), Some(id))?
                .pop()
                .context("Missing thread")?;
            let at = timestamp(&shell["latestRunCompletedAt"])?;
            thread["lastVisitedAt"] = wire(
                at.checked_sub_signed(TimeDelta::milliseconds(1))
                    .context("Invalid completion")?,
            );
            if !thread["snoozedUntil"].is_null()
                && timestamp(&thread["snoozedUntil"])? <= timestamp(&json!(now))?
            {
                let until = required(thread, "snoozedUntil")?.to_owned();
                wake(thread, &until);
            }
            "thread.marked-unread"
        }
        "thread.tag.set" => {
            allow_only(input, &["tag", "tagged"])?;
            let tag = required(input, "tag")?;
            ensure!(
                label(tag, 64) && input["tagged"].is_boolean(),
                "Invalid tag"
            );
            if thread["tags"].is_null() {
                thread["tags"] = json!([]);
            }
            let tags = thread["tags"].as_array_mut().context("Invalid tags")?;
            if input["tagged"] == false {
                tags.retain(|t| t != tag);
            } else if !tags.iter().any(|t| t == tag) {
                tags.push(json!(tag));
            }
            "thread.tags-updated"
        }
        "thread.group.set" => {
            allow_only(input, &["group", "expectedGroup"])?;
            ensure!(
                input
                    .get("expectedGroup")
                    .is_none_or(|v| v == &thread["group"]),
                "Group changed"
            );
            let group = input.get("group").context("Missing group")?;
            if !group.is_null() {
                validate_group(group)?;
            }
            thread["group"] = group.clone();
            "thread.tags-updated"
        }
        "thread.pin" => {
            allow_only(input, &["orderKey"])?;
            if thread["pinnedAt"].is_null() {
                thread["pinnedAt"] = json!(now);
                thread["updatedAt"] = json!(now);
                if input.get("orderKey").is_some() {
                    thread["pinOrderKey"] = json!(required(input, "orderKey")?);
                }
            }
            if thread["settledOverride"] == "settled" {
                thread["settledOverride"] = json!("active");
                thread["settledAt"] = Value::Null;
                thread["unsettledAt"] = json!(now);
                thread["updatedAt"] = json!(now);
            }
            if !thread["snoozedUntil"].is_null() {
                thread["updatedAt"] = json!(now);
            }
            wake(thread, now);
            "thread.pinned"
        }
        "thread.unpin" => {
            allow_only(input, &[])?;
            if !thread["pinnedAt"].is_null() {
                thread["updatedAt"] = json!(now);
            }
            thread["pinnedAt"] = Value::Null;
            thread["pinOrderKey"] = Value::Null;
            "thread.unpinned"
        }
        "thread.pin.reorder" => {
            allow_only(input, &["orderKey"])?;
            ensure!(!thread["pinnedAt"].is_null(), "Not pinned");
            let key = required(input, "orderKey")?;
            if thread["pinOrderKey"] != key {
                thread["updatedAt"] = json!(now);
            }
            thread["pinOrderKey"] = json!(key);
            "thread.pin-reordered"
        }
        "thread.active.reorder" => {
            allow_only(input, &["orderKey"])?;
            ensure!(
                thread["pinnedAt"].is_null() && thread["settledOverride"] != "settled",
                "Not active"
            );
            thread["activeOrderKey"] = json!(required(input, "orderKey")?);
            thread["activeOrderAt"] = json!(now);
            "thread.active-reordered"
        }
        "thread.auto-settle.set" => {
            allow_only(input, &["enabled"])?;
            let enabled = input["enabled"]
                .as_bool()
                .context("Expected auto-settle preference")?;
            if enabled != thread["autoSettleDisabledAt"].is_null() {
                thread["autoSettleDisabledAt"] = if enabled { Value::Null } else { json!(now) };
                thread["updatedAt"] = json!(now);
            }
            "thread.auto-settle-set"
        }
        "thread.auto-settle" => {
            allow_only(input, &["snapshotAt", "settledAt", "version"])?;
            let id = required(thread, "id")?;
            let version:Option<u64>=db.query_row("SELECT max(sequence) FROM orchestration_events WHERE aggregate_kind='thread' AND stream_id=?1",[id],|r|r.get(0))?;
            ensure!(
                input["version"] == json!(version)
                    && timestamp(&thread["updatedAt"])? <= timestamp(&input["snapshotAt"])?
                    && thread["pinnedAt"].is_null()
                    && thread["autoSettleDisabledAt"].is_null(),
                "Thread changed since snapshot"
            );
            settle(
                db,
                &json!({"threadId":id,"settledAt":input["settledAt"]}),
                thread,
                now,
            )?;
            "thread.settled"
        }
        "thread.settle" => {
            settle(db, input, thread, now)?;
            "thread.settled"
        }
        "thread.unsettle" => {
            allow_only(input, &["reason", "restoreUnsettledAt"])?;
            ensure!(input["reason"] == "user", "Invalid reason");
            if thread["settledOverride"] != "active" {
                thread["unsettledAt"] = match input.get("restoreUnsettledAt") {
                    None => json!(now),
                    Some(Value::Null) => Value::Null,
                    Some(value) => wire(timestamp(value)?),
                };
                thread["updatedAt"] = json!(now);
            }
            thread["settledOverride"] = json!("active");
            thread["settledAt"] = Value::Null;
            "thread.unsettled"
        }
        "thread.snooze" => {
            allow_only(input, &["snoozedUntil"])?;
            ensure_idle(db, id)?;
            let at = timestamp(&input["snoozedUntil"])?;
            ensure!(at > timestamp(&json!(now))?, "Snooze deadline has passed");
            thread["snoozedUntil"] = wire(at);
            thread["snoozedAt"] = json!(now);
            thread["updatedAt"] = json!(now);
            if !thread["limitRecovery"].is_null() {
                thread["limitRecovery"]["snooze"] = json!(false);
            }
            "thread.snoozed"
        }
        "thread.unsnooze" => {
            allow_only(input, &["reason"])?;
            ensure!(input["reason"] == "user", "Invalid reason");
            if !thread["snoozedUntil"].is_null() {
                thread["updatedAt"] = json!(now);
            }
            wake(thread, now);
            "thread.unsnoozed"
        }
        _ => anyhow::bail!("Unsupported command"),
    };
    Ok(event)
}
