use super::{App, auth, read, required, save};
use crate::net;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{io::AsyncReadExt, process::Command, time::timeout};
use uuid::Uuid;

const MASK: &str = "••••••";

pub(super) fn redact(settings: &mut Value) {
    if let Some(providers) = settings
        .get_mut("providerInstances")
        .and_then(Value::as_object_mut)
    {
        for provider in providers.values_mut() {
            if let Some(env) = provider
                .get_mut("environment")
                .and_then(Value::as_array_mut)
            {
                for row in env {
                    if row["sensitive"] == true
                        && row["value"].as_str().is_some_and(|s| !s.is_empty())
                    {
                        row["value"] = json!("");
                        row["valueRedacted"] = json!(true);
                    }
                }
            }
        }
    }
    for (field, token) in HOST_FIELDS {
        if let Some(hosts) = settings.get_mut(field).and_then(Value::as_array_mut) {
            for row in hosts {
                if row[token].as_str().is_some_and(|s| !s.is_empty()) {
                    row[token] = json!(MASK)
                }
            }
        }
    }
    if let Some(map) = settings
        .get_mut("textGenerators")
        .and_then(Value::as_object_mut)
    {
        for entry in map.values_mut() {
            if entry["apiKey"].as_str().is_some_and(|s| !s.is_empty()) {
                entry["apiKey"] = json!(MASK)
            }
        }
    }
}

fn key_path(dir: &Path, id: &Value) -> Result<Option<PathBuf>> {
    if id.is_null() {
        return Ok(None);
    }
    let id = Uuid::parse_str(id.as_str().context("Invalid key identifier")?)?;
    Ok(Some(dir.join(format!("generator-keys-{id}.json"))))
}

pub(super) fn load(dir: &Path) -> Result<Value> {
    let mut raw = read(&dir.join("settings.json"), json!({}))?;
    if let Some(id) = raw
        .as_object_mut()
        .and_then(|obj| obj.remove("cadreGeneratorKeys"))
    {
        let path = key_path(dir, &id)?.context("Missing key file")?;
        ensure!(path.symlink_metadata()?.is_file(), "Invalid key file");
        let keys = read(&path, Value::Null)?;
        for (name, item) in keys.as_object().context("Missing generator keys")? {
            if let Some(id) = name.strip_prefix("@provider/") {
                let provider = &mut raw["providerInstances"][id];
                ensure!(
                    item["driver"] == provider["driver"] && item["config"] == provider["config"],
                    "Provider key binding changed"
                );
                for row in provider["environment"]
                    .as_array_mut()
                    .context("Missing provider environment")?
                {
                    if row["valueRedacted"] == true {
                        let name = required(row, "name")?;
                        let value = item["values"][name]
                            .as_str()
                            .context("Missing provider key")?;
                        ensure!(
                            row["sensitive"] == true
                                && row["value"] == ""
                                && row.get("secret").is_none(),
                            "Invalid provider key"
                        );
                        row["value"] = json!(value);
                        row.as_object_mut().unwrap().remove("valueRedacted");
                    }
                }
                continue;
            }
            if name.starts_with('@') {
                let (field, token) = HOST_FIELDS
                    .into_iter()
                    .find(|(field, _)| name.starts_with(&format!("@{field}/")))
                    .context("Unknown host key")?;
                let host = raw[field]
                    .as_array_mut()
                    .and_then(|hosts| hosts.iter_mut().find(|h| &device_key(field, h) == name))
                    .context("Missing device host")?;
                ensure!(
                    host[token] == MASK && host["gatewayUrl"] == item["gatewayUrl"],
                    "Device token binding changed"
                );
                host[token] = json!(required(item, "value")?);
                continue;
            }
            let config = &mut raw["textGenerators"][name];
            ensure!(
                config["apiKey"] == MASK
                    && config["baseUrl"] == item["baseUrl"]
                    && config["kind"] == item["kind"],
                "Generator key binding changed"
            );
            config["apiKey"] = json!(required(item, "value")?);
        }
    }
    Ok(raw)
}

