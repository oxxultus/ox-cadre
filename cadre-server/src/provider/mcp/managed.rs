//! A server identity belongs to one environment or project. Its authorization cannot follow a URL edit.
use super::*;
type Key = (String, String);
type Clients = BTreeMap<Key, Arc<gateway::OAuth>>;
pub(crate) struct Managed {
    pub(super) raw: Value,
    access: Value,
    pub(super) clients: Clients,
    pub(super) revision: u64,
    dir: PathBuf,
}

fn key(project: Option<&str>, name: &str) -> Key {
    (project.unwrap_or_default().into(), name.into())
}
fn group<'a>(raw: &'a Value, project: Option<&str>) -> &'a Value {
    match project {
        Some(p) => &raw["projects"][p],
        None => &raw["environment"],
    }
}
fn group_mut<'a>(raw: &'a mut Value, project: Option<&str>) -> &'a mut Value {
    let value = match project {
        Some(p) => &mut raw["projects"][p],
        None => &mut raw["environment"],
    };
    if value.is_null() {
        *value = json!({});
    }
    value
}
fn scope_rows(raw: &Value) -> impl Iterator<Item = (Option<&str>, &Value)> {
    std::iter::once((None, &raw["environment"])).chain(
        raw["projects"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, v)| (Some(k.as_str()), v)),
    )
}
fn has_transport(entry: &Value) -> bool {
    entry.get("url").is_some() || entry.get("command").is_some()
}
fn keep(old: &Value, new: &Value) -> bool {
    old.get("url") == new.get("url")
        && old.get("command") == new.get("command")
        && old.get("args") == new.get("args")
}
fn preserve(old: &Value, new: &Value, field: &str, name: &str) -> Result<String> {
    ensure!(keep(old, new), "Enter credentials for the new target");
    if field == "oauth" {
        for k in [
            "clientId",
            "issuer",
            "tokenEndpoint",
            "authorizationEndpoint",
        ] {
            ensure!(
                old[field][k] == new[field][k],
                "Enter credentials for the new client"
            );
        }
    }
    Ok(required(&old[field], name)?.into())
}

fn rows(entry: &Value, field: &str) -> Value {
    json!(
        entry[field]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(name, _)| json!({"name":name,"value":"","sensitive":true,"valueRedacted":true}))
            .collect::<Vec<_>>()
    )
}
fn public_entry(entry: &Value) -> Value {
    let mut out = json!({"enabled":entry["enabled"]!=false});
    if entry.get("command").is_some() {
        out["transport"] = json!({"type":"stdio","command":entry["command"],"args":entry.get("args").cloned().unwrap_or(json!([])),"env":rows(entry,"env")});
    } else if entry.get("url").is_some() {
        let mut transport =
            json!({"type":"http","url":entry["url"],"headers":rows(entry,"headers")});
        if let Some(oauth) = entry.get("oauth")
            && oauth["clientId"].is_string()
        {
            let mut config = oauth.clone();
            if config.get("clientSecret").is_some() {
                config["clientSecret"] = json!({"value":"","sensitive":true,"valueRedacted":true});
            }
            transport["oauth"] = config;
        }
        out["transport"] = transport;
    }
    out
}

fn from_settings(name: &str, config: &Value, old: &Value, project: bool) -> Result<Value> {
    let mut entry = json!({"enabled":config["enabled"]!=false});
    let Some(transport) = config.get("transport") else {
        ensure!(
            project && config["enabled"].is_boolean(),
            "Missing transport"
        );
        return Ok(entry);
    };
    let field = match required(transport, "type")? {
        "stdio" => {
            entry["command"] = json!(required(transport, "command")?);
            entry["args"] = transport.get("args").cloned().unwrap_or(json!([]));
            "env"
        }
        "http" => {
            entry["url"] = json!(required(transport, "url")?);
            if let Some(oauth) = transport.get("oauth") {
                required(oauth, "clientId")?;
                entry["oauth"] = oauth.clone();
                if let Some(v) = oauth.get("clientSecret") {
                    let value = if v["valueRedacted"] == true {
                        let previous = v["storedAs"]["server"].as_str().unwrap_or(name);
                        preserve(&old[previous], &entry, "oauth", "clientSecret")?
                    } else {
                        required(v, "value")?.into()
                    };
                    entry["oauth"]["clientSecret"] = json!(value);
                }
            }
            "headers"
        }
        _ => anyhow::bail!("Unknown transport"),
    };
    if let Some(variables) = transport.get(field) {
        for var in variables.as_array().context("Invalid MCP variables")? {
            let k = required(var, "name")?;
            ensure!(entry[field].get(k).is_none(), "Duplicate MCP variable");
            let value = if var["valueRedacted"] == true {
                let previous = var["storedAs"]["server"].as_str().unwrap_or(name);
                let old_key = var["storedAs"]["variable"].as_str().unwrap_or(k);
                preserve(&old[previous], &entry, field, old_key)?
            } else {
                var["value"].as_str().context("Missing variable")?.into()
            };
            entry[field][k] = json!(value);
        }
    }
    server(name, &entry)?;
    Ok(entry)
}

