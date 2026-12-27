//! Cursors name a source and a strict ordinal boundary. New turns appended between
//! requests cannot move an older page or expand a fork past its source run.
use super::*;
use crate::command::required;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::params;
const LIMIT: usize = 160;
const BUDGET: usize = 810_000;

struct Segment {
    thread: Value,
    runs: Option<String>,
}
impl Segment {
    fn id(&self) -> &str {
        self.thread["id"].as_str().unwrap()
    }
    fn marker(&self) -> Value {
        let id = self.id();
        let key = format!("turn-item:fork:{id}");
        let at = &self.thread["createdAt"];
        json!({"visibility":"synthetic","sourceThreadId":self.thread["forkedFrom"]["threadId"],
            "sourceItemId":key,"position":0,"item":{"id":key,"threadId":id,"runId":null,"nodeId":null,
            "providerThreadId":null,"providerTurnId":null,"nativeItemRef":null,"parentItemId":null,"ordinal":0,
            "status":"completed","title":"Forked from conversation","startedAt":null,"completedAt":at,"updatedAt":at,
            "type":"fork","source":self.thread["forkedFrom"],"targetThreadId":id}})
    }
}
fn chain(db: &Connection, id: &str) -> Result<Vec<Segment>> {
    let mut list = vec![Segment {
        thread: thread(db, id)?,
        runs: None,
    }];
    loop {
        let child = &list.last().unwrap().thread;
        let fork = &child["forkedFrom"];
        if fork["type"] != "run" || child["lineage"]["sideChat"] == true {
            break;
        }
        let parent = required(fork, "threadId")?;
        ensure!(
            list.len() < 64 && !list.iter().any(|s| s.id() == parent),
            "Circular fork"
        );
        let selected:Option<i64>=db.query_row("SELECT ordinal FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2",
            [parent,required(fork,"runId")?],|r|r.get(0)).optional()?;
        // The persisted membership wins over later rollbacks. Older projections
        // lack this snapshot, so reconstruct it using the time of the fork.
        let runs:String=db.query_row("SELECT json_group_array(r.run_id) FROM orchestration_v2_projection_runs r
            JOIN orchestration_v2_projection_threads child ON child.thread_id=?1
            WHERE r.thread_id=?2 AND r.ordinal<=?3 AND
            CASE WHEN child.fork_run_ids_json IS NOT NULL THEN r.run_id IN (SELECT value FROM json_each(child.fork_run_ids_json))
            ELSE r.status<>'rolled_back' OR r.completed_at IS NULL OR julianday(r.completed_at)>=julianday(?4) END",
            params![required(child,"id")?,parent,selected,required(child,"createdAt")?],|r|r.get(0))?;
        let parent = match thread(db, parent) {
            Ok(t) => t,
            Err(e)
                if matches!(
                    e.downcast_ref::<rusqlite::Error>(),
                    Some(rusqlite::Error::QueryReturnedNoRows)
                ) =>
            {
                break;
            }
            Err(e) => return Err(e),
        };
        list.push(Segment {
            thread: parent,
            runs: Some(runs),
        });
        if selected.is_none() {
            break;
        }
    }
    Ok(list)
}
pub(crate) fn shared_item(db: &Connection, thread: &str, item: &str) -> Result<Value> {
    for segment in chain(db, thread)? {
        let raw:Option<String>=db.query_row("SELECT payload_json FROM orchestration_v2_projection_turn_items
           WHERE thread_id=?1 AND turn_item_id=?2 AND (?3 IS NULL OR run_id IN (SELECT value FROM json_each(?3)))",
           params![segment.id(),item,segment.runs],|row|row.get(0)).optional()?;
        if let Some(raw) = raw {
            let value: Value = serde_json::from_str(&raw)?;
            ensure!(
                value["threadId"] == segment.id() && value["id"] == item,
                "Unexpected item"
            );
            return Ok(value);
        }
    }
    anyhow::bail!("Unknown shared item")
}
pub(crate) fn includes_attachment(
    db: &Connection,
    thread: &str,
    id: &str,
    share: &str,
) -> Result<bool> {
    for segment in chain(db, thread)? {
        let exists:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_messages m,
            json_each(m.payload_json, '$.attachments') f WHERE m.thread_id=?1 AND json_extract(f.value,'$.id')=?2
            AND (json_extract(m.payload_json,'$.context.guest') IS NULL OR json_extract(m.payload_json,'$.context.guest.shareId')=?4)
            AND (?3 IS NULL OR m.run_id IN (SELECT value FROM json_each(?3))))",
            params![segment.id(),id,segment.runs,share],|r|r.get(0))?;
        if exists {
            return Ok(true);
        }
    }
    Ok(false)
}

