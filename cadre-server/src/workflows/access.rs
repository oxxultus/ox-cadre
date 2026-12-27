use super::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Access {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    avatar: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    all_projects: bool,
    project_ids: Vec<String>,
    tools: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) disabled_connectors: Vec<String>,
    board: Grant,
    notes: Grant,
}
#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Grant {
    Off,
    Read,
    Write,
}

impl Access {
    pub(super) fn chat_tools(&self) -> &[String] {
        self.tools.get("").map_or(&[], Vec::as_slice)
    }
    pub(super) fn allows(&self, project: &str) -> bool {
        self.all_projects || self.project_ids.iter().any(|p| p == project)
    }
    pub(super) fn validate(&self, db: &Connection) -> Result<()> {
        if let Some(avatar) = &self.avatar {
            use base64::{Engine as _, engine::general_purpose::STANDARD};
            let body = avatar
                .strip_prefix("data:image/jpeg;base64,")
                .context("Expected a JPEG profile photo")?;
            ensure!(
                avatar.len() <= 24576
                    && STANDARD
                        .decode(body)
                        .is_ok_and(|b| b.starts_with(&[255, 216, 255])),
                "Invalid profile image"
            );
        }
        ensure!(
            self.description
                .as_ref()
                .is_none_or(|s| s.chars().count() <= 500),
            "Description too long"
        );
        for id in &self.project_ids {
            crate::scheduled::validate_target(db, &json!({"projectId":id}))?;
        }
        ensure!(
            self.disabled_connectors.len() <= 512
                && self
                    .tools
                    .values()
                    .flatten()
                    .chain(&self.disabled_connectors)
                    .all(|key| key.len() <= 512),
            "Invalid tool selection"
        );
        Ok(())
    }
}

pub(super) fn profile(db: &Connection, name: &str, project: &str) -> Result<(Flow, i64)> {
    let (text, v): (String, i64) = db
        .query_row(
            "SELECT source,version FROM cadre_flow_definitions WHERE name=?1",
            [name],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .context("Agent unavailable")?;
    let flow: Flow = serde_json::from_str(&text)?;
    ensure!(
        project.is_empty()
            || flow
                .access
                .as_ref()
                .map_or(flow.project_id == project, |a| a.allows(project)),
        "Project not allowed for this agent"
    );
    Ok((flow, v))
}

// A room references profiles, never copies grants. A change of members' permissions
// also cuts off the previous shared history.
pub(super) fn bind(
    db: &Connection,
    name: &str,
    d: &mut Flow,
    input: &Value,
    room: bool,
) -> Result<Value> {
    if let Some(id) = input.get("projectId") {
        ensure!(
            !room || id == &d.project_id,
            "Group belongs to another project"
        );
        d.project_id = id.as_str().context("Missing project")?.into();
    }
    if d.project_id.is_empty() {
        ensure!(
            input["projectTask"] != true && input.get("miniApp").is_none(),
            "Select a project for project work"
        );
    }
    let mut profiles = vec![];
    for node in &mut d.steps {
        let agent = if room { node.id.as_str() } else { name };
        if conversation::kind(agent) != Some(false) {
            bail!("Select an existing agent");
        }
        let (p, v) = profile(db, agent, &d.project_id)?;
        let step = p.steps.first().context("Missing agent")?;
        if room {
            node.model_selection.clone_from(&step.model_selection);
            node.prompt.clone_from(&step.prompt);
            node.name.clone_from(&step.name);
        }
        if room && input.get("miniApp").is_some() {
            check_grant(&p, input)?;
        }
        profiles.push(json!({"name":agent,"version":v}));
    }
    Ok(json!(profiles))
}

pub(crate) fn switches(db: &Connection, thread: &Value) -> Result<Value> {
    let mut overrides = thread["toolOverrides"].clone();
    if let Some(map) = overrides.as_object_mut() {
        map.remove("agentTools");
    }
    if let Some(binding) = thread.get("agentProfile") {
        let project = required(thread, "projectId")?;
        ensure!(
            binding["projectId"] == project,
            "Agent thread belongs to another project"
        );
        let (flow, _) = profile(db, required(binding, "name")?, project)?;
        ensure!(
            flow.steps[0]
                .model_selection
                .as_ref()
                .context("Missing provider")?["instanceId"]
                == thread["providerInstanceId"],
            "Select the agent's provider"
        );
        // Project jobs use the project and provider assignments, never the chat grants.
    }
    Ok(overrides)
}

pub(super) fn list(db: &Connection) -> Result<Value> {
    let mut result = json!({});
    let mut stmt=db.prepare("SELECT project,kind,body,revision FROM cadre_mini_apps JOIN projection_projects ON project_id=project WHERE deleted_at IS NULL AND archived_at IS NULL")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let (id, kind): (String, String) = (row.get(0)?, row.get(1)?);
        result[id][kind] = json!({"body":row.get::<_,String>(2)?,"revision":row.get::<_,i64>(3)?});
    }
    Ok(result)
}

