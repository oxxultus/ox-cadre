use super::*;

// Agent tabs use manual workflow definitions so cancellation, permissions and agent
// execution continue to go through the same engine as a user-started workflow.
pub(super) fn kind(name: &str) -> Option<bool> {
    for (prefix, room) in [("cadre-agent-", false), ("cadre-room-", true)] {
        if name
            .strip_prefix(prefix)
            .is_some_and(|id| Uuid::parse_str(id).is_ok())
        {
            return Some(room);
        }
    }
    None
}

pub(super) fn validate(d: &Flow, room: bool) -> Result<()> {
    ensure!(
        matches!(d.trigger, definition::Trigger::Manual),
        "Agent conversations are manual"
    );
    let size = if room { 2..=6 } else { 1..=1 };
    ensure!(
        size.contains(&d.steps.len()),
        "Choose one agent or a group of 2–6"
    );
    for (i, n) in d.steps.iter().enumerate() {
        ensure!(
            n.kind == "agent"
                && n.when.is_none()
                && n.retries == 0
                && n.name.len() <= 80
                && n.prompt.len() <= 4096
                && n.after.iter().eq(d.steps[..i].iter().map(|node| &node.id)),
            "Invalid agent or reply order"
        );
    }
    Ok(())
}

pub(super) fn prepare(
    db: &Connection,
    name: &str,
    version: i64,
    d: &mut Flow,
    input: &Value,
    room: bool,
    profiles: &Value,
) -> Result<Value> {
    validate(d, room)?;
    let text = required(input, "message")?.trim();
    ensure!(
        !text.is_empty() && text.len() <= 16384,
        "Enter a message up to 16 KiB"
    );
    ensure!(
        input["version"].as_i64() == Some(version),
        "Agent selection changed. Reopen the conversation."
    );
    let busy:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM cadre_flow_runs WHERE name=?1 AND status IN ('running','waiting','paused'))",[name],|r|r.get(0))?;
    ensure!(!busy, "Wait for the current conversation to finish");
    if input["rounds"] == 2 && room {
        let first = d.steps.clone();
        for (idx, mut n) in first.into_iter().enumerate() {
            n.id = format!("round2-{idx}");
            n.name = format!("{} · 2", n.name);
            n.after = d.steps.iter().map(|s| s.id.clone()).collect();
            d.steps.push(n);
        }
    } else {
        ensure!(
            input["rounds"].is_null() || input["rounds"] == 1,
            "Invalid round count"
        );
    }
    d.validate()?;
    // A change to the membership, provider, role or project starts a fresh context.
    if input["fresh"] == true {
        return Ok(json!([]));
    }
    let mut stmt = db.prepare(
        "SELECT state FROM cadre_flow_runs WHERE name=?1 AND status='completed'
      AND json_extract(summary,'$.version')=?2 AND json_extract(summary,'$.tags[0]')=?3 ORDER BY started DESC,rowid DESC LIMIT 4",
    )?;
    let mut history = Vec::new();
    let mut left = 10000usize;
    for row in stmt.query_map(params![name, version, d.project_id], |r| {
        r.get::<_, String>(0)
    })? {
        let old: Value = serde_json::from_str(&row?)?;
        if old["profiles"] != *profiles {
            break;
        }
        let mut turn = vec![json!({"user":old["agentMessage"]})];
        for step in old["steps"].as_array().context("No previous replies")? {
            turn.push(json!({"agent":step["name"],"reply":step["result"]}));
        }
        let len = serde_json::to_string(&turn)?.len();
        if len > left {
            break;
        }
        left -= len;
        history.push(turn);
        if old["fresh"] == true {
            break;
        }
    }
    history.reverse();
    Ok(json!(history))
}
