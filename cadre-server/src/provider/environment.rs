use super::*;
use crate::settings::{Settings, generators};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone)]
pub(super) struct Sources(pub Arc<Settings>, pub Option<PathBuf>);

#[derive(Default)]
pub(crate) struct Environment {
    pub(super) values: BTreeMap<String, String>,
    references: BTreeMap<String, Value>,
    pub(super) sources: Option<Sources>,
}

pub(crate) fn valid(name: &str, value: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .enumerate()
            .all(|(i, c)| c == b'_' || c.is_ascii_alphabetic() || (i > 0 && c.is_ascii_digit()))
        && !value.contains('\0')
        && value.encode_utf16().count() <= 8192
}

pub(crate) fn restore(record: &mut Value, old: &Value) -> Result<()> {
    let same = record["driver"] == old["driver"] && record["config"] == old["config"];
    if let Some(rows) = record.get_mut("environment").and_then(Value::as_array_mut) {
        for row in rows.iter_mut().filter(|row| row["valueRedacted"] == true) {
            ensure!(
                same && row["sensitive"] == true
                    && row["value"] == ""
                    && row.get("secret").is_none(),
                "Re-enter credentials after changing provider configuration"
            );
            let original = old["environment"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|item| {
                    item["name"] == row["name"]
                        && item["sensitive"] == true
                        && item.get("secret").is_none()
                })
                .context("Missing stored provider secret")?;
            *row = original.clone();
        }
    }
    Ok(())
}

pub(crate) fn parse(record: &Value) -> Result<Environment> {
    let mut env = Environment::default();
    let Some(rows) = record.get("environment") else {
        return Ok(env);
    };
    let rows = rows.as_array().context("Invalid provider environment")?;
    ensure!(rows.len() <= 128, "Too many provider variables");
    for row in rows {
        let name = required(row, "name")?;
        let name = if cfg!(windows) {
            name.to_ascii_uppercase()
        } else {
            name.to_string()
        };
        let value = row
            .get("value")
            .map_or(Some(""), Value::as_str)
            .context("Invalid environment value")?;
        ensure!(
            valid(&name, value)
                && row.get("sensitive").is_none_or(Value::is_boolean)
                && row.get("valueRedacted").is_none_or(|v| v == false)
                && row
                    .as_object()
                    .is_some_and(|map| map.keys().all(|k| matches!(
                        k.as_str(),
                        "name" | "value" | "sensitive" | "valueRedacted" | "secret"
                    )))
                && !env.values.contains_key(&name)
                && !env.references.contains_key(&name),
            "Invalid or duplicate provider variable"
        );
        if let Some(secret) = row.get("secret") {
            generators::reference(secret)?;
            ensure!(value.is_empty(), "Ambiguous provider secret");
            env.references.insert(name, secret.clone());
        } else {
            let mut value = value.to_string();
            if matches!(
                name.as_str(),
                "CODEX_HOME" | "CLAUDE_CONFIG_DIR" | "GROK_HOME"
            ) && (value == "~" || value.starts_with("~/"))
                && let Some(home) = std::env::home_dir()
            {
                value = format!("{}{}", home.display(), &value[1..]);
            }
            env.values.insert(name, value);
        }
    }
    Ok(env)
}

impl Environment {
    pub(super) async fn resolve(&self) -> Result<BTreeMap<String, String>> {
        let mut env = self.values.clone();
        for (name, reference) in &self.references {
            let Sources(settings, cli) = self.sources.as_ref().context("No secret source")?;
            let value = tokio::time::timeout(
                std::time::Duration::from_secs(30),
                generators::resolve_reference(settings, cli.as_deref(), reference),
            )
            .await??;
            env.insert(name.clone(), value);
        }
        Ok(env)
    }
}

impl Provider {
    pub(crate) fn terminal_environment(
        &self,
        env: &mut BTreeMap<String, String>,
    ) -> BTreeSet<String> {
        env.extend(self.environment.values.clone());
        let unset = self
            .environment
            .references
            .keys()
            .cloned()
            .collect::<BTreeSet<_>>();
        for name in &unset {
            env.remove(name);
        }
        if matches!(self.driver, Driver::ClaudeAgent | Driver::Codex) {
            let key = if self.driver == Driver::Codex {
                "CODEX_HOME"
            } else {
                "CLAUDE_CONFIG_DIR"
            };
            env.insert(
                key.into(),
                self.directory.join("home").to_string_lossy().into_owned(),
            );
            if !unset.contains("PATH")
                && let Some(parent) = self.command.parent()
                && let Some(path) = env
                    .get("PATH")
                    .cloned()
                    .or_else(|| std::env::var("PATH").ok())
            {
                let mut entries: Vec<_> = std::env::split_paths(&path).collect();
                if !entries.iter().any(|dir| dir == parent) {
                    entries.push(parent.to_owned());
                    if let Ok(path) = std::env::join_paths(entries) {
                        env.insert("PATH".into(), path.to_string_lossy().into_owned());
                    }
                }
            }
        }
        unset
    }
}