pub(super) fn save_app(db: &Connection, input: &Value, revision: i64) -> Result<()> {
    let id = required(input, "projectId")?;
    let kind = required(input, "kind")?;
    let body = input["body"].as_str().context("Missing content")?;
    ensure!(
        matches!(kind, "board" | "notes") && body.len() <= 16384,
        "Invalid mini app or content exceeds 16 KiB"
    );
    crate::scheduled::validate_target(db, input)?;
    let prior: i64 = db.query_row(
        "SELECT COALESCE((SELECT revision FROM cadre_mini_apps WHERE project=?1 AND kind=?2),0)",
        params![id, kind],
        |r| r.get(0),
    )?;
    ensure!(
        input["revision"] == prior,
        "Content changed. Reopen the mini app."
    );
    db.execute(
        "INSERT OR REPLACE INTO cadre_mini_apps (project,kind,body,revision) VALUES(?1,?2,?3,?4)",
        params![id, kind, body, revision],
    )?;
    Ok(())
}

fn check_grant(flow: &Flow, input: &Value) -> Result<()> {
    let kind = &input["miniApp"];
    let a = flow
        .access
        .as_ref()
        .context("Agent needs mini app access")?;
    let grant = match kind.as_str() {
        Some("board") => &a.board,
        Some("notes") => &a.notes,
        _ => bail!("Unknown mini app"),
    };
    let append = input["append"] == true;
    ensure!(
        *grant == Grant::Write || (*grant == Grant::Read && !append),
        "Mini app access denied"
    );
    Ok(())
}

pub(super) fn attachment(db: &Connection, flow: &Flow, input: &Value) -> Result<Value> {
    let Some(kind) = input.get("miniApp") else {
        return Ok(Value::Null);
    };
    if flow.steps.len() == 1 {
        check_grant(flow, input)?;
    }
    let append = input["append"] == true;
    let (body, revision) = db
        .query_row(
            "SELECT body,revision FROM cadre_mini_apps WHERE project=?1 AND kind=?2",
            params![flow.project_id, kind.as_str()],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()?
        .unwrap_or_default();
    ensure!(
        input["appRevision"] == revision,
        "Mini app changed. Check the current contents."
    );
    Ok(
        json!({"kind":kind,"body":body,"revision":revision,"append":append,"projectId":flow.project_id}),
    )
}

// Save the requested reply and completion together. A restart can't append it twice.
pub(super) fn append(db: &Connection, s: &mut Value) -> Result<()> {
    let mut app = s["miniApp"].clone();
    let (_, v) = profile(
        db,
        required(&s["run"], "workflow")?,
        required(&app, "projectId")?,
    )?;
    ensure!(s["run"]["version"] == v, "Agent permissions changed");
    for agent in s["profiles"].as_array().context("Missing members")? {
        let (_, current) = profile(db, required(agent, "name")?, required(&app, "projectId")?)?;
        ensure!(agent["version"] == current, "Agent permissions changed");
    }
    let reply = s["run"]["result"].as_str().context("No reply to save")?;
    let old = app["body"].as_str().unwrap_or("").trim_end();
    let entry = if app["kind"] == "board" {
        format!("- [ ] {}", reply.lines().collect::<Vec<_>>().join(" "))
    } else {
        reply.to_owned()
    };
    app["body"] = json!(if old.is_empty() {
        entry
    } else {
        format!("{old}\n{entry}")
    });
    let next = definition::revision(db)? + 1;
    save_app(db, &app, next)?;
    db.execute("UPDATE cadre_flow_revision SET version=?1", [next])?;
    s["miniApp"]["append"] = json!(false);
    Ok(())
}
