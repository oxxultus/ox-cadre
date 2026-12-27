use super::*;
use std::collections::HashSet;

// Repair rooms left behind by older versions without rewriting healthy definitions.
pub(crate) fn repair_rooms(db: &Connection) -> Result<()> {
    let tx = db.unchecked_transaction()?;
    let version = definition::revision(&tx)? + 1;
    if remove_missing(&tx, version, &mut Vec::new())? {
        tx.execute("UPDATE cadre_flow_revision SET version=?1", [version])?;
    }
    tx.commit()?;
    Ok(())
}

pub(super) fn remove_missing(
    db: &Connection,
    version: i64,
    interrupted: &mut Vec<Value>,
) -> Result<bool> {
    let rooms = db.prepare(
        "SELECT name,source FROM cadre_flow_definitions AS room WHERE name GLOB 'cadre-room-*'
         AND EXISTS(SELECT 1 FROM json_each(room.source,'$.steps') member
           WHERE NOT EXISTS(SELECT 1 FROM cadre_flow_definitions p WHERE p.name=json_extract(member.value,'$.id')))"
    )?.query_map([],|r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    if rooms.is_empty() {
        return Ok(false);
    }
    let people = db
        .prepare("SELECT name FROM cadre_flow_definitions WHERE name GLOB 'cadre-agent-*'")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<HashSet<_>>>()?;
    let mut changed = false;
    for (name, source) in rooms {
        if conversation::kind(&name) != Some(true) {
            continue;
        }
        update_room(db, &name, &source, version, interrupted, |id| {
            people.contains(id)
        })?;
        changed = true;
    }
    Ok(changed)
}

pub(super) fn remove_one(
    db: &Connection,
    name: &str,
    member: &str,
    version: i64,
    interrupted: &mut Vec<Value>,
) -> Result<()> {
    ensure!(
        conversation::kind(name) == Some(true) && conversation::kind(member) == Some(false),
        "Invalid group or member"
    );
    let source: String = db.query_row(
        "SELECT source FROM cadre_flow_definitions WHERE name=?1",
        [name],
        |r| r.get(0),
    )?;
    update_room(db, name, &source, version, interrupted, |id| id != member)
}

fn update_room(
    db: &Connection,
    name: &str,
    source: &str,
    version: i64,
    interrupted: &mut Vec<Value>,
    keep: impl Fn(&str) -> bool,
) -> Result<()> {
    let mut room: Value = serde_json::from_str(source)?;
    let nodes = room["steps"].as_array_mut().context("Missing members")?;
    let mut ids = vec![];
    let count = nodes.len();
    nodes.retain_mut(|n| {
        if !n["id"].as_str().is_some_and(&keep) {
            return false;
        }
        n["after"] = json!(ids);
        ids.push(n["id"].clone());
        true
    });
    ensure!(ids.len() < count, "Agent is not in this group");
    db.execute(
        "UPDATE cadre_flow_definitions SET source=?1,version=?2 WHERE name=?3",
        params![room.to_string(), version, name],
    )?;

    let runs=db.prepare("SELECT id FROM cadre_flow_runs WHERE name=?1 AND status IN ('running','waiting','paused')")?
            .query_map([name],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    for id in runs {
        let mut state = engine::load(db, &id)?;
        prune(&mut state, &ids, interrupted)?;
        engine::save(db, &mut state)?;
    }

    Ok(())
}

// Keep delivered responses as evidence. Only unstarted or in-flight turns can be
// withdrawn. Never assign an @mention or a project action to a different profile.
fn prune(s: &mut Value, order: &[Value], interrupted: &mut Vec<Value>) -> Result<()> {
    let mut flow: Flow = serde_json::from_value(s["definition"].clone())?;
    let original = s["speakers"]
        .as_array()
        .or_else(|| s["profiles"].as_array())
        .cloned()
        .context("Missing speakers")?;
    ensure!(!original.is_empty(), "Missing speakers");
    let mut pending = Vec::new();
    let mut departed = vec![];
    let mut retired = Vec::new();
    let discussion = s["discussion"] == true;
    let mut removed_failure = false;
    let rows = s["steps"].as_array_mut().context("Missing replies")?;
    for (i, node) in flow.steps.drain(..).enumerate() {
        let speaker = original[i % original.len()].clone();
        let id = required(&speaker, "name")?;
        if !order.iter().any(|v| v == id) {
            departed.push(speaker["name"].clone());
            let Some(pos) = rows.iter().position(|r| r["id"] == node.id) else {
                continue;
            };
            if rows[pos]["status"] != "completed" {
                let step = rows.remove(pos);
                removed_failure |= step["status"] == "failed";
                if step["threadId"].is_string() {
                    retired.push(json!({"threadId":step["threadId"]}));
                }
                if step["status"] == "running" {
                    interrupted.push(step);
                }
                continue;
            }
        }
        pending.push((node, speaker));
    }
    let started = |id: &str| rows.iter().any(|r| r["id"] == id);
    let paused = rows.iter().any(|r| r["status"] == "failed");
    if discussion {
        if let Some(chair) = order.first()
            && let Some(idx) = pending.iter().rposition(|(n, p)| {
                p["name"] == *chair && n.id.starts_with("round2-") && !started(&n.id)
            })
        {
            pending[idx..].rotate_left(1);
        }
        // Reducing a debate to a pair must not ask the other member to reply to itself.
        pending.dedup_by(|(node, agent), (_, previous)| {
            !started(&node.id) && agent["name"] == previous["name"]
        });
        let mut earlier = vec![];
        for (node, _) in &mut pending {
            node.after.clone_from(&earlier);
            earlier.push(node.id.clone());
        }
    } else {
        let ids: HashSet<_> = pending.iter().map(|(n, _)| n.id.clone()).collect();
        for (node, _) in &mut pending {
            node.after.retain(|id| ids.contains(id));
        }
    }
    let done = pending.iter().all(|(n, _)| {
        rows.iter()
            .any(|r| r["id"] == n.id && r["status"] == "completed")
    });
    let speakers: Vec<Value>;
    (flow.steps, speakers) = pending.into_iter().unzip();
    s["speakers"] = json!(speakers);
    s["definition"] = serde_json::to_value(flow)?;
    s["departedAgents"] = json!(departed);
    if discussion {
        s["discussion"] = json!(order.len() > 1);
        s["chair"] = json!(order.first());
    }
    if !retired.is_empty() {
        let mut kept = s["departed"].take().as_array().cloned().unwrap_or_default();
        kept.extend(retired);
        s["departed"] = json!(kept);
    }
    if done || order.is_empty() {
        engine::finish(s, "cancelled");
    } else if removed_failure && !paused && s["run"]["status"] == "paused" {
        s["run"]["status"] = json!("running");
        s["run"]["detail"] = Value::Null;
    }
    Ok(())
}
