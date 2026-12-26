//! Provider commands and Cadre skills have separate sources and invocation rules.
use super::Session;
use serde_json::{Value, json};
use std::collections::HashSet;

fn label(value: &Value, max: usize) -> Option<String> {
    let s = value.as_str()?.trim();
    (!s.is_empty() && !s.contains('\0')).then(|| s.chars().take(max).collect())
}

fn normalize(rows: &[Value], claude: bool) -> Vec<Value> {
    let mut result = vec![];
    let mut seen = HashSet::new();
    for row in rows {
        // Claude also publishes installed skills through the command channel.
        if row["userInvocable"] == false
            || row["hidden"] == true
            || row["isSkill"] == true
            || row["type"] == "skill"
            || row["kind"] == "skill"
            || row["source"] == "skill"
            || (claude && row["builtin"] == false && row["type"] != "command")
        {
            continue;
        }
        let names =
            std::iter::once(&row["name"]).chain(row["aliases"].as_array().into_iter().flatten());
        for name in names.filter_map(Value::as_str) {
            let name = name.trim();
            let name = name.strip_prefix('/').unwrap_or(name);
            if name.is_empty()
                || name.len() > 128
                || name.starts_with("__")
                || name
                    .chars()
                    .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '/' | '\\'))
                || !seen.insert(name.to_lowercase())
            {
                continue;
            }
            let mut spec = json!({"name":name});
            if let Some(s) =
                label(&row["description"], 512).or_else(|| label(&row["menuDescription"], 512))
            {
                spec["description"] = json!(s);
            }
            if let Some(s) =
                label(&row["input"]["hint"], 256).or_else(|| label(&row["argumentHint"], 256))
            {
                spec["input"] = json!({"hint":s});
            }
            result.push(spec);
            if result.len() == 512 {
                return result;
            }
        }
    }
    result
}

impl Session {
    pub(super) fn supports_command(&self, line: &str) -> bool {
        let Some(name) = line
            .split_whitespace()
            .next()
            .and_then(|s| s.strip_prefix('/'))
        else {
            return false;
        };
        if matches!(self, Self::Codex(_)) {
            return cadre_codex::supports_command(name);
        }
        self.commands()
            .is_some_and(|rows| rows.iter().any(|row| row["name"] == name))
    }

    pub(super) fn commands(&self) -> Option<Vec<Value>> {
        match self {
            Self::Claude(c) => c.commands.as_deref().map(|rows| normalize(rows, true)),
            Self::Acp(c) => c.commands().map(|rows| normalize(rows, false)),
            Self::Codex(_) => None,
        }
    }
}

#[cfg(test)]
#[test]
fn normalize_provider_commands() {
    let rows = [
        json!({"name":"/code-review","aliases":["review","REVIEW"],"description":" check ","argumentHint":" branch "}),
        json!({"name":"__private"}),
        json!({"name":"plugin:run","input":{"hint":" query "}}),
        json!({"name":"review","type":"skill"}),
        json!({"name":"private-skill","builtin":false}),
        json!({"name":"other","isSkill":true}),
        json!({"name":"bad name"}),
    ];
    assert_eq!(
        normalize(&rows, true),
        vec![
            json!({"name":"code-review","description":"check","input":{"hint":"branch"}}),
            json!({"name":"review","description":"check","input":{"hint":"branch"}}),
            json!({"name":"plugin:run","input":{"hint":"query"}})
        ]
    );
    assert_eq!(normalize(&[], false), Vec::<Value>::new());
}
