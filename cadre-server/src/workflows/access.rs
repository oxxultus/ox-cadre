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
    #[serde(default, skip_serializing, rename = "board")]
    _legacy_board: Option<Grant>,
    #[serde(default, skip_serializing, rename = "notes")]
    _legacy_notes: Option<Grant>,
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
    pub(super) fn chat_only(&self) -> bool {
        !self.all_projects && self.project_ids.is_empty() && self.tools.is_empty()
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
            input["projectTask"] != true,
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