// Publish the redacted settings only after the new private file is durable. A crash
// between writes can leave an unused key file, never a key attached to a new endpoint.
pub(super) fn save_preferences(dir: &Path, next: &Value) -> Result<()> {
    let path = dir.join("settings.json");
    let old = key_path(dir, &read(&path, json!({}))?["cadreGeneratorKeys"])?;
    let mut output = next.clone();
    let mut keys = json!({});
    if let Some(map) = next["textGenerators"].as_object() {
        for (id, row) in map {
            if let Some(secret) = row["apiKey"].as_str().filter(|s| !s.is_empty()) {
                keys[id] = json!({"baseUrl":row["baseUrl"],"kind":row["kind"],"value":secret});
            }
        }
    }
    for (field, token) in HOST_FIELDS {
        if let Some(hosts) = next[field].as_array() {
            for row in hosts {
                if let Some(value) = row[token].as_str().filter(|v| !v.is_empty()) {
                    keys[device_key(field, row)] =
                        json!({"gatewayUrl":row["gatewayUrl"],"value":value});
                }
            }
        }
    }
    if let Some(providers) = next["providerInstances"].as_object() {
        for (id, provider) in providers {
            let mut values = json!({});
            for row in provider["environment"].as_array().into_iter().flatten() {
                if row["sensitive"] == true && row["value"].as_str().is_some_and(|s| !s.is_empty())
                {
                    values[required(row, "name")?] = row["value"].clone();
                }
            }
            if values.as_object().is_some_and(|map| !map.is_empty()) {
                keys[format!("@provider/{id}")] = json!({"driver":provider["driver"],"config":provider["config"],"values":values});
            }
        }
    }
    let mut pending = None;
    if keys.as_object().is_some_and(|m| !m.is_empty()) {
        output["cadreGeneratorKeys"] = json!(Uuid::new_v4());
        pending = key_path(dir, &output["cadreGeneratorKeys"])?;
        if let Some(key_file) = &pending {
            save(key_file, &keys)?
        }
        redact(&mut output);
    }
    if let Err(e) = save(&path, &output) {
        if let Some(file) = pending {
            let _ = fs::remove_file(file);
        }
        return Err(e);
    }
    if let Some(file) = old {
        let _ = fs::remove_file(file);
    }
    Ok(())
}

fn identifier(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
}

pub(crate) fn reference(source: &Value) -> Result<(&str, &str)> {
    let provider = required(source, "provider")?;
    let key = required(source, "reference")?;
    ensure!(
        identifier(provider)
            && key.len() <= 1024
            && source.as_object().is_some_and(|m| m.len() == 2),
        "Invalid secret reference"
    );
    let without = key
        .strip_prefix("op://")
        .context("Expected a 1Password reference")?;
    let (path, query) = without.split_once('?').unwrap_or((without, ""));
    let parts: Vec<_> = path.split('/').collect();
    ensure!(
        (3..=4).contains(&parts.len())
            && parts.iter().all(|s| !s.is_empty()
                && s.trim() == *s
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._- ".contains(&b))),
        "Invalid secret reference"
    );
    ensure!(
        query.is_empty()
            || query
                .split_once('=')
                .is_some_and(|(name, value)| !name.is_empty()
                    && name.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
                    && identifier(value)),
        "Invalid query"
    );
    Ok((provider, key))
}

fn config(v: &Value, old: &Value) -> Result<Value> {
    let kind = required(v, "kind")?;
    ensure!(
        matches!(kind, "openaiCompatible" | "anthropic"),
        "Unsupported driver"
    );
    let base = required(v, "baseUrl")?;
    let url = url::Url::parse(base)?;
    ensure!(
        base.len() <= 2048
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && (url.scheme() == "https"
                || url.scheme() == "http"
                    && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))),
        "Invalid model endpoint"
    );
    let mut result =
        json!({"kind":kind,"baseUrl":base,"enabled":v["enabled"].as_bool().unwrap_or(true)});
    if v.get("label").is_some() {
        result["label"] = json!(required(v, "label")?)
    }
    let key = v.get("apiKey").cloned().unwrap_or(json!(""));
    result["apiKey"] = if key == MASK {
        ensure!(
            old["baseUrl"] == base && old["kind"] == kind,
            "Re-enter the key for this endpoint"
        );
        old["apiKey"].clone()
    } else {
        if let Some(s) = key.as_str() {
            ensure!(
                s.len() <= 8192 && s.trim() == s && !s.chars().any(char::is_control),
                "Invalid API key"
            )
        } else {
            reference(&key)?;
        }
        key
    };
    Ok(result)
}

