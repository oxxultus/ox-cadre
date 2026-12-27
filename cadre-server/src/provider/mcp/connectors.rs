//! Built-in connectors are part of the release. Only consent and OAuth configuration
//! are local. No URL, executable, policy or token is accepted from a catalog client.
use super::*;
use std::sync::LazyLock;

static CATALOG: LazyLock<Vec<Value>> = LazyLock::new(|| {
    let mut catalog: Value = serde_json::from_str(include_str!("../../../connectors/catalog.json"))
        .expect("built-in catalog");
    assert_eq!(catalog["schemaVersion"], 1);
    let mut items = catalog["connectors"]
        .take()
        .as_array()
        .expect("connector list")
        .clone();
    for item in &mut items {
        let hash = format!("{:x}", Sha256::digest(item.to_string()));
        item["digest"] = json!(hash);
        item["server"] = json!(format!("cadre-connector-{}", item["id"].as_str().unwrap()));
    }
    items
});

fn name(item: &Value) -> &str {
    item["server"].as_str().unwrap()
}

fn entry<'a>(raw: &'a Value, item: &Value) -> Option<&'a Value> {
    let row = &raw["connectors"][name(item)];
    (row["digest"] == item["digest"] && row["url"] == item["endpoint"]).then_some(row)
}

pub(super) fn active(raw: &Value) -> impl Iterator<Item = (&'static str, &Value)> {
    CATALOG
        .iter()
        .filter_map(|i| entry(raw, i).map(|row| (name(i), row)))
}

pub(super) fn scoped(raw: &Value, server: &str) -> Option<&'static str> {
    let item = CATALOG.iter().find(|i| name(i) == server)?;
    entry(raw, item)?;
    item["endpoint"].as_str()
}

pub(crate) fn list(app: &App) -> Value {
    let state = managed::state(app);
    json!(
        CATALOG
            .iter()
            .map(|item| {
                let mut card = item.clone();
                let server = name(item);
                let ready = entry(&state.raw, item).is_some();
                card["enabled"] = json!(ready);
                card["needsSignIn"] = json!(
                    ready
                        && item["auth"] != "none"
                        && state
                            .clients
                            .get(&(String::new(), server.to_owned()))
                            .is_none_or(|c| c.grant_id().is_none())
                );
                card
            })
            .collect::<Vec<_>>()
    )
}

fn configure(raw: &Value, input: &Value) -> Result<Value> {
    let id = required(input, "id")?;
    let item = CATALOG
        .iter()
        .find(|i| i["id"] == id)
        .context("Unknown built-in connector")?;
    ensure!(
        required(input, "digest")? == item["digest"],
        "Connector changed. Refresh Tools."
    );
    let key = name(item);
    let mut next = raw.clone();
    if !input["enabled"]
        .as_bool()
        .context("Missing connector switch")?
    {
        if let Some(entries) = next["connectors"].as_object_mut() {
            entries.remove(key);
        }
        return Ok(next);
    }
    ensure!(input["consent"] == true, "Review the connector first");
    ensure!(entry(raw, item).is_none(), "Connector already active");
    let mut row = json!({"url":item["endpoint"],"digest":item["digest"],"enabled":true});
    match item["auth"].as_str() {
        Some("google") => {
            let id = required(input, "clientId")?.trim();
            ensure!(
                id.len() <= 512
                    && id.ends_with(".apps.googleusercontent.com")
                    && !id.chars().any(char::is_whitespace),
                "Use a Google OAuth client ID"
            );
            row["oauth"] = json!({"clientId":id});
            if input.get("clientSecret").is_some() {
                row["oauth"]["clientSecret"] = json!(required(input, "clientSecret")?);
            }
        }
        Some("oauth") => row["oauth"] = json!({}),
        Some("none") => {}
        _ => anyhow::bail!("Unsupported connector authentication"),
    }
    next["connectors"][key] = row;
    Ok(next)
}

pub(crate) fn change(app: &App, input: &Value) -> Result<Value> {
    let mut state = managed::state(app);
    let next = configure(&state.raw, input)?;
    state.replace(next)?;
    drop(state);
    Ok(json!({"connectors":list(app)}))
}

pub(super) fn tools(policy: &str, tools: &mut Vec<Value>) -> Result<()> {
    match policy {
        "mail-read" => tools.retain(|t| t["readOnly"] == true && chat::gmail_read(&t["name"])),
        "docs-read" => tools.retain_mut(|t| {
            let keep = matches!(
                t["name"].as_str(),
                Some(
                    "microsoft_docs_search"
                        | "microsoft_docs_fetch"
                        | "microsoft_code_sample_search"
                )
            );
            if keep {
                t["readOnly"] = json!(true);
            }
            keep
        }),
        "confirm-writes" => {}
        _ => anyhow::bail!("Unknown connector policy"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn catalog_is_release_bound_and_separate_from_mcp() {
        let mut raw = json!({"environment":{"gmail":{"url":"https://example.org"}}});
        let mut seen = std::collections::BTreeSet::new();
        for i in CATALOG.iter() {
            assert!(valid_name(name(i)) && seen.insert(name(i)));
            assert!(i["endpoint"].as_str().unwrap().starts_with("https://"));
            let mut req = json!({"id":i["id"],"digest":i["digest"],"enabled":true,"url":"https://example.org","clientId":"abc.apps.googleusercontent.com"});
            assert!(configure(&raw, &req).is_err());
            req["consent"] = json!(true);
            raw = configure(&raw, &req).unwrap();
            assert_eq!(entry(&raw, i).unwrap()["url"], i["endpoint"]);
            assert!(configure(&raw, &req).is_err());
            let mut tools = vec![json!({"name":"delete","readOnly":true})];
            super::tools(i["policy"].as_str().unwrap(), &mut tools).unwrap();
            if i["policy"] != "confirm-writes" {
                assert!(tools.is_empty())
            }
            raw["connectors"][name(i)]["digest"] = json!("changed");
            assert!(entry(&raw, i).is_none());
            req["enabled"] = json!(false);
            raw = configure(&raw, &req).unwrap();
            assert!(raw["connectors"].get(name(i)).is_none());
        }
        assert_eq!(raw["environment"]["gmail"]["url"], "https://example.org")
    }
}