impl Managed {
    pub(crate) fn load(dir: &Path) -> Result<Self> {
        let raw = vault::read(&dir.join("agent-servers.json"), json!({}))?;
        let access = crate::settings::read(&dir.join("mcp-access.json"), json!({}))?;
        ensure!(access.is_object(), "Invalid MCP access list");
        let mut state = Self {
            raw,
            access,
            clients: BTreeMap::new(),
            revision: 0,
            dir: dir.into(),
        };
        state.clients = state.build(&state.raw)?;
        Ok(state)
    }
    // Access contains only project/agent IDs, server names and reviewed fingerprints.
    // Changing a grant must not unlock or rewrite the credential vault.
    pub(super) fn set_access(&mut self, project: &str, access: Value) -> Result<()> {
        let mut next = self.access.clone();
        next[project] = access;
        crate::settings::save(&self.dir.join("mcp-access.json"), &next)?;
        self.access = next;
        self.revision = self.revision.wrapping_add(1);
        Ok(())
    }

    // Project IDs cannot be empty. The empty slot is only a template, never a runtime grant.
    pub(crate) fn initialize_project(&mut self, project: &str) -> Result<()> {
        if !project.is_empty()
            && self.access.get(project).is_none()
            && self.access[""].as_object().is_some_and(|agents| {
                agents
                    .values()
                    .any(|rules| rules.as_object().is_some_and(|map| !map.is_empty()))
            })
        {
            self.set_access(project, self.access[""].clone())?;
        }
        Ok(())
    }

    pub(super) fn reserves(&self, project: &str, agent: &str, name: &str) -> bool {
        // Keep stale grants reserved until explicitly released. The original source can reappear.
        [None, Some(project)]
            .into_iter()
            .any(|scope| group(&self.raw, scope).get(name).is_some())
            || self.access[project][agent]
                .as_object()
                .into_iter()
                .flat_map(|map| map.values())
                .any(|rule| rule["name"] == name)
    }