// Resume only the visible user/assistant text. The old installation's native sessions,
// attachments and tool results have no authority in a new profile.
pub(crate) fn portable(db: &Connection, thread: &Value, run: &str) -> Result<Option<String>> {
    let id = required(thread, "id")?;
    if thread["forkedFrom"]["type"] != "run"
        && !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM cadre_portable_threads WHERE thread_id=?1)",
            [id],
            |r| r.get::<_, bool>(0),
        )?
    {
        return Ok(None);
    }
    Ok(Some(transcript(db, thread, run, chain(db, id)?)?))
}

pub(crate) fn fork_delta(db: &Connection, thread: &Value, through: i64) -> Result<String> {
    let runs: String = db.query_row(
        "SELECT json_group_array(run_id) FROM orchestration_v2_projection_runs
        WHERE thread_id=?1 AND ordinal<=?2 AND status NOT IN ('queued','rolled_back')",
        params![required(thread, "id")?, through],
        |r| r.get(0),
    )?;
    transcript(
        db,
        thread,
        "",
        vec![Segment {
            thread: thread.clone(),
            runs: Some(runs),
        }],
    )
}

fn transcript(
    db: &Connection,
    thread: &Value,
    run: &str,
    segments: Vec<Segment>,
) -> Result<String> {
    let mut stmt = db.prepare("SELECT m.role,json_extract(m.payload_json,'$.text')
        FROM orchestration_v2_projection_messages m LEFT JOIN orchestration_v2_projection_runs r
          ON r.thread_id=m.thread_id AND r.run_id=m.run_id
        WHERE m.thread_id=?1 AND m.streaming=0 AND m.role IN ('user','assistant')
          AND m.run_id IS NOT ?2 AND (?4 IS NULL OR r.ordinal>=?4)
          AND NOT (r.status IS 'cancelled' AND json_extract(r.payload_json,'$.startedAt') IS NULL)
          AND (?3 IS NULL OR m.run_id IN (SELECT value FROM json_each(?3)))
          AND (r.status IS NULL OR r.status NOT IN ('queued','rolled_back') OR (?3 IS NOT NULL AND r.status='rolled_back'))
        ORDER BY m.created_at DESC,m.rowid DESC LIMIT 2000")?;
    let mut history = Vec::new();
    let mut bytes = 0;
    'segments: for segment in segments {
        ensure!(
            segment.thread["projectId"] == thread["projectId"],
            "Cannot resume a fork across projects"
        );
        let boundary: Option<i64> = db.query_row(
            "SELECT max(ordinal) FROM orchestration_v2_projection_runs
                WHERE thread_id=?1 AND status NOT IN ('queued','rolled_back')
                AND json_extract(payload_json,'$.freshContext')=1
                AND (?2 IS NULL OR run_id IN (SELECT value FROM json_each(?2)))",
            params![segment.id(), segment.runs],
            |r| r.get(0),
        )?;
        let mut rows = stmt.query(params![segment.id(), run, segment.runs, boundary])?;
        while let Some(row) = rows.next()? {
            let text = row.get::<_, Option<String>>(1)?.unwrap_or_default();
            if text.is_empty() {
                continue;
            }
            let msg = json!({"role":row.get::<_,String>(0)?,"text":text});
            bytes += serde_json::to_vec(&msg)?.len() + 1;
            if bytes > 512 * 1024 || history.len() == 2000 {
                ensure!(
                    !history.is_empty(),
                    "Previous message exceeds the context budget"
                );
                break 'segments;
            }
            history.push(msg);
        }
        if boundary.is_some() {
            break;
        }
    }
    history.reverse();
    Ok(serde_json::to_string(&history)?)
}

