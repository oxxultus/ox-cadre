use super::Session;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::path::Path;

fn description(value: &Value, limit: usize) -> Option<&str> {
    value
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= limit && !s.contains('\0'))
}

impl Session {
    pub async fn skills(&mut self, cwd: &Path, fresh: bool) -> Result<Vec<Value>> {
        let response = self
            .call("skills/list", json!({"cwds":[cwd],"forceReload":fresh}))
            .await?;
        let workspace = response["data"]
            .as_array()
            .context("Missing skill results")?
            .iter()
            .find(|entry| entry["cwd"].as_str().is_some_and(|p| Path::new(p) == cwd))
            .context("Wrong skill directory")?;
        let mut skills = vec![];
        let mut budget = 1024usize * 1024;
        for skill in workspace["skills"]
            .as_array()
            .context("Invalid skill list")?
        {
            let Some(path) =
                description(&skill["path"], 4096).filter(|p| Path::new(p).is_absolute())
            else {
                continue;
            };
            let Some(name) = description(&skill["name"], 256) else {
                continue;
            };
            let Some(enabled) = skill["enabled"].as_bool() else {
                continue;
            };
            let mut entry = json!({"name":name,"path":path,"enabled":enabled});
            for (key, field, limit) in [
                ("scope", &skill["scope"], 64),
                ("description", &skill["description"], 8192),
                ("displayName", &skill["interface"]["displayName"], 512),
                ("shortDescription", &skill["shortDescription"], 1024),
            ] {
                if let Some(value) = description(field, limit) {
                    entry[key] = json!(value)
                }
            }
            ensure!(skills.len() < 2048, "Too many skills");
            budget = budget
                .checked_sub(entry.to_string().len())
                .context("Skill catalog too large")?;
            skills.push(entry);
        }
        Ok(skills)
    }

    pub async fn restricted_modes(&mut self) -> Result<Vec<&'static str>> {
        let response = self.call("configRequirements/read", Value::Null).await?;
        let rules = &response["requirements"];
        Ok(cadre_provider_core::RuntimeMode::ALL
            .into_iter()
            .filter(|mode| super::policy::Policy(*mode).restricted(rules))
            .map(|mode| mode.id())
            .collect())
    }
}
