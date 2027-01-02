use super::*;
use std::collections::HashMap;

fn rows(db: &Connection, sql: &str, args: &[&dyn rusqlite::ToSql]) -> Result<Vec<Value>> {
    let mut stmt = db.prepare(sql)?;
    let mut out = Vec::new();
    for line in stmt.query_map(args, |r| r.get::<_, String>(0))? {
        out.push(serde_json::from_str(&line?)?)
    }
    Ok(out)
}

pub(super) fn get(db: &Connection, id: &str) -> Result<Value> {
    let mut s = engine::load(db, id)?;
    if let Some(steps) = s["steps"].as_array_mut() {
        for step in steps.iter_mut().filter_map(Value::as_object_mut) {
            if step.remove("mailbox").is_some() {
                step.insert("external".into(), json!(true));
            }
        }
    }
    Ok(
        json!({"run":s["run"],"questions":s["questions"],"steps":s["steps"],"references":s["references"],"children":[],"agentMessage":s["agentMessage"]}),
    )
}

fn questions(db: &Connection, id: Option<&str>) -> Result<Vec<Value>> {
    rows(
        db,
        "SELECT question.value FROM cadre_agent_runs AS r, json_each(r.state,'$.questions') AS question
         WHERE r.status IN ('running','waiting','paused') AND (?1 IS NULL OR r.id=?1)
         ORDER BY r.started DESC,r.sequence DESC,question.key",
        &[&id],
    )
}

pub(super) fn counts(db: &Connection) -> Result<Value> {
    let (total, active, needs): (i64, i64, i64) = db.query_row(
        "SELECT (SELECT count(*) FROM cadre_agent_runs), count(*),
         coalesce(sum(CASE WHEN status='paused' THEN 1 ELSE json_array_length(state,'$.questions') END),0)
         FROM cadre_agent_runs WHERE status IN ('running','waiting','paused')",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    Ok(json!({"active":active,"total":total,"needsYou":needs}))
}

pub(super) fn snapshot(db: &Connection, previous: Option<&Value>) -> Result<Value> {
    let runs = rows(
        db,
        "SELECT summary FROM cadre_agent_runs WHERE status IN ('running','waiting','paused')
         OR id IN (SELECT id FROM cadre_agent_runs ORDER BY started DESC, sequence DESC LIMIT 100)
         ORDER BY started DESC, sequence DESC",
        &[],
    )?;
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