pub(super) fn merge(settings: &mut Value, field: &str, patch: &Value) -> Result<()> {
    if settings[field].is_null() {
        settings[field] = json!({})
    }
    let map = settings[field]
        .as_object_mut()
        .context("Invalid provider settings")?;
    for (id, entry) in patch.as_object().context("Invalid patch")? {
        ensure!(identifier(id), "Invalid provider ID");
        if entry.is_null() {
            map.remove(id);
            continue;
        }
        let value = if field == "secretProviders" {
            let account = required(&entry["config"], "account")?;
            let label = required(entry, "label")?;
            ensure!(
                entry["kind"] == "one_password"
                    && identifier(account)
                    && label.chars().count() <= 64,
                "Unknown secret provider"
            );
            json!({"kind":"one_password","label":label,"config":{"account":account}})
        } else {
            config(
                entry.get("update").unwrap_or(entry),
                map.get(id).unwrap_or(&Value::Null),
            )?
        };
        map.insert(id.clone(), value);
        ensure!(map.len() <= 64, "Too many generators");
    }
    Ok(())
}

pub(crate) async fn resolve(app: &App, source: &Value) -> Result<String> {
    if let Some(value) = source.as_str() {
        return Ok(value.into());
    }
    resolve_reference(&app.settings, app.onepassword_cli.as_deref(), source).await
}

pub(crate) async fn resolve_reference(
    settings: &super::Settings,
    command: Option<&Path>,
    source: &Value,
) -> Result<String> {
    let (provider, key) = reference(source)?;
    let command = command.context("1Password CLI disabled")?;
    let account = {
        let state = settings
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("Settings busy"))?;
        required(
            &state.preferences["secretProviders"][provider]["config"],
            "account",
        )?
        .to_owned()
    };
    let mut child = Command::new(command)
        .args(["read", &format!("--account={account}"), "--no-newline", key])
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut out = String::new();
    child
        .stdout
        .take()
        .context("Missing secret pipe")?
        .take(8193)
        .read_to_string(&mut out)
        .await?;
    ensure!(
        !out.is_empty()
            && out.len() <= 8192
            && !out.chars().any(char::is_control)
            && child.wait().await?.success(),
        "Secret unresolved"
    );
    Ok(out)
}

pub(crate) fn denied() -> Value {
    json!({"_tag":"EnvironmentAuthorizationError","requiredScope":auth::PROVIDERS_MANAGE,"message":"Missing provider management permission."})
}

pub(super) async fn call(
    app: &App,
    access: auth::Permissions,
    tag: &str,
    input: &Value,
) -> Result<Value, Value> {
    let check = tag == "server.checkSecretSource";
    let error = || {
        if check {
            json!({"_tag":"Failed","detail":"Check the 1Password reference, account and CLI configuration."})
        } else {
            json!({"_tag":"TextGeneratorError","detail":"Check the model API address, credentials and model selection."})
        }
    };
    if check && !access.providers_manage {
        return Err(denied());
    }
    let Ok(_permit) = app.readers.clone().try_acquire_owned() else {
        return if check { Ok(error()) } else { Err(error()) };
    };
    if check {
        return Ok(
            if input["source"].is_object()
                && matches!(
                    timeout(Duration::from_secs(30), resolve(app, &input["source"])).await,
                    Ok(Ok(_))
                )
            {
                json!({"_tag":"Resolved"})
            } else {
                error()
            },
        );
    }
    let id = required(input, "id").map_err(|_| error())?;
    let saved =
        app.settings.state.lock().map_err(|_| error())?.preferences["textGenerators"][id].clone();
    let cfg = match input.get("config") {
        Some(v) => config(v, &saved).map_err(|_| error())?,
        None if !saved.is_null() => saved,
        _ => return Err(error()),
    };
    if cfg["apiKey"].is_object() && !access.providers_manage {
        return Err(denied());
    }
    timeout(Duration::from_secs(45), models(app, input, &cfg))
        .await
        .map_err(|_| error())?
        .map_err(|_| error())
}

