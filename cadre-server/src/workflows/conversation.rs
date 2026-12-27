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

fn name_key(title: &str) -> String {
    icu_normalizer::ComposingNormalizer::new_nfkc()
        .normalize(title)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

// The workflow writer holds one transaction for the name check and the write.
// Profiles can be granted more projects later, so names are server-wide.
pub(super) fn check_name(db: &Connection, id: &str, title: &str) -> Result<()> {
    let key = name_key(title);
    ensure!(!key.is_empty(), "Choose a name");
    let mut stmt = db.prepare(
        "SELECT name, json_extract(source,'$.title') FROM cadre_flow_definitions
         WHERE name != ?1 AND (name GLOB 'cadre-agent-*' OR name GLOB 'cadre-room-*')",
    )?;
    let mut rows = stmt.query([id])?;
    while let Some(row) = rows.next()? {
        if kind(&row.get::<_, String>(0)?).is_some() {
            ensure!(
                name_key(&row.get::<_, String>(1)?) != key,
                "Name already in use"
            );
        }
    }
    Ok(())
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

// Preserve the room membership for history, and bind each dispatched step separately.
pub(super) fn route(
    db: &Connection,
    d: &mut Flow,
    input: &Value,
    profiles: &Value,
    room: bool,
) -> Result<Value> {
    let mut speakers = profiles.clone();
    if let Some(target) = input.get("askAgentId") {
        let id = target.as_str().context("Select an agent")?;
        ensure!(
            !room && kind(id) == Some(false) && profiles[0]["name"] != id,
            "Choose a different agent"
        );
        ensure!(
            input.get("miniApp").is_none(),
            "Project notes cannot be forwarded"
        );
        let (agent, v) = access::profile(db, id, &d.project_id)?;
        ensure!(input["askAgentVersion"] == v, "Requested agent has changed");
        let mut answer = agent.steps.first().context("Missing agent")?.clone();
        let mut report = d.steps[0].clone();
        answer.id = "requested-agent".into();
        answer.after = vec![report.id.clone()];
        report.after = vec![report.id.clone(), answer.id.clone()];
        report.id = "report-back".into();
        report.name.push_str(" · 2");
        d.steps.extend([answer, report]);
        speakers = json!([profiles[0],{"name":id,"version":v},profiles[0]]);
    }
    if let Some(id) = input.get("recipientId") {
        ensure!(
            room && input["rounds"] != 2 && input["parallel"] != true,
            "Choose a single group member"
        );
        let idx = d
            .steps
            .iter()
            .position(|n| id == &n.id)
            .context("Not a group member")?;
        let mut target = d.steps.remove(idx);
        target.after.clear();
        d.steps = vec![target];
        speakers = json!([profiles[idx]]);
    }
    if input["parallel"] == true {
        ensure!(room, "Parallel replies need a group");
        let count = profiles.as_array().context("Expected group")?.len();
        for (i, n) in d.steps.iter_mut().enumerate() {
            n.after.truncate(if i < count { 0 } else { count });
        }
    }
    d.validate()?;
    Ok(speakers)
}
