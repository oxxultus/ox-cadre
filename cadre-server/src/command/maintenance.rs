use super::*;
use crate::App;
use chrono::{DateTime, TimeDelta};

fn date(v: &Value) -> Option<DateTime<Utc>> {
    Some(DateTime::parse_from_rfc3339(v.as_str()?).ok()?.to_utc())
}

fn due(
    t: &Value,
    now: DateTime<Utc>,
    (days, merge, keep): (Option<i64>, bool, bool),
    last: &str,
) -> Option<DateTime<Utc>> {
    let wake = date(&t["snoozedUntil"]);
    let snoozed = wake.is_some_and(|v| v > now);
    if !t["archivedAt"].is_null()
        || !t["deletedAt"].is_null()
        || !t["autoSettleDisabledAt"].is_null()
        || !t["pinnedAt"].is_null()
        || t["settledOverride"] == "settled"
        || (t["settledOverride"] == "active" && (!snoozed || t["snoozedAt"].is_null()))
        || t["limitRecovery"]["autoResume"] == true
        || !t["delegatedFrom"].is_null()
        || t["guestShare"]["messages"]
            .as_array()
            .is_some_and(|ms| ms.iter().any(|m| m["status"] == "pending"))
        || !crate::peers::handoff::writable(t)
    {
        return None;
    }
    let links: Vec<_> = t["pullRequests"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|l| l["source"] != "stack-dismissed")
        .collect();
    if links.iter().any(|l| !l["watch"].is_null()) {
        return None;
    }
    let activity = date(&t["updatedAt"])?;
    let anchor = DateTime::parse_from_rfc3339(last)
        .ok()?
        .to_utc()
        .max(date(&t["createdAt"])?);
    if !links.is_empty()
        && links
            .iter()
            .all(|l| matches!(l["snapshot"]["state"].as_str(), Some("merged" | "closed")))
        && links.iter().filter(|l| l["source"] != "stack").any(|l| {
            let pr = &l["snapshot"];
            let time = if pr["state"] == "merged" {
                if !merge && l["reviewTarget"] != true {
                    return false;
                }
                &pr["mergedAt"]
            } else {
                &pr["closedAt"]
            };
            date(time).is_some_and(|at| {
                at >= anchor && at <= now && date(&t["snoozedAt"]).is_none_or(|s| at >= s)
            })
        })
    {
        return Some(activity);
    }
    if snoozed
        || (keep
            && (!links.is_empty()
                || !t["linkedPullRequest"].is_null()
                || !t["branchPullRequest"].is_null()))
    {
        return None;
    }
    let last = [
        Some(activity),
        wake,
        date(&t["lastSnoozeWakeAt"]),
        Some(anchor),
        date(&t["lastVisitedAt"]),
    ]
    .into_iter()
    .flatten()
    .max()?;
    (last < now.checked_sub_signed(TimeDelta::try_days(days?)?)?).then_some(last)
}

fn sweep(app: &App) -> Result<()> {
    crate::turn::delegation::deliver_pending(app)?;
    let db = app.store.connection()?;
    let now = Utc::now();
    let mut stmt=db.prepare("SELECT t.payload_json,coalesce((SELECT max(created_at) FROM orchestration_v2_projection_messages m WHERE m.thread_id=t.thread_id AND role='user'),t.created_at),
      (SELECT max(sequence) FROM orchestration_events e WHERE aggregate_kind='thread' AND stream_id=t.thread_id)
      FROM orchestration_v2_projection_threads t JOIN projection_projects p USING(project_id)
      WHERE t.deleted_at IS NULL AND t.archived_at IS NULL AND p.deleted_at IS NULL AND p.archived_at IS NULL
        AND json_extract(t.payload_json,'$.settledOverride') IS NOT 'settled'
        AND (json_extract(t.payload_json,'$.limitRecovery.autoResume')=1 OR json_extract(t.payload_json,'$.autoSettleDisabledAt') IS NULL)")?;
    let mut rows = stmt.query([])?;
    let mut tasks = vec![];
    while let Some(row) = rows.next()? {
        let t: Value = serde_json::from_str(row.get_ref(0)?.as_str()?)?;
        let id = required(&t, "id")?;
        let r = &t["limitRecovery"];
        if r["autoResume"] == true && date(&r["resetAt"]).is_some_and(|at| at <= now) {
            tasks.push((id.to_owned(), r.clone()));
        } else if let Some(at) = due(
            &t,
            now,
            app.settings.settlement(required(&t, "projectId")?),
            row.get_ref(1)?.as_str()?,
        ) {
            let version: Option<u64> = row.get(2)?;
            tasks.push((id.to_owned(),json!({"type":"thread.auto-settle","threadId":id,"commandId":Uuid::new_v4().to_string(),"snapshotAt":now,"settledAt":at,"version":version})));
        }
    }
    drop(rows);
    drop(stmt);
    drop(db);
    for (id, input) in tasks {
        if input["autoResume"] == true {
            let _ = crate::provider::recover(app.clone(), &id, &input);
        } else if let Some(manager) = &app.terminals {
            let _ = manager.settle(&app.store, &input, &id);
        } else {
            let _ = app.store.dispatch(&input);
        }
    }
    Ok(())
}

pub(crate) fn start(app: &App) {
    if !app.store.can_edit() {
        return;
    }
    let owner = Arc::downgrade(app);
    tokio::spawn(async move {
        while let Some(app) = owner.upgrade() {
            if !matches!(
                tokio::task::spawn_blocking(move || sweep(&app)).await,
                Ok(Ok(()))
            ) {
                eprintln!("Could not check scheduled thread actions");
            }
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        }
    });
}