async fn models(app: &App, input: &Value, cfg: &Value) -> Result<Value> {
    let anthropic = cfg["kind"] == "anthropic";
    let key = resolve(app, &cfg["apiKey"]).await?;
    let base = required(cfg, "baseUrl")?.trim_end_matches('/');
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(20))
        .build()?;
    let request = |req: reqwest::RequestBuilder| {
        if anthropic {
            req.header("anthropic-version", "2023-06-01")
                .header("x-api-key", &key)
        } else if key.is_empty() {
            req
        } else {
            req.bearer_auth(&key)
        }
    };
    let mut items = BTreeMap::new();
    let mut after = None;
    let mut total = 0;
    for _ in 0..10 {
        let mut req = request(client.get(format!("{base}/models")));
        if anthropic {
            req = req.query(&[("limit", "1000")])
        }
        if let Some(cursor) = &after {
            req = req.query(&[("after_id", cursor)])
        }
        let body = net::json(req, 2 * 1024 * 1024).await?;
        for row in body["data"].as_array().context("Missing models")? {
            let Some(id) = row["id"].as_str().map(str::trim).filter(|v| !v.is_empty()) else {
                continue;
            };
            let name = row[if anthropic { "display_name" } else { "name" }]
                .as_str()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .unwrap_or(id);
            ensure!(
                id.len() <= 512 && name.len() <= 1024 && items.len() < 10000,
                "Model catalog too large"
            );
            let model = json!({"id":id,"name":name});
            total += model.to_string().len();
            ensure!(total <= 2 * 1024 * 1024, "Model catalog too large");
            items.insert(id.to_owned(), model);
        }
        if !anthropic || body["has_more"] != true {
            break;
        }
        let cursor = required(&body, "last_id")?.to_owned();
        if after.as_ref() == Some(&cursor) {
            bail!("Repeated model cursor")
        }
        after = Some(cursor);
    }
    let mut reply = json!({"models":items.into_values().collect::<Vec<_>>()});
    if input["test"] == true {
        let model = input["model"]
            .as_str()
            .or_else(|| reply["models"][0]["id"].as_str())
            .context("Missing model")?;
        let mut data =
            json!({"model":model,"messages":[{"role":"user","content":"Reply with OK."}]});
        let endpoint = if anthropic {
            data["max_tokens"] = json!(8192);
            "messages"
        } else {
            "chat/completions"
        };
        let body = net::json(
            request(client.post(format!("{base}/{endpoint}"))).json(&data),
            1024 * 1024,
        )
        .await?;
        let text = if anthropic {
            body["content"][0]["text"].as_str()
        } else {
            body["choices"][0]["message"]["content"].as_str()
        };
        ensure!(
            text.is_some_and(|s| !s.trim().is_empty()),
            "Missing test reply"
        );
        reply["testedModel"] = json!(model);
    }
    Ok(reply)
}
pub(super) const HOST_FIELDS: [(&str, &str); 2] = [
    ("easDeviceHosts", "accessToken"),
    ("simlockDeviceHosts", "agentToken"),
];

