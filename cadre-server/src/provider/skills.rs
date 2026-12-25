//! Project skills for providers without a native skill registry. Only look up files under the active checkout.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, path::Path};

fn read(root: &Path, file: &Path) -> Result<String> {
    let file = file.canonicalize()?;
    ensure!(
        file.starts_with(root) && file.is_file() && file.metadata()?.len() <= 131072,
        "Invalid skill path"
    );
    Ok(fs::read_to_string(file)?)
}

pub(crate) fn discover(cwd: &Path, claude: bool) -> Result<Vec<Value>> {
    let cwd = cwd.canonicalize()?;
    let mut skills = BTreeMap::new();
    for directory in [".agents/skills", ".cadre/skills", ".claude/skills"] {
        if !claude && directory.starts_with(".claude") {
            continue;
        }
        let Ok(dir) = cwd.join(directory).canonicalize() else {
            continue;
        };
        if !dir.starts_with(&cwd) {
            continue;
        }
        for entry in fs::read_dir(dir)?.flatten().take(256) {
            let file = entry.path().join("SKILL.md");
            let Ok(contents) = read(&cwd, &file) else {
                continue;
            };
            let mut lines = contents.lines();
            if lines.next() != Some("---") {
                continue;
            }
            let mut info = BTreeMap::new();
            for line in lines.by_ref().take(64) {
                if line.trim() == "---" {
                    break;
                }
                if let Some((k, v)) = line.split_once(':')
                    && !line.starts_with(char::is_whitespace)
                {
                    info.insert(k, v.trim().trim_matches(['"', '\'']));
                }
            }
            let Some(name) = info.get("name").copied().filter(|s| {
                !s.is_empty()
                    && s.len() <= 128
                    && s.bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
            }) else {
                continue;
            };
            let mut row = json!({"name":name,"path":file,"scope":"project","enabled":true,"userInvocationOnly":info.get("disable-model-invocation")==Some(&"true"),"userInvocable":info.get("user-invocable")!=Some(&"false")});
            if let Some(desc) = info.get("description").filter(|s| !s.is_empty()) {
                row["description"] = json!(desc);
            }
            skills.insert(name.to_lowercase(), row);
        }
    }
    Ok(skills.into_values().collect())
}

pub(crate) fn load(cwd: &Path, row: &Value) -> Result<String> {
    read(
        &cwd.canonicalize()?,
        Path::new(row["path"].as_str().context("Unknown skill")?),
    )
}
