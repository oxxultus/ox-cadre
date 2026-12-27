use super::*;
use crate::turn::Job;

#[derive(Default)]
pub(crate) struct Active {
    pub context: String,
    pub servers: Vec<Value>,
    pub versions: Vec<String>,
}
impl Manager {
    // Private chat reads reviewed skill text. It never starts a bundled process.
    pub(crate) fn chat_skills(&self, keys: &[String], prompt: &mut String) -> Result<()> {
        for key in keys.iter().filter_map(|k| k.strip_prefix("ext:")) {
            let (id, digest) = key.split_once(':').context("Invalid chat skill")?;
            let entry = self
                .lock()?
                .entries
                .get(&Uuid::parse_str(id)?)
                .cloned()
                .context("Skill removed")?;
            ensure!(
                entry.package.digest == digest && !entry.blocked(),
                "Review changed skill in Tools"
            );
            let files = entry.checked(&self.home)?;
            for skill in &entry.package.skills {
                if skill.hidden
                    || skill.manual
                        && !prompt
                            .split_whitespace()
                            .any(|w| w.strip_prefix('$') == Some(&skill.name))
                {
                    continue;
                }
                let text = std::str::from_utf8(files.get(&skill.path).context("Missing skill")?)?;
                ensure!(
                    prompt.len() + text.len() <= 96 * 1024,
                    "Chat skills exceed context limit"
                );
                prompt.push_str(&format!("\n\nSelected skill {}:\n{text}", skill.name));
            }
        }
        Ok(())
    }
    fn selected(&self, project: &str, agent: &str) -> Result<Vec<Entry>> {
        Ok(self
            .lock()?
            .entries
            .values()
            .filter(|v| v.active(project, agent))
            .cloned()
            .collect())
    }
    pub(crate) fn tools(&self, project: &str, agent: &str) -> Result<(Vec<Value>, Vec<Value>)> {
        let mut skills = vec![];
        let mut servers = vec![];
        for e in self.selected(project, agent)? {
            if e.checked(&self.home).is_err() {
                continue;
            }
            for s in &e.package.skills {
                let mut row = json!({"name":s.name,"scope":"project","path":e.root(&self.home).join(&s.path),"enabled":true,"userInvocationOnly":s.manual,"userInvocable":!s.hidden});
                if !s.description.trim().is_empty() {
                    row["description"] = json!(s.description.trim());
                }
                skills.push(row);
            }
            servers.extend(e.package.servers);
        }
        Ok((skills, servers))
    }
    pub(crate) fn load(&self, job: &Job) -> Result<Active> {
        let mut active = Active::default();
        for entry in self.selected(&job.project, &job.instance)? {
            if job.switches["agentTools"]
                .as_array()
                .is_some_and(|tools| !tools.contains(&json!(format!("ext:{}", entry.id))))
            {
                continue;
            }
            let Ok(files) = entry.checked(&self.home) else {
                continue;
            };
            let root = entry.root(&self.home);
            active
                .versions
                .push(format!("{}-{}", entry.id, entry.package.digest));
            for skill in &entry.package.skills {
                if job
                    .disabled_skills
                    .iter()
                    .any(|s| s.eq_ignore_ascii_case(&skill.name))
                {
                    continue;
                }
                let name = &skill.name;
                let path = root.join(&skill.path);
                if !skill.hidden
                    && job
                        .requested_skills
                        .iter()
                        .any(|s| s.eq_ignore_ascii_case(name))
                {
                    let body = std::str::from_utf8(
                        files.get(&skill.path).context("Missing installed skill")?,
                    )?;
                    ensure!(
                        active.context.len() + body.len() <= 262144,
                        "Selected skills exceed context limit"
                    );
                    active.context.push_str(&format!(
                        "Project skill {name} ({}):\n{body}\n",
                        path.display()
                    ));
                } else if !skill.manual && active.context.len() < 16384 {
                    active.context.push_str(&format!(
                        "Available project skill {name} ({}): {}\n",
                        path.display(),
                        skill.description
                    ));
                }
            }
            for mut spec in entry.package.servers {
                let name = required(&spec, "name")?.to_string();
                if job.switches["mcpServers"][&name] == false {
                    continue;
                }
                if let Some(path) = spec["script"].as_str() {
                    ensure!(
                        files.contains_key(path) && !entry.linked,
                        "Invalid MCP script"
                    );
                    spec["args"] = json!([root.join(path)]);
                }
                active.servers.push(spec);
            }
        }
        Ok(active)
    }
}
