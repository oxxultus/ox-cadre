//! A named wait follows replies and restart continuations of that run, never
//! a newer unrelated user prompt in the same conversation.
use super::*;
use std::collections::{HashMap, HashSet};

#[derive(Default)]
struct Messages {
    parents: Vec<String>,
    ordinary: bool,
    user: bool,
    notice: bool,
    monitor: bool,
    report: bool,
}

struct Run {
    id: String,
    ordinal: i64,
    status: String,
    began: bool,
    end: i64,
    held: bool,
    restart: Option<String>,
    lost: Value,
    report: bool,
    messages: Messages,
}
impl Run {
    fn summary(&self) -> Value {
        let interrupted = matches!(self.status.as_str(), "completed" | "cancelled")
            && self.lost.as_array().into_iter().flatten().any(awaited);
        json!({"runId":self.id,"status":if interrupted{"interrupted"}else{&self.status}})
    }
}

fn awaited(task: &Value) -> bool {
    task["awaited"] == true || !matches!(task["kind"].as_str(), Some("shell" | "monitor"))
}

fn history(db: &Connection, thread: &str) -> Result<Vec<Run>> {
    let mut messages = HashMap::<String, Messages>::new();
    let mut query=db.prepare(
        "SELECT run_id,role,json_extract(payload_json,'$.createdBy'),
            json_extract(payload_json,'$.notification.source.kind'),json_extract(payload_json,'$.notification.outcome'),
            coalesce(json_extract(payload_json,'$.delegatedCompletion.parentRunId'),json_extract(payload_json,'$.notification.sourceRunId')),
            length(trim(json_extract(payload_json,'$.text')))>0
        FROM orchestration_v2_projection_messages WHERE thread_id=?1 AND run_id IS NOT NULL AND role IN ('user','assistant')")?;
    let mut rows = query.query([thread])?;
    while let Some(r) = rows.next()? {
        let m = messages.entry(r.get(0)?).or_default();
        if r.get::<_, String>(1)? == "assistant" {
            m.report |= r.get::<_, Option<bool>>(6)?.unwrap_or(false);
            continue;
        }
        let kind = r.get::<_, Option<String>>(3)?;
        m.notice |= kind.is_some();
        m.ordinary |= kind.is_none();
        m.user |= kind.is_none() && r.get::<_, Option<String>>(2)?.as_deref() == Some("user");
        m.monitor |= kind.as_deref() == Some("monitor")
            && r.get::<_, Option<String>>(4)?.as_deref() == Some("updated");
        if let Some(id) = r.get(5)? {
            m.parents.push(id);
        }
    }
    let mut query=db.prepare(
        "SELECT run_id,ordinal,status,completed_at,json_extract(payload_json,'$.startedAt') IS NOT NULL,
            coalesce(json_extract(payload_json,'$.queueHeld'),0),json_extract(payload_json,'$.restartContinuationOfRunId'),
            json_extract(payload_json,'$.restartCancelledBackgroundWork'),json_type(payload_json,'$.output') IS 'object'
         FROM orchestration_v2_projection_runs WHERE thread_id=?1 ORDER BY ordinal")?;
    let mut rows = query.query([thread])?;
    let mut runs = Vec::new();
    while let Some(r) = rows.next()? {
        let id: String = r.get(0)?;
        let messages = messages.remove(&id).unwrap_or_default();
        let end = r
            .get::<_, Option<String>>(3)?
            .map(|s| chrono::DateTime::parse_from_rfc3339(&s).map(|t| t.timestamp_millis()))
            .transpose()?
            .unwrap_or(i64::MAX);
        runs.push(Run {
            id,
            ordinal: r.get(1)?,
            status: r.get(2)?,
            end,
            began: r.get(4)?,
            held: r.get(5)?,
            restart: r.get(6)?,
            lost: serde_json::from_str(r.get::<_, Option<String>>(7)?.as_deref().unwrap_or("[]"))?,
            report: messages.report || r.get(8)?,
            messages,
        });
    }
    Ok(runs)
}

fn pending(db: &Connection, thread: &str, ignored: &HashSet<&str>) -> Result<bool> {
    let mut tasks=db.prepare(
        "SELECT run_id FROM orchestration_v2_projection_subagents WHERE thread_id=?1
            AND (status IN ('pending','running','waiting') OR (status!='idle'
                AND json_extract(payload_json,'$.completionDelivery.state') IN ('pending','claimed')))
         UNION ALL
         SELECT json_extract(task.value,'$.runId') FROM orchestration_v2_projection_provider_threads p,
            json_each(p.payload_json,'$.pendingBackgroundTasks') task
            WHERE p.thread_id=?1 AND (json_extract(task.value,'$.awaited')=1 OR
                json_extract(task.value,'$.kind') IN ('subagent','background_task'))")?;
    let mut rows = tasks.query([thread])?;
    while let Some(row) = rows.next()? {
        if row
            .get::<_, Option<String>>(0)?
            .is_none_or(|id| !ignored.contains(id.as_str()))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn result(db: &Connection, thread: &str, named: Option<&str>) -> Result<Option<Value>> {
    let runs = history(db, thread)?;
    let mut ignored = HashSet::new();
    if let Some(id) = named {
        let by_id: HashMap<_, _> = runs.iter().map(|r| (r.id.as_str(), r)).collect();
        let anchor = *by_id.get(id).context("Unknown run")?;
        if !anchor.began && anchor.restart.is_none() {
            return Ok(Some(anchor.summary()));
        }
        let mut continued = HashSet::new();
        let mut parent = anchor.restart.as_deref();
        while let Some(prev) = parent
            && continued.insert(prev)
        {
            parent = by_id.get(prev).and_then(|r| r.restart.as_deref());
        }
        for r in &runs {
            let skip = if r.ordinal < anchor.ordinal {
                !continued.contains(r.id.as_str())
            } else if r.ordinal == anchor.ordinal {
                false
            } else if let Some(source) = r.restart.as_deref() {
                ignored.contains(source)
                    && !by_id.get(source).is_some_and(|prev| {
                        prev.lost.as_array().into_iter().flatten().any(|task| {
                            awaited(task)
                                && task["runId"]
                                    .as_str()
                                    .is_some_and(|owner| !ignored.contains(owner))
                        })
                    })
            } else {
                let m = &r.messages;
                (m.ordinary || !m.parents.is_empty())
                    && m.parents.iter().all(|p| ignored.contains(p.as_str()))
            };
            if skip {
                ignored.insert(r.id.as_str());
            }
        }
    }
    let mut candidates = Vec::new();
    for r in &runs {
        if ignored.contains(r.id.as_str())
            || r.status == "rolled_back"
            || r.messages.monitor && matches!(r.status.as_str(), "completed" | "queued")
        {
            continue;
        }
        match r.status.as_str() {
            "queued" if r.held && !r.messages.user => continue,
            "completed" | "failed" | "cancelled" | "interrupted" => {
                if r.began || r.ordinal == 1 {
                    candidates.push(r);
                }
            }
            _ => return Ok(None),
        }
    }
    if pending(db, thread, &ignored)? {
        return Ok(None);
    }
    candidates.sort_unstable_by_key(|r| (r.end, r.ordinal));
    let Some(last) = candidates.pop() else {
        return Ok(runs
            .iter()
            .rev()
            .find(|r| !ignored.contains(r.id.as_str()))
            .map(Run::summary));
    };
    if last.status == "completed" && last.messages.notice && !last.messages.ordinary && !last.report
    {
        for r in candidates.into_iter().rev() {
            if r.report {
                return Ok(Some(r.summary()));
            }
            if !r.messages.notice || r.messages.ordinary {
                break;
            }
        }
    }
    Ok(Some(last.summary()))
}
