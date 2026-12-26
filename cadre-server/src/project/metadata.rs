use super::*;
use unicode_segmentation::UnicodeSegmentation;

pub(crate) fn validate_color(color: &str) -> Result<()> {
    ensure!(
        matches!(
            color,
            "gray"
                | "red"
                | "orange"
                | "amber"
                | "yellow"
                | "lime"
                | "green"
                | "emerald"
                | "teal"
                | "cyan"
                | "sky"
                | "blue"
                | "indigo"
                | "violet"
                | "purple"
                | "fuchsia"
                | "pink"
                | "rose"
        ),
        "Unknown color"
    );
    Ok(())
}

fn icon(value: &Value) -> Result<()> {
    if value.is_null() {
        return Ok(());
    }
    let kind = required(value, "kind")?;
    if kind != "emoji" {
        validate_color(required(value, "color")?)?;
    }
    match kind {
        "lucide" => {
            let name = required(value, "name")?;
            ensure!(
                name.len() <= 64
                    && name.split('-').all(|part| !part.is_empty()
                        && part
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())),
                "Invalid icon name"
            );
        }
        "monogram" => {
            let text = required(value, "text")?;
            ensure!(
                text.encode_utf16().count() <= 32
                    && text.graphemes(true).count() <= 2
                    && regex::Regex::new(r"^[\p{L}\p{N}][\p{L}\p{N}\p{M}\x{200c}\x{200d}]*$")?
                        .is_match(text),
                "Invalid monogram"
            );
        }
        "emoji" => ensure!(
            required(value, "emoji")?.encode_utf16().count() <= 32,
            "Invalid emoji"
        ),
        _ => anyhow::bail!("Unknown project icon"),
    }
    Ok(())
}

pub(crate) fn scripts(list: &Value, current: &Value) -> Result<()> {
    let mut ids = std::collections::HashSet::new();
    for script in list.as_array().context("Expected project scripts")? {
        let id = required(script, "id")?;
        let existing = current["scripts"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["id"] == id));
        ensure!(
            ids.insert(id)
                && (existing
                    || (id.len() <= 24
                        && !id.starts_with('-')
                        && id
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))),
            "Invalid script id"
        );
        required(script, "name")?;
        required(script, "command")?;
        ensure!(
            matches!(
                required(script, "icon")?,
                "play" | "test" | "lint" | "configure" | "build" | "debug"
            ) && script["runOnWorktreeCreate"].is_boolean(),
            "Invalid script"
        );
        for key in ["runOnSettle", "stopOnSettle", "async", "autoOpenPreview"] {
            ensure!(
                script.get(key).is_none_or(Value::is_boolean),
                "Invalid script option"
            );
        }
        if script.get("previewUrl").is_some() {
            required(script, "previewUrl")?;
        }
    }
    Ok(())
}

pub(super) fn validate(input: &Value, current: &Value) -> Result<()> {
    if let Some(value) = input.get("scripts") {
        scripts(value, current)?;
    }
    if let Some(value) = input.get("defaultModelSelection") {
        ensure!(
            value.is_null() || crate::settings::model(value),
            "Invalid default model"
        );
    }
    if !input["defaultThreadEnvMode"].is_null() {
        ensure!(
            matches!(
                required(input, "defaultThreadEnvMode")?,
                "local" | "worktree"
            ),
            "Invalid default environment"
        );
    }
    if !input["faviconPath"].is_null() {
        let path = required(input, "faviconPath")?;
        ensure!(
            path.encode_utf16().count() <= 1024
                && !path.contains(['\\', ':'])
                && Path::new(path)
                    .components()
                    .all(|p| matches!(p, std::path::Component::Normal(_)))
                && path.rsplit_once('.').is_some_and(|(_, ext)| matches!(
                    ext.to_ascii_lowercase().as_str(),
                    "avif" | "gif" | "icns" | "ico" | "jpeg" | "jpg" | "png" | "svg" | "webp"
                )),
            "Invalid favicon path"
        );
    }
    icon(&input["projectIcon"])
}

pub(super) fn optional(value: &Value) -> Option<String> {
    (!value.is_null()).then(|| value.to_string())
}