    fn build(&self, raw: &Value) -> Result<Clients> {
        let mut clients = Clients::new();
        for (project, entries) in scope_rows(raw) {
            if entries.is_null() {
                continue;
            }
            let map = entries.as_object().context("Invalid MCP map")?;
            ensure!(map.len() <= 128, "Too many servers");
            for (name, entry) in map {
                ensure!(valid_name(name), "Invalid server name");
                if !entry["url"].is_string() {
                    continue;
                }
                let explicit = entry.get("oauth").is_some();
                let headers = entry["headers"].as_object().is_some_and(|o| !o.is_empty());
                if !explicit && (raw["mcpGatewayEnabled"] != true || headers) {
                    continue;
                }
                ensure!(!headers, "OAuth and static credentials cannot be combined");
                validate_url(required(entry, "url")?)?;
                let k = key(project, name);
                if let Some(old) = self.clients.get(&k)
                    && group(&self.raw, project)[name] == *entry
                {
                    clients.insert(k, old.clone());
                    continue;
                }
                let spec = entry.get("oauth").cloned().unwrap_or(json!({}));
                let hash = if explicit && entry["url"].as_str().is_some_and(chat::gmail) {
                    Sha256::digest(serde_json::to_vec(&(&k, entry, "gmail.readonly"))?)
                } else {
                    Sha256::digest(serde_json::to_vec(&(&k, entry))?)
                };
                let path = self.dir.join(format!("mcp-grant-{hash:x}.json"));
                let oauth = gateway::OAuth::managed(&spec, path)?;
                clients.insert(k, Arc::new(oauth));
            }
        }
        for (name, row) in connectors::active(raw) {
            ensure!(
                raw["environment"].get(name).is_none(),
                "Connector conflicts with an existing MCP server"
            );
            let Some(auth) = row.get("oauth") else {
                continue;
            };
            let k = key(None, name);
            if let Some(old) = self.clients.get(&k)
                && self.raw["connectors"][name] == *row
            {
                clients.insert(k, old.clone());
                continue;
            }
            let hash = Sha256::digest(serde_json::to_vec(&(name, row))?);
            let oauth =
                gateway::OAuth::managed(auth, self.dir.join(format!("connector-{hash:x}.json")))?;
            clients.insert(k, Arc::new(oauth));
        }
        Ok(clients)
    }
    pub(crate) fn replace(&mut self, next: Value) -> Result<bool> {
        if self.raw == next {
            return Ok(false);
        }
        let clients = self.build(&next)?;
        vault::save(&self.dir.join("agent-servers.json"), &next)?;
        for (k, client) in &self.clients {
            if !clients.get(k).is_some_and(|v| Arc::ptr_eq(v, client)) {
                client.disconnect()?;
            }
        }
        self.clients = clients;
        self.raw = next;
        self.revision = self.revision.wrapping_add(1);
        Ok(true)
    }
    pub(crate) fn expose(&self, settings: &mut Value) {
        if let Some(flag) = self.raw.get("mcpGatewayEnabled") {
            settings["mcpGatewayEnabled"] = flag.clone();
        }
        for (project, entries) in scope_rows(&self.raw) {
            let Some(entries) = entries.as_object().filter(|m| !m.is_empty()) else {
                continue;
            };
            let out = match project {
                Some(id) => &mut settings["projectSettingsOverrides"][id],
                None => &mut *settings,
            };
            out["mcpServers"] = Value::Object(
                entries
                    .iter()
                    .map(|(k, v)| (k.clone(), public_entry(v)))
                    .collect(),
            );
        }
    }
    pub(crate) fn changes(&self, patch: &Value) -> bool {
        ["mcpServers", "mcpGatewayEnabled", "removeProjectMcpServer"]
            .iter()
            .any(|k| patch.get(k).is_some())
            || patch["projectSettingsOverrides"]
                .as_object()
                .is_some_and(|map| {
                    map.iter().any(|(id, row)| {
                        row.get("mcpServers").is_some()
                            || row.is_null() && self.raw["projects"].get(id).is_some()
                    })
                })
    }
    pub(crate) fn update(&self, patch: &mut Value) -> Result<Value> {
        let mut raw = self.raw.clone();
        let obj = patch.as_object_mut().context("Missing patch")?;
        if let Some(flag) = obj.remove("mcpGatewayEnabled") {
            ensure!(flag.is_boolean(), "Invalid gateway flag");
            raw["mcpGatewayEnabled"] = flag;
        }
        if let Some(servers) = obj.remove("mcpServers") {
            for (name, config) in servers.as_object().context("Invalid server list")? {
                ensure!(valid_name(name), "Invalid name");
                let target = group_mut(&mut raw, None);
                if config.is_null() {
                    target.as_object_mut().unwrap().remove(name);
                } else {
                    target[name] = from_settings(name, config, group(&self.raw, None), false)?;
                }
            }
        }
        if let Some(map) = obj
            .get_mut("projectSettingsOverrides")
            .and_then(Value::as_object_mut)
        {
            for (id, row) in map.iter_mut() {
                ensure!(!id.trim().is_empty() && id.len() <= 512, "Invalid project");
                if row.is_null() {
                    if let Some(projects) = raw["projects"].as_object_mut() {
                        projects.remove(id);
                    }
                } else if let Some(servers) =
                    row.as_object_mut().and_then(|m| m.remove("mcpServers"))
                {
                    let mut list = json!({});
                    for (name, config) in servers.as_object().context("Invalid overrides")? {
                        ensure!(valid_name(name), "Invalid name");
                        if !config.is_null() {
                            list[name] =
                                from_settings(name, config, group(&self.raw, Some(id)), true)?;
                        }
                    }
                    raw["projects"][id] = list;
                }
            }
            map.retain(|_, row| !row.as_object().is_some_and(|m| m.is_empty()));
            if map.is_empty() {
                obj.remove("projectSettingsOverrides");
            }
        }
        if let Some(remove) = obj.remove("removeProjectMcpServer") {
            let group = group_mut(&mut raw, Some(required(&remove, "projectId")?));
            group
                .as_object_mut()
                .context("Invalid project")?
                .remove(required(&remove, "name")?);
        }
        Ok(raw)
    }
    pub(super) fn scoped(
        &self,
        project: Option<&str>,
        name: &str,
    ) -> Option<(String, Arc<gateway::OAuth>, bool)> {
        if project.is_none()
            && let Some(url) = connectors::scoped(&self.raw, name)
        {
            return Some((
                url.to_owned(),
                self.clients.get(&key(None, name))?.clone(),
                true,
            ));
        }
        let entry = &group(&self.raw, project)[name];
        Some((
            entry["url"].as_str()?.into(),
            self.clients.get(&key(project, name))?.clone(),
            entry["enabled"] != false,
        ))
    }
}
pub(super) fn state(app: &App) -> std::sync::MutexGuard<'_, Managed> {
    app.settings
        .agent_servers
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

