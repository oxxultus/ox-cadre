use super::*;
use std::collections::HashMap;

fn legacy(db: &Connection) -> bool {
    db.table_exists(None, "workflow_runs").unwrap_or(false)
}
fn rows(db: &Connection, sql: &str, args: &[&dyn rusqlite::ToSql]) -> Result<Vec<Value>> {
    let mut stmt = db.prepare(sql)?;
    let mut out = Vec::new();
    for line in stmt.query_map(args, |r| r.get::<_, String>(0))? {
        out.push(serde_json::from_str(&line?)?)
    }
    Ok(out)
}

const ARCHIVE:&str="SELECT json_object('runId',run_id,'workflow',workflow,'version',version,'title',title,
'status',status,'detail',detail,'result',NULL,'pauses',pauses,'retired',json('true'),'resumesAt',NULL,
'parentRunId',parent_run_id,'parentStep',parent_wait,'tags',json(coalesce(tags_json,'[]')),
'startedAt',started_at,'updatedAt',updated_at,'endedAt',ended_at) FROM workflow_runs";

pub(super) fn get(db: &Connection, id: &str) -> Result<Value> {
    if let Ok(s) = engine::load(db, id) {
        let mut detail = json!({"run":s["run"],"questions":s["questions"],"steps":s["steps"],"references":s["references"],"children":[]});
        if s["agentMessage"].is_string() {
            detail["agentMessage"] = s["agentMessage"].clone();
        }
        return Ok(detail);
    }
    ensure!(legacy(db), "Workflow not found");
    let run = rows(db, &format!("{ARCHIVE} WHERE run_id=?1"), &[&id])?
        .pop()
        .context("Unknown workflow run")?;
    let steps=rows(db,"SELECT json_object('name',name,'kind',kind,'status',status,'attempts',attempts,'detail',detail,
 'threadId',thread_id,'environmentId',environment_id,'result',json(result_json),'said',said,'startedAt',started_at,'endedAt',ended_at)
 FROM workflow_steps WHERE run_id=?1 ORDER BY rowid",&[&id])?;
    let refs=rows(db,"SELECT json_object('kind',kind,'key',key,'address',json(address_json),'title',title,'url',url,'state',state,'steps',json(steps_json),'origin',origin)
 FROM workflow_run_references WHERE run_id=?1",&[&id])?;
    let children = rows(db, &format!("{ARCHIVE} WHERE parent_run_id=?1"), &[&id])?;
    Ok(json!({"run":run,"steps":steps,"references":refs,"questions":[],"children":children}))
}

fn questions(db: &Connection, id: Option<&str>) -> Result<Vec<Value>> {
    rows(
        db,
        "SELECT question.value FROM cadre_flow_runs AS r, json_each(r.state,'$.questions') AS question
         WHERE r.status IN ('running','waiting','paused') AND (?1 IS NULL OR r.id=?1)
         ORDER BY r.started DESC,r.rowid DESC,question.key",
        &[&id],
    )
}

pub(super) fn counts(db: &Connection) -> Result<Value> {
    let archived: i64 = if legacy(db) {
        db.query_row("SELECT count(*) FROM workflow_runs", [], |r| r.get(0))?
    } else {
        0
    };
    let (total, active, needs): (i64, i64, i64) = db.query_row(
        "SELECT (SELECT count(*) FROM cadre_flow_runs), count(*),
         coalesce(sum(CASE WHEN status='paused' THEN 1 ELSE json_array_length(state,'$.questions') END),0)
         FROM cadre_flow_runs WHERE status IN ('running','waiting','paused')",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    Ok(json!({"active":active,"total":total+archived,"needsYou":needs}))
}

pub(super) fn snapshot(db: &Connection, previous: Option<&Value>) -> Result<Value> {
    let mut runs = rows(
        db,
        "SELECT summary FROM cadre_flow_runs WHERE status IN ('running','waiting','paused')
         OR id IN (SELECT id FROM cadre_flow_runs ORDER BY started DESC, rowid DESC LIMIT 100)
         ORDER BY started DESC, rowid DESC",
        &[],
    )?;
    if legacy(db) {
        runs.extend(rows(
            db,
            &format!("{ARCHIVE} ORDER BY started_at DESC, run_id LIMIT 100"),
            &[],
        )?);
        runs.sort_by(|a, b| b["startedAt"].as_str().cmp(&a["startedAt"].as_str()));
    }
    let mut qs = questions(db, None)?;
    let mut bytes = 0;
    let limit = qs
        .iter()
        .take_while(|q| {
            bytes += q.to_string().len();
            bytes < 1_000_000
        })
        .count();
    let omitted = qs.len() - limit;
    qs.truncate(limit);
    // Match applyWorkflowRunsUpdate even for simultaneous questions with non-ASCII names.
    qs.sort_by(|a, b| {
        let compare = |field: &str| {
            a[field]
                .as_str()
                .unwrap_or_default()
                .encode_utf16()
                .cmp(b[field].as_str().unwrap_or_default().encode_utf16())
        };
        compare("askedAt")
            .then_with(|| compare("runId"))
            .then_with(|| compare("name"))
    });
    let revision = definition::revision(db)?;
    let mut result = json!({
        "definition":{"revision":revision,"problem":null},
        "unlisted":{"runs":0,"questions":omitted}
    });
    result["runs"] = Value::Array(runs);
    result["questions"] = Value::Array(qs);
    result["workflows"] = match previous {
        Some(last) if last["definition"]["revision"] == revision => last["workflows"].clone(),
        _ => definition::files(db, false)?,
    };
    Ok(result)
}

fn changed_rows<'a, K: Eq + std::hash::Hash>(
    previous: &'a Value,
    next: &'a Value,
    key: impl Fn(&'a Value) -> K,
) -> Option<(Vec<&'a Value>, Vec<&'a Value>)> {
    let rows = previous.as_array()?;
    let mut old: HashMap<_, _> = rows.iter().map(|row| (key(row), row)).collect();
    let mut changed = Vec::new();
    for row in next.as_array()? {
        if old.remove(&key(row)) != Some(row) {
            changed.push(row);
        }
    }
    let removed = if old.is_empty() {
        Vec::new()
    } else {
        rows.iter()
            .filter(|row| old.contains_key(&key(row)))
            .collect()
    };
    Some((changed, removed))
}

pub(super) fn diff(previous: &Value, next: &Value) -> Option<Value> {
    // A change frame cannot replace the library or its revision.
    if previous["definition"] != next["definition"] || previous["workflows"] != next["workflows"] {
        return None;
    }
    let (runs, removed) = changed_rows(&previous["runs"], &next["runs"], |row| &row["runId"])?;
    let (questions, closed) = changed_rows(&previous["questions"], &next["questions"], |row| {
        (&row["runId"], &row["name"])
    })?;
    let removed: Vec<_> = removed.iter().map(|row| &row["runId"]).collect();
    let closed: Vec<_> = closed
        .iter()
        .map(|row| json!({"runId":row["runId"],"name":row["name"]}))
        .collect();
    Some(json!({
        "_tag": "changed",
        "runs": runs,
        "questions": questions,
        "removed": removed,
        "closed": closed,
        "unlisted": next.get("unlisted")?
    }))
}

pub(super) fn about(db: &Connection, input: &Value) -> Result<Value> {
    let subject = required(input, "subject")?.trim_end_matches('/');
    let mut runs = rows(
        db,
        "SELECT summary FROM cadre_flow_runs WHERE rtrim(json_extract(summary,'$.subject.url'),'/')=?1 OR json_extract(summary,'$.subject.key')=?1 ORDER BY started DESC LIMIT 500",
        &[&subject],
    )?;
    if legacy(db) {
        runs.extend(rows(db,&format!("{ARCHIVE} WHERE rtrim(subject_url,'/')=?1 OR subject_key=?1 ORDER BY started_at DESC LIMIT 500"),&[&subject])?);
    }
    runs.sort_by(|a, b| b["startedAt"].as_str().cmp(&a["startedAt"].as_str()));
    runs.truncate(500);
    let mut qs = vec![];
    for run in &runs {
        if run["endedAt"].is_null() && run["retired"] != true {
            qs.extend(questions(db, run["runId"].as_str())?);
        }
    }
    Ok(json!({"runs":runs,"questions":qs}))
}