fn cursor(root: &str, source: &str, until: i64) -> String {
    URL_SAFE_NO_PAD.encode(serde_json::to_vec(&(root, source, until)).unwrap())
}
fn count_before(db: &Connection, s: &Segment, upper: i64) -> Result<u64> {
    if s.runs.is_none() {
        // Count the ordinal range from the index; only inspect item bodies for held user inputs.
        return Ok(db.prepare_cached("SELECT
            (SELECT count(*) FROM orchestration_v2_projection_turn_items WHERE thread_id=?1 AND ordinal<?2)
            - coalesce(sum(CASE WHEN r.status='rolled_back' THEN
                (SELECT count(*) FROM orchestration_v2_projection_turn_items i
                 WHERE i.thread_id=?1 AND i.run_id=r.run_id AND i.ordinal<?2)
              ELSE
                (SELECT count(*) FROM orchestration_v2_projection_turn_items i
                 WHERE i.thread_id=?1 AND i.run_id=r.run_id AND i.type='user_message'
                   AND i.ordinal<?2 AND json_extract(i.payload_json,'$.inputIntent') IS 'queued_turn')
              END),0)
            FROM orchestration_v2_projection_runs r
            WHERE r.thread_id=?1 AND (r.status IN ('rolled_back','queued')
              OR (r.status='cancelled' AND json_extract(r.payload_json,'$.startedAt') IS NULL))")?
            .query_row(params![s.id(),upper], |r|r.get(0))?);
    }
    Ok(db.query_row("SELECT count(*) FROM orchestration_v2_projection_turn_items i
        LEFT JOIN orchestration_v2_projection_runs r ON r.run_id=i.run_id AND r.thread_id=i.thread_id
        WHERE i.thread_id=?1 AND i.ordinal<?2 AND (i.run_id IS NULL OR i.run_id IN (SELECT value FROM json_each(?3)))
        AND NOT (i.type='user_message' AND json_extract(i.payload_json,'$.inputIntent') IS 'queued_turn'
          AND (r.status='queued' OR (r.status='cancelled' AND json_extract(r.payload_json,'$.startedAt') IS NULL)))",
        params![s.id(),upper,s.runs],|r|r.get(0))?)
}
pub(super) struct Window {
    pub items: Vec<Value>,
    pub cost: usize,
}

struct Budget {
    left: usize,
    bytes: usize,
    empty: bool,
    compact: bool,
    older: bool,
}

impl Budget {
    fn new(compact: bool, older: bool) -> Self {
        // Keep first paint small. History pages only send one copy of each item.
        let (left, bytes) = match (compact, older) {
            (true, true) => (900, 2_700_000),
            (true, false) => (96, 480_000),
            _ => (LIMIT, BUDGET),
        };
        Self {
            left,
            bytes,
            empty: true,
            compact,
            older,
        }
    }
}

fn window(
    db: &Connection,
    s: &Segment,
    until: i64,
    budget: &mut Budget,
) -> Result<(i64, bool, Window)> {
    let mut stmt=db.prepare_cached("SELECT ordinal,payload_json FROM orchestration_v2_projection_turn_items
        WHERE thread_id=?1 AND ordinal<?2 AND (?4 IS NULL OR run_id IS NULL OR run_id IN (SELECT value FROM json_each(?4))) ORDER BY ordinal DESC LIMIT ?3")?;
    let mut rows = stmt.query(params![s.id(), until, budget.left + 1, s.runs])?;
    let mut lower = until;
    let mut page = Window {
        items: Vec::new(),
        cost: 0,
    };
    let mut more = false;
    while let Some(row) = rows.next()? {
        if budget.left == 0 {
            more = true;
            break;
        }
        let bytes = row.get_ref(1)?.as_str()?.as_bytes();
        let mut item: Value = serde_json::from_slice(bytes)?;
        ensure!(item.is_object(), "Invalid projection record");
        let size = if budget.compact && wire::defer_output(&mut item) {
            serde_json::to_vec(&item)?.len()
        } else {
            bytes.len()
        };
        if size > budget.bytes && !budget.empty {
            more = true;
            break;
        }
        lower = row.get(0)?;
        budget.bytes = budget.bytes.saturating_sub(size);
        budget.left -= 1;
        budget.empty = false;
        page.cost += if budget.older { size } else { size * 2 + 192 };
        if item["type"] == "checkpoint" {
            trim_files(&mut item, false);
        }
        page.items.push(item);
    }
    page.items.reverse();
    Ok((lower, more, page))
}
fn sequence(db: &Connection, id: &str) -> Result<u64> {
    Ok(db.query_row(
        "SELECT coalesce(max(sequence),0) FROM orchestration_events
            WHERE aggregate_kind='thread' AND application_event_version=2 AND stream_id=?1",
        [id],
        |r| r.get(0),
    )?)
}

pub(super) fn read(
    db: &Connection,
    request: &Request,
    bounded: bool,
    raw: Option<&str>,
    snapshot: bool,
) -> Result<Value> {
    let id = &request.thread_id;
    let segments = chain(db, id)?;
    let (start, mut until) = if let Some(raw) = raw {
        ensure!(raw.len() < 4096, "Oversized cursor");
        let (root, source, end): (String, String, i64) =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(raw)?)?;
        ensure!(root == *id && end > 0, "Invalid cursor");
        (
            segments
                .iter()
                .position(|s| s.id() == source)
                .context("Stale fork")?,
            end,
        )
    } else {
        (0, i64::MAX)
    };
    let mut local = Value::Null;
    let mut items = Vec::new();
    let mut messages = Vec::new();
    let mut subagents = Vec::new();
    let mut budget = Budget::new(request.compact, raw.is_some());
    let mut next = None;
    let mut offset = 0u64;
    for (index, s) in segments.iter().enumerate().skip(start) {
        let (lower, more, page) = if bounded {
            let (lower, more, page) = window(db, s, until, &mut budget)?;
            (lower, more, Some(page))
        } else {
            (0, false, None)
        };
        let bounds = (s.runs.is_some() || bounded && (more || until != i64::MAX)).then_some((
            lower,
            until,
            s.runs.as_deref(),
        ));
        let mut part = if index == 0 && raw.is_none() {
            request.projection(db, bounds, page)?
        } else {
            let mut subset = Request::full(s.id().to_owned());
            subset.fields = Some(
                ["runs", "attempts", "turnItems", "messages", "subagents"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
            );
            let mut part = subset.projection(db, bounds, page)?;
            if s.runs.is_some() {
                for r in part["runs"].as_array_mut().unwrap() {
                    if r["status"] == "rolled_back" {
                        r["status"] = json!("completed");
                    }
                }
            }
            part["visibleTurnItems"] = visible_items(&part)?;
            part
        };
        let mut visible = std::mem::take(part["visibleTurnItems"].as_array_mut().unwrap());
        if index > 0 {
            for row in &mut visible {
                row["visibility"] = json!("inherited");
            }
        }
        if raw.is_some() {
            let ids: HashSet<_> = visible
                .iter()
                .filter_map(|r| r["item"]["messageId"].as_str())
                .collect();
            let agents: HashSet<_> = visible
                .iter()
                .filter_map(|r| r["item"]["subagentId"].as_str())
                .collect();
            messages.extend(
                part["messages"]
                    .as_array_mut()
                    .unwrap()
                    .drain(..)
                    .filter(|m| m["id"].as_str().is_some_and(|id| ids.contains(id))),
            );
            subagents.extend(
                part["subagents"]
                    .as_array_mut()
                    .unwrap()
                    .drain(..)
                    .filter(|m| m["id"].as_str().is_some_and(|id| agents.contains(id))),
            );
        } else if index == 0 {
            local = part;
        }
        items.extend(visible.into_iter().rev());
        if more {
            next = Some(cursor(id, s.id(), lower));
            offset = count_before(db, s, lower)?;
            for parent in &segments[index + 1..] {
                offset += 1 + count_before(db, parent, i64::MAX)?;
            }
            break;
        }
        if index + 1 < segments.len() {
            let mut marker = s.marker();
            if index > 0 {
                marker["visibility"] = json!("inherited")
            }
            items.push(marker);
        }
        until = i64::MAX;
    }
    items.reverse();
    for (i, row) in items.iter_mut().enumerate() {
        row["position"] = json!(offset + i as u64);
    }
    if raw.is_some() {
        let mut result = json!({"snapshotSequence":sequence(db,id)?, "nextCursor":next,"hasMoreHistory":next.is_some()});
        result["items"] = Value::Array(items);
        result["messages"] = Value::Array(messages);
        result["subagents"] = Value::Array(subagents);
        return Ok(result);
    }
    local["visibleTurnItems"] = Value::Array(items);
    if !snapshot {
        return Ok(local);
    }
    let mut result = json!({"snapshotSequence":sequence(db,id)?,"historyCursor":next,"hasMoreHistory":next.is_some(),
        "latestLocalTurnOrdinal":local["turnItems"].as_array().unwrap().last().map(|row|&row["ordinal"])});
    result["projection"] = local;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pages_survive_new_turns_and_stop_at_the_fork_run() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("../schema.sql"))?;
        for id in ["parent", "child"] {
            let mut thread = json!({"id":id,"createdAt":"2026-01-01T00:00:00Z","updatedAt":"2026-02-01T00:00:00Z"});
            if id == "child" {
                thread["forkedFrom"] = json!({"type":"run","threadId":"parent","runId":"old"});
            }
            db.execute("INSERT INTO orchestration_v2_projection_threads(thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,created_at,updated_at,payload_json)
                VALUES(?1,'p','title','codex','approval-required','default','a','b',?2)",params![id,thread.to_string()])?;
        }
        for (id, n) in [("old", 1), ("new", 2)] {
            db.execute("INSERT INTO orchestration_v2_projection_runs(run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
                VALUES(?1,'parent',?2,'codex','completed','a',?3)",params![id,n,json!({"id":id,"ordinal":n,"status":"completed"}).to_string()])?;
        }
        let insert = |n: i64, run: &str| -> Result<()> {
            let item = json!({"id":n.to_string(),"threadId":"parent","runId":run,"ordinal":n,"type":"assistant_message","text":"abc".repeat(5500)});
            db.execute("INSERT INTO orchestration_v2_projection_turn_items(turn_item_id,thread_id,run_id,ordinal,type,status,updated_at,payload_json)
                VALUES(?1,'parent',?2,?3,'assistant_message','completed','a',?4)",params![n.to_string(),run,n,item.to_string()])?;
            Ok(())
        };
        for n in 1..=170 {
            insert(n, "old")?;
        }
        insert(171, "new")?;
        // The parent continued for longer than an entire page after the fork.
        for n in 173..=336 {
            insert(n, "new")?;
        }
        db.execute("UPDATE orchestration_v2_projection_threads SET fork_run_ids_json=json_array('old') WHERE thread_id='child'",[])?;
        db.execute("UPDATE orchestration_v2_projection_runs SET status='rolled_back',completed_at='2025-12-31',payload_json=json_set(payload_json,'$.status','rolled_back') WHERE run_id='old'",[])?;
        assert_eq!(shared_item(&db, "child", "170")?["runId"], "old");
        assert!(shared_item(&db, "child", "171").is_err());
        assert_eq!(shared_item(&db, "parent", "171")?["runId"], "new");
        let request = Request::full("child".to_owned());
        let first = read(&db, &request, true, None, true)?;
        let mut page = first["projection"]["visibleTurnItems"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(page.pop().unwrap()["item"]["type"], "fork");
        insert(172, "new")?;
        let mut next = Some(required(&first, "historyCursor")?.to_owned());
        while let Some(cursor) = next {
            assert!(
                read(
                    &db,
                    &Request::full("parent".into()),
                    true,
                    Some(&cursor),
                    true
                )
                .is_err()
            );
            let previous = read(&db, &request, true, Some(&cursor), true)?;
            let mut older = previous["items"].as_array().unwrap().clone();
            older.append(&mut page);
            page = older;
            next = previous["nextCursor"].as_str().map(str::to_owned);
        }
        assert_eq!(page.len(), 170);
        for (i, row) in page.iter().enumerate() {
            assert_eq!(row["visibility"], "inherited");
            assert_eq!(row["position"], i);
            assert_eq!(row["item"]["ordinal"], i + 1);
        }
        Ok(())
    }
}