pub(crate) struct Snapshot {
    pub revision: u64,
    pub access: Value,
    pub excluded: std::collections::BTreeSet<String>,
    pub entries: Value,
    pub(super) clients: BTreeMap<String, Arc<gateway::OAuth>>,
}
pub(super) fn managed(app: &App, project: &str) -> Snapshot {
    let state = state(app);
    let mut entries = json!({});
    let mut clients = BTreeMap::new();
    for scope in [None, Some(project)] {
        for (name, entry) in group(&state.raw, scope).as_object().into_iter().flatten() {
            if !has_transport(entry) && entries[name].is_object() {
                entries[name]["enabled"] = entry["enabled"].clone();
            } else {
                entries[name] = entry.clone();
                clients.remove(name);
                if let Some(oauth) = state.clients.get(&key(scope, name)) {
                    clients.insert(name.clone(), oauth.clone());
                }
            }
        }
    }
    Snapshot {
        revision: state.revision,
        access: state.access[project].clone(),
        excluded: Default::default(),
        entries,
        clients,
    }
}

fn resolve_command(command: &str) -> Result<PathBuf> {
    let path = PathBuf::from(command);
    if path.is_absolute() {
        return Ok(path);
    }
    ensure!(
        !command.contains('/') && !command.contains('\\'),
        "Use absolute path or executable name"
    );
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .filter(|p| p.is_absolute())
        .map(|p| p.join(command))
        .find(|p| p.is_file())
        .context("Executable not found")
}
pub(super) fn server(name: &str, entry: &Value) -> Result<Value> {
    ensure!(
        valid_name(name) && (entry.get("oauth").is_none() || entry.get("url").is_some()),
        "Invalid or reserved MCP server"
    );
    let (field, mut spec) = if let Some(url) = entry["url"].as_str() {
        ensure!(
            entry.get("command").is_none()
                && entry.get("env").is_none()
                && entry.get("args").is_none(),
            "Mixed transports"
        );
        validate_url(url)?;
        ("headers", json!({"name":name,"type":"http","url":url}))
    } else {
        ensure!(entry.get("headers").is_none(), "Use headers for HTTP");
        let command = resolve_command(required(entry, "command")?)?;
        let args: Vec<String> =
            serde_json::from_value(entry.get("args").cloned().unwrap_or_else(|| json!([])))?;
        let transport = Transport::Stdio {
            command,
            args,
            env: [],
        };
        transport.validate()?;
        ("env", transport.acp(name))
    };
    let mut rows = Vec::new();
    ensure!(
        entry.get("enabled").is_none_or(Value::is_boolean),
        "Invalid server status"
    );
    if let Some(values) = entry.get(field) {
        let pairs = values.as_object().context("Invalid server variables")?;
        for (key, value) in pairs {
            let value = value.as_str().context("Invalid value")?;
            if field == "headers" {
                reqwest::header::HeaderName::from_bytes(key.as_bytes())?;
                reqwest::header::HeaderValue::from_str(value)?;
            } else {
                ensure!(
                    super::super::environment::valid(key, value),
                    "Invalid environment variable"
                )
            }
            rows.push(json!({"name":key,"value":value}));
        }
    }
    spec[field] = json!(rows);
    Ok(spec)
}
fn redact(entries: &mut Value) {
    if let Some(servers) = entries.as_object_mut() {
        for entry in servers.values_mut() {
            if entry["oauth"].get("clientSecret").is_some() {
                entry["oauth"]["clientSecret"] = json!({"stored":true});
            }
            for field in ["env", "headers"] {
                if let Some(values) = entry.get_mut(field).and_then(Value::as_object_mut) {
                    for v in values.values_mut() {
                        *v = json!({"stored":true});
                    }
                }
            }
        }
    }
}
pub(crate) fn configure(
    app: &App,
    input: &Value,
    write: bool,
    caller_project: &str,
    references: &Mutex<HashMap<String, String>>,
) -> Result<Value> {
    let project = input["projectId"].as_str();
    let mut state = state(app);
    let mut next = state.raw.clone();
    let group = group_mut(&mut next, project);
    let mut references = references.lock().unwrap_or_else(|e| e.into_inner());
    let mut used = std::collections::HashSet::<String>::new();
    if group.is_null() {
        *group = json!({})
    }
    let mut result = if write {
        let name = required(input, "name")?;
        ensure!(valid_name(name), "Reserved name");
        let mut entry = input["server"].clone();
        if entry.is_null() {
            group
                .as_object_mut()
                .context("Invalid settings")?
                .remove(name);
        } else {
            let fields = entry.as_object().context("Missing server")?;
            ensure!(
                fields.keys().all(|k| matches!(
                    k.as_str(),
                    "command" | "args" | "url" | "env" | "headers" | "enabled" | "oauth"
                )),
                "Invalid transport fields"
            );
            if !(project.is_some() && fields.len() == 1 && entry["enabled"].is_boolean()) {
                let candidate = entry.clone();
                if let Some(oauth) = entry.get("oauth") {
                    required(oauth, "clientId")?;
                    ensure!(
                        oauth.as_object().is_some_and(|o| o.keys().all(|k| matches!(
                            k.as_str(),
                            "clientId" | "clientSecret" | "issuer" | "tokenEndpoint"
                        ))),
                        "Unexpected client field"
                    );
                }
                for field in ["env", "headers", "oauth"] {
                    if let Some(values) = entry.get_mut(field).and_then(Value::as_object_mut) {
                        for (k, v) in values {
                            if field == "oauth" && k != "clientSecret" {
                                continue;
                            }
                            if v["stored"] == true {
                                *v = json!(preserve(&group[name], &candidate, field, k)?);
                            } else if let Some(id) = v["secretRef"].as_str() {
                                ensure!(
                                    project == Some(caller_project) && used.insert(id.to_string()),
                                    "Expected a single project save"
                                );
                                let secret =
                                    references.get(id).context("Unknown or consumed secret")?;
                                let prefix = v["prefix"].as_str().unwrap_or("");
                                *v = json!(format!("{prefix}{secret}"));
                            }
                        }
                    }
                }
                server(name, &entry)?;
            }
            group[name] = entry;
        }
        let result = group.clone();
        state.replace(next)?;
        for id in used {
            references.remove(&id);
        }
        result
    } else {
        group.clone()
    };
    drop(state);
    drop(references);
    if write {
        app.settings.notify();
    }
    redact(&mut result);
    if let Some(provider) = app.providers.first()
        && let Some(entries) = provider.mcp.entries(project)
    {
        for (name, entry) in entries {
            if result.get(name).is_none() {
                let mut summary = json!({"enabled":entry.enabled.unwrap_or(true)});
                match &entry.transport {
                    Some(Transport::Stdio { command, .. }) => summary["command"] = json!(command),
                    Some(Transport::Http { url, .. }) => summary["url"] = json!(url),
                    None => {}
                }
                result[name] = summary;
            }
        }
    }
    Ok(json!({"servers":result}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_mcp_credentials_stay_with_the_original_project_and_target() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut managed = Managed::load(dir.path())?;
        let mut patch = json!({"projectSettingsOverrides":{"app":{"mcpServers":{
            "demo":{"enabled":true,"transport":{"type":"http","url":"https://example.invalid/mcp","oauth":{
                "clientId":"demo","clientSecret":{"sensitive":true,"value":"private-value"}
            }}}
        }}}});
        let next = managed.update(&mut patch)?;
        managed.replace(next)?;
        #[cfg(target_os = "macos")]
        {
            let file = dir.path().join("agent-servers.json");
            assert!(!std::fs::read_to_string(&file)?.contains("private-value"));
            let other = dir.path().join("other.json");
            std::fs::copy(&file, &other)?;
            assert!(vault::read(&other, Value::Null).is_err());
        }
        let managed = Managed::load(dir.path())?;
        assert!(managed.scoped(None, "demo").is_none());
        assert!(managed.scoped(Some("app"), "demo").is_some());
        let mut public = json!({});
        managed.expose(&mut public);
        assert!(!public.to_string().contains("private-value"));
        assert_eq!(managed.update(&mut public.clone())?, managed.raw);
        let project = &public["projectSettingsOverrides"]["app"];
        let mut other = json!({"projectSettingsOverrides":{"other":project}});
        assert!(managed.update(&mut other).is_err());
        let mut changed = public.clone();
        changed["projectSettingsOverrides"]["app"]["mcpServers"]["demo"]["transport"]["url"] =
            json!("https://other.invalid/mcp");
        assert!(managed.update(&mut changed).is_err());
        public["projectSettingsOverrides"]["app"]["mcpServers"]["demo"]["transport"]["oauth"]["clientId"] =
            json!("other");
        assert!(managed.update(&mut public).is_err());
        Ok(())
    }
}
