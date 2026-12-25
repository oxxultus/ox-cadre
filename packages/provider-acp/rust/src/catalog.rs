use serde_json::Value;

use cadre_provider_core::{AuthMethod, Model};

fn text(value: &Value, max: usize) -> Option<&str> {
    value.as_str().filter(|s| {
        !s.is_empty() && s.len() <= max && *s == s.trim() && !s.chars().any(char::is_control)
    })
}

pub(crate) fn methods(hello: &Value) -> Vec<AuthMethod> {
    let mut result = Vec::<AuthMethod>::new();
    for method in hello["authMethods"].as_array().into_iter().flatten() {
        if method.get("type").is_some() && method["type"] != "agent" {
            continue;
        }
        if let Some(id) = text(&method["id"], 128)
            && !result.iter().any(|item| item.id == id)
        {
            result.push(AuthMethod {
                id: id.to_owned(),
                name: text(&method["name"], 256).unwrap_or(id).to_owned(),
            });
            if result.len() == 32 {
                break;
            }
        }
    }
    result
}

pub(crate) fn selector(setup: &Value) -> Option<&Value> {
    setup["configOptions"]
        .as_array()?
        .iter()
        .find(|o| o["category"] == "model" && o["type"] == "select")
}

pub fn models(setup: &Value) -> Vec<Model> {
    let (items, key, current) = if let Some(option) = selector(setup) {
        (&option["options"], "value", &option["currentValue"])
    } else {
        let models = &setup["models"];
        (
            &models["availableModels"],
            "modelId",
            &models["currentModelId"],
        )
    };
    let mut seen = std::collections::HashSet::new();
    let mut result: Vec<_> = items
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|group| {
            group["options"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_else(|| std::slice::from_ref(group))
        })
        .filter_map(|item| {
            let id = text(&item[key], 512)?;
            seen.insert(id).then(|| Model {
                id: id.to_owned(),
                name: text(&item["name"], 512).unwrap_or(id).to_owned(),
                selected: current == id,
            })
        })
        .take(512)
        .collect();
    if !result.is_empty() && !result.iter().any(|m| m.selected) {
        result[0].selected = true;
    }
    result
}

// ACP assigns its own configuration IDs. An ambiguous ID could address a
// different option (including the agent's permission mode), so never offer it.
pub(crate) fn reasoning(setup: &Value) -> Option<Value> {
    let options = setup["configOptions"].as_array()?;
    let mut reasoning = options.iter().filter(|o| {
        o["type"] == "select"
            && matches!(o["category"].as_str(), Some("thought_level" | "thinking"))
    });
    let option = reasoning.next()?;
    let id = text(&option["id"], 256)?;
    if reasoning.next().is_some() || options.iter().filter(|o| o["id"] == id).count() != 1 {
        return None;
    }
    let current = text(&option["currentValue"], 256)?;
    let mut choices = vec![];
    let mut seen = std::collections::HashSet::new();
    for choice in option["options"].as_array()?.iter().flat_map(|item| {
        item["options"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_else(|| std::slice::from_ref(item))
    }) {
        let value = text(&choice["value"], 256)?;
        if !seen.insert(value) || seen.len() > 32 {
            return None;
        }
        choices.push(serde_json::json!({"id":value,"label":text(&choice["name"],256).unwrap_or(value),"isDefault":current==value}));
    }
    if !seen.contains(current) {
        return None;
    }
    let descriptor = serde_json::json!({"id":id,"label":text(&option["name"],256).unwrap_or(id),"type":"select",
        "role":"reasoning","currentValue":current,"options":choices});
    (descriptor.to_string().len() <= 8192).then_some(descriptor)
}