fn device_key(field: &str, row: &Value) -> String {
    format!("@{field}/{}", row["id"].as_str().unwrap_or_default())
}
pub(super) fn merge_hosts(settings: &mut Value, field: &str, patch: &Value) -> Result<()> {
    let simlock = field == "simlockDeviceHosts";
    let token = if simlock { "agentToken" } else { "accessToken" };
    let mut rows = patch.as_array().context("Expected device hosts")?.clone();
    ensure!(rows.len() <= 64, "Too many device hosts");
    let mut seen = std::collections::HashSet::new();
    for row in &mut rows {
        let id = required(row, "id")?.to_owned();
        let label = required(row, "label")?;
        ensure!(
            identifier(&id)
                && id != "local"
                && !id.contains('.')
                && seen.insert(id.clone())
                && label.len() <= 256,
            "Invalid device host"
        );
        let number = |key: &str, default: u64, min: u64, max: u64| -> Result<u64> {
            let value = row
                .get(key)
                .map_or(Some(default), Value::as_u64)
                .context("Invalid host limit")?;
            ensure!((min..=max).contains(&value), "Invalid host limit");
            Ok(value)
        };
        let mut next = if simlock {
            ensure!(row["kind"] == "simlock", "Expected a Simlock host");
            json!({"id":id,"label":label,"kind":"simlock","gatewayUrl":crate::net::origin(required(row,"gatewayUrl")?)?,
                "maxLeases":number("maxLeases",2,1,20)?,"maxLeaseMinutes":number("maxLeaseMinutes",60,5,240)?})
        } else {
            let minutes = number("maxSessionMinutes", 30, 1, 115)?;
            let idle = number("idleMinutes", 10, 1, 60)?;
            ensure!(row["kind"] == "eas" && idle < minutes, "Invalid Expo host");
            let mut host = json!({"id":id,"label":label,"kind":"eas","maxSessionMinutes":minutes,"idleMinutes":idle,
                "maxConcurrentSessions":number("maxConcurrentSessions",2,1,20)?});
            if row.get("appId").is_some() {
                host["appId"] = json!(required(row, "appId")?)
            }
            host
        };
        let value = row.get(token).cloned().unwrap_or_else(|| json!(""));
        next[token] = if value == MASK {
            let old = settings[field]
                .as_array()
                .and_then(|v| v.iter().find(|r| r["id"] == id))
                .context("Missing device host")?;
            ensure!(
                old["gatewayUrl"] == next["gatewayUrl"],
                "Re-enter the token for a different gateway"
            );
            old[token].clone()
        } else {
            if let Some(v) = value.as_str() {
                ensure!(
                    (v.is_empty() || cfg!(any(unix, windows)))
                        && v.len() <= 8192
                        && v.trim() == v
                        && !v.chars().any(char::is_control),
                    "Invalid device token"
                )
            } else {
                reference(&value)?;
            }
            value
        };
        *row = next;
    }
    settings[field] = Value::Array(rows);
    Ok(())
}

impl super::Settings {
    pub(crate) fn device_host(&self, field: &str, id: Option<&str>) -> Option<Value> {
        let id = id?;
        self.state.lock().ok()?.preferences[field]
            .as_array()?
            .iter()
            .find(|h| h["id"] == id)
            .cloned()
    }
}

#[cfg(test)]
mod provider_secrets {
    use super::*;

    #[test]
    fn preserves_masked_values_only_for_the_same_provider_and_command() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let original = json!({"driver":"acpRegistry","config":{"commandPath":"/bin/tool"},
            "environment":[{"name":"KEY","value":"test-private-value","sensitive":true}]});
        let mut settings = json!({"providerInstances":{"local":original}});
        save_preferences(dir.path(), &settings)?;
        assert!(
            !fs::read_to_string(dir.path().join("settings.json"))?.contains("test-private-value")
        );
        assert_eq!(load(dir.path())?, settings);
        redact(&mut settings);
        let record = &mut settings["providerInstances"]["local"];
        assert_eq!(record["environment"][0]["value"], "");
        assert_eq!(record["environment"][0]["valueRedacted"], true);
        let mut changed = record.clone();
        changed["config"]["commandPath"] = json!("/bin/other");
        assert!(crate::provider::environment::restore(&mut changed, &original).is_err());
        crate::provider::environment::restore(record, &original)?;
        assert_eq!(record, &original);
        record["environment"] = json!([]);
        save_preferences(dir.path(), &settings)?;
        assert_eq!(load(dir.path())?, settings);
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
        Ok(())
    }
}
