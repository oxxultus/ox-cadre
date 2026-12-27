//! Startup transports and per-environment or project entries share provider session discovery.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use std::{collections::BTreeMap, io::Read};

type Servers = BTreeMap<String, Entry>;

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Config {
    #[serde(default)]
    mcp_servers: Servers,
    #[serde(skip)]
    file: PathBuf,
    #[serde(default)]
    project_settings_overrides: BTreeMap<String, Project>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Project {
    mcp_servers: Servers,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    enabled: Option<bool>,
    transport: Option<Transport>,
    icon: Option<String>,
    #[serde(default, rename = "allowImport")]
    allow_import: bool,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
enum Transport {
    Stdio {
        command: PathBuf,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: [(); 0],
    },
    Http {
        url: String,
        oauth: Option<Box<gateway::OAuth>>,
        #[serde(default)]
        headers: [(); 0],
    },
}

pub(crate) fn valid_name(name: &str) -> bool {
    name.len() <= 48
        && !matches!(
            name,
            "cadre" | "t3-code" | "t3-code-direct" | "t3_code" | "t3_code_direct" | "t3code"
        )
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'-' | b'_'))
}

pub(crate) fn validate_overrides(value: &Value) -> Result<()> {
    let fields = value.as_object().context("Expected tool overrides")?;
    ensure!(
        fields.keys().all(|k| k == "mcpServers" || k == "skills")
            && fields
                .get("skills")
                .is_none_or(crate::settings::skill_switches),
        "Invalid tool switches"
    );
    if let Some(servers) = fields.get("mcpServers") {
        let servers = servers.as_object().context("Expected MCP switches")?;
        ensure!(
            servers.len() <= 128 && servers.iter().all(|(k, v)| valid_name(k) && v.is_boolean()),
            "Invalid MCP switches"
        );
    }
    Ok(())
}

pub(crate) mod chat;
pub(crate) mod connectors;
mod gateway;
pub(super) use gateway::Routes;
pub(crate) fn validate_url(url: &str) -> Result<()> {
    let url = url::Url::parse(url)?;
    ensure!(
        url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && (url.scheme() == "https"
                || url.scheme() == "http"
                    && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))),
        "Expected an HTTPS or loopback MCP endpoint without credentials or query"
    );
    Ok(())
}
impl Transport {
    fn validate(&self) -> Result<()> {
        match self {
            Self::Stdio { command, args, .. } => {
                ensure!(
                    command.is_absolute()
                        && command.is_file()
                        && args.iter().all(|arg| !arg.contains('\0')),
                    "Invalid MCP executable or arguments"
                );
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    ensure!(
                        command.metadata()?.permissions().mode() & 0o111 != 0,
                        "MCP command is not executable"
                    );
                }
            }
            Self::Http { url, oauth, .. } => {
                validate_url(url)?;
                if let Some(oauth) = oauth {
                    oauth.validate()?;
                }
            }
        }
        Ok(())
    }

    fn summary(&self) -> &str {
        match self {
            Self::Stdio { command, .. } => command
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("stdio"),
            Self::Http { .. } => "HTTP",
        }
    }

    fn acp(&self, name: &str) -> Value {
        match self {
            Self::Stdio { command, args, env } => {
                json!({"name":name,"command":command,"args":args,"env":env})
            }
            Self::Http { url, headers, .. } => {
                json!({"name":name,"type":"http","url":url,"headers":headers})
            }
        }
    }
}

struct Server<'a> {
    name: &'a str,
    transport: &'a Transport,
    project: bool,
    default: bool,
    enabled: bool,
}

impl Config {
    fn entries(&self, project: Option<&str>) -> Option<&Servers> {
        match project {
            Some(id) => Some(&self.project_settings_overrides.get(id)?.mcp_servers),
            None => Some(&self.mcp_servers),
        }
    }
    pub(super) fn load(path: Option<PathBuf>) -> Result<Self> {
        let Some(path) = path else {
            return Ok(Self::default());
        };
        ensure!(
            path.is_absolute() && path.is_file(),
            "Expected absolute MCP config path"
        );
        let mut bytes = Vec::new();
        std::fs::File::open(&path)?
            .take(256 * 1024 + 1)
            .read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= 256 * 1024, "MCP config too large");
        let mut config: Self = serde_json::from_slice(&bytes)
            .map_err(|_| anyhow::anyhow!("Invalid or unsupported MCP configuration"))?;
        ensure!(
            config.mcp_servers.values().all(|e| e.transport.is_some()),
            "Missing environment MCP transport"
        );
        for servers in std::iter::once(&config.mcp_servers).chain(
            config
                .project_settings_overrides
                .values()
                .map(|p| &p.mcp_servers),
        ) {
            ensure!(servers.len() <= 64, "Too many MCP servers");
            for (name, entry) in servers {
                ensure!(valid_name(name), "Invalid or reserved MCP name");
                if let Some(icon) = &entry.icon {
                    let encoded = icon
                        .strip_prefix("data:image/png;base64,")
                        .context("Expected a PNG icon")?;
                    ensure!(encoded.len() <= 16 * 1024, "MCP icon is too large");
                    let bytes = STANDARD.decode(encoded)?;
                    ensure!(
                        bytes.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR")
                            && bytes.len() >= 24
                            && bytes[16..24].chunks_exact(4).all(|v| v
                                .try_into()
                                .map(u32::from_be_bytes)
                                .is_ok_and(|n| (1..=512).contains(&n))),
                        "Invalid MCP icon"
                    );
                }
                if let Some(transport) = &entry.transport {
                    transport.validate()?;
                }
            }
        }
        config.file = path;
        Ok(config)
    }

    fn resolve<'a>(&'a self, project: &str, switches: &Value) -> Vec<Server<'a>> {
        let mut servers = BTreeMap::new();
        let local = self
            .project_settings_overrides
            .get(project)
            .filter(|_| !project.is_empty());
        for (is_project, entries) in
            std::iter::once((false, &self.mcp_servers)).chain(local.map(|p| (true, &p.mcp_servers)))
        {
            for (name, entry) in entries {
                let default = entry.enabled.unwrap_or(true);
                let enabled = switches[name].as_bool().unwrap_or(default);
                if let Some(transport) = &entry.transport {
                    servers.insert(
                        name,
                        Server {
                            name,
                            transport,
                            project: is_project,
                            default,
                            enabled,
                        },
                    );
                } else if let Some(existing) = servers.get_mut(name) {
                    existing.default = default;
                    existing.enabled = enabled;
                }
            }
        }
        servers.into_values().collect()
    }

    pub(super) fn binding(&self, project: &str, digest: &mut Sha256) -> Result<()> {
        for server in self.resolve(project, &Value::Null) {
            if let Transport::Http {
                oauth: Some(oauth), ..
            } = server.transport
            {
                digest.update(serde_json::to_vec(oauth)?);
            }
            digest.update(serde_json::to_vec(&(
                server.default,
                server.transport.acp(server.name),
            ))?);
        }
        Ok(())
    }

    pub(super) fn plan<'a>(
        &'a self,
        snapshot: managed::Snapshot,
        job: &Job,
        extensions: Vec<Value>,
    ) -> Result<Plan<'a>> {
        let mut switches = job.switches["mcpServers"].clone();
        for (name, entry) in snapshot.entries.as_object().context("Server map")? {
            if entry.get("url").is_none()
                && entry.get("command").is_none()
                && switches.get(name).is_none()
            {
                switches[name] = json!(entry["enabled"] != false);
            }
        }
        let mut plan = Plan {
            revision: snapshot.revision,
            entries: BTreeMap::new(),
        };
        for s in self
            .resolve(&job.project, &switches)
            .into_iter()
            .filter(|s| s.enabled)
        {
            if let Transport::Http {
                url,
                oauth: Some(oauth),
                ..
            } = s.transport
            {
                plan.entries
                    .insert(s.name.into(), Target::Startup(url, oauth));
            } else {
                plan.entries
                    .insert(s.name.into(), Target::Direct(s.transport.acp(s.name)));
            }
        }
        for (name, entry) in snapshot.entries.as_object().unwrap() {
            if entry.get("url").is_none() && entry.get("command").is_none() {
                continue;
            }
            plan.entries.remove(name);
            if snapshot.excluded.contains(name)
                || !switches[name]
                    .as_bool()
                    .unwrap_or(entry["enabled"] != false)
            {
                continue;
            }
            let value = managed::server(name, entry)?;
            let target = match snapshot.clients.get(name) {
                Some(client) => {
                    Target::Managed(value, client.clone(), entry.get("oauth").is_some())
                }
                None => Target::Direct(value),
            };
            plan.entries.insert(name.clone(), target);
        }
        if let Some(tools) = job.switches["agentTools"].as_array() {
            plan.entries
                .retain(|name, _| tools.contains(&json!(format!("mcp:{name}"))));
        }
        for spec in extensions {
            let name = required(&spec, "name")?;
            ensure!(
                !plan.entries.contains_key(name)
                    && !snapshot.entries.as_object().unwrap().contains_key(name),
                "Conflicting MCP server name"
            );
            plan.entries
                .insert(name.into(), Target::Direct(managed::server(name, &spec)?));
        }
        Ok(plan)
    }
}
enum Target<'a> {
    Direct(Value),
    Startup(&'a str, &'a gateway::OAuth),
    Managed(Value, Arc<gateway::OAuth>, bool),
}
impl Target<'_> {
    fn gateway(&self) -> Option<(&str, &gateway::OAuth)> {
        match self {
            Self::Startup(url, oauth) => Some((url, oauth)),
            Self::Managed(server, oauth, _) => Some((server["url"].as_str()?, oauth)),
            _ => None,
        }
    }
}
pub(super) struct Plan<'a> {
    pub revision: u64,
    entries: BTreeMap<String, Target<'a>>,
}
impl Plan<'_> {
    pub(super) fn pending(&self) -> Vec<String> {
        self.entries
            .iter()
            .filter(|(_, target)| {
                !matches!(target, Target::Managed(_, _, false))
                    && target
                        .gateway()
                        .is_some_and(|(_, oauth)| oauth.grant_id().is_none())
            })
            .map(|(name, _)| name.clone())
            .collect()
    }
    pub(super) async fn session(&self) -> Result<(Vec<Value>, Routes)> {
        let mut routes = Routes::new();
        let mut servers = Vec::new();
        for (name, target) in &self.entries {
            if let Some((url, oauth)) = target.gateway()
                && let Some(server) = routes.add(name, url, oauth).await?
            {
                servers.push(server);
            } else if let Target::Direct(server) | Target::Managed(server, _, false) = target {
                servers.push(server.clone());
            }
        }
        Ok((servers, routes))
    }
}

pub(crate) fn list(app: &App, input: &Value) -> Result<Value> {
    let thread = if input.get("threadId").is_some() {
        detail::thread(&*app.store.connection()?, required(input, "threadId")?)?
    } else {
        Value::Null
    };
    let project = if !thread.is_null() {
        required(&thread, "projectId")?
    } else if input.get("projectId").is_some() {
        required(input, "projectId")?
    } else {
        ""
    };
    let mut servers = Vec::new();
    let provider = if thread.is_null() {
        app.providers.first()
    } else {
        super::find(app, required(&thread, "providerInstanceId")?)
    };
    if let Some(provider) = &provider {
        for server in provider
            .mcp
            .resolve(project, &thread["toolOverrides"]["mcpServers"])
        {
            servers.push(json!({"name":server.name,"summary":server.transport.summary(),
                "definedBy":if server.project {"project"}else{"settings"},"settingsEnabled":server.default,"enabled":server.enabled}));
        }
    }
    let (configured, _) = sharing::resolve(
        app,
        project,
        provider.as_ref().map_or("", |p| p.instance.as_str()),
    );
    servers.retain(|s| {
        !configured
            .excluded
            .contains(s["name"].as_str().unwrap_or_default())
    });
    for (name, entry) in configured.entries.as_object().context("Invalid MCP map")? {
        if configured.excluded.contains(name) {
            continue;
        }
        let default = entry["enabled"].as_bool().unwrap_or(true);
        let enabled = thread["toolOverrides"]["mcpServers"][name]
            .as_bool()
            .unwrap_or(default);
        if let Some(row) = servers.iter_mut().find(|s| s["name"] == *name) {
            row["enabled"] = json!(enabled);
            row["settingsEnabled"] = json!(default);
        } else if entry.get("url").is_some() || entry.get("command").is_some() {
            let summary = entry["command"]
                .as_str()
                .and_then(|s| Path::new(s).file_name()?.to_str())
                .unwrap_or("HTTP");
            servers.push(json!({"name":name,"summary":summary,"definedBy":"settings","settingsEnabled":default,"enabled":enabled}));
        }
    }
    let mut skills = BTreeMap::<String, Value>::new();
    if !project.is_empty() && (thread.is_null() || provider.is_some()) {
        let (defaults, effective) = app
            .settings
            .skills(project, &thread["toolOverrides"]["skills"]);
        for agent in app
            .providers
            .iter()
            .filter(|agent| thread.is_null() || thread["providerInstanceId"] == agent.instance)
        {
            let (extra, plugin_servers) = app.extensions.tools(project, &agent.instance)?;
            for spec in plugin_servers {
                let name = required(&spec, "name")?;
                if !servers.iter().any(|s| s["name"] == name) {
                    servers.push(json!({"name":name,"summary":spec["url"].as_str().or_else(||spec["command"].as_str()).unwrap_or("Cadre"),"definedBy":"project","settingsEnabled":true,"enabled":thread["toolOverrides"]["mcpServers"][name]!=false}));
                }
            }
            for skill in extra.iter().filter(|skill| skill["enabled"] == true) {
                let name = required(skill, "name")?;
                let key = name.to_lowercase();
                let row = skills.entry(key.clone()).or_insert_with(|| {
                        let mut row = json!({"name":name,"providers":[], "settingsEnabled":!defaults.contains_key(&key),"enabled":!effective.contains_key(&key)});
                        if let Some(description) = skill.get("description") {
                            row["description"] = description.clone();
                        }
                        row
                    });
                let providers = row["providers"].as_array_mut().unwrap();
                if providers.last().is_none_or(|id| *id != agent.instance) {
                    providers.push(json!(agent.instance));
                }
            }
        }
    }
    Ok(json!({"mcpServers":servers,"skills":skills.into_values().collect::<Vec<_>>() }))
}

pub(crate) use gateway::call;
pub(crate) fn catalog(app: &App, input: &Value, icons_only: bool) -> Value {
    let project = input.get("projectId").and_then(Value::as_str);
    let mut values = BTreeMap::new();
    let mut icons = BTreeMap::new();
    let mut enabled = false;
    let mut budget = 256 * 1024;
    for provider in app.providers.iter() {
        let Some(entries) = provider.mcp.entries(project) else {
            continue;
        };
        for (name, entry) in entries {
            if values.contains_key(name) {
                continue;
            }
            let Some(transport) = entry.transport.as_ref() else {
                continue;
            };
            let local = matches!(transport, Transport::Stdio { .. });
            let disabled = entry.enabled == Some(false);
            let mut row = json!({"name":name,"summary":transport.summary(),
                "signIn":if local{"no-sign-in"}else{"unreachable"},
                "unavailable":if disabled {"turned-off"}else if local {"runs-locally"}else{"labs-off"}});
            if let Transport::Http {
                oauth: Some(oauth), ..
            } = transport
            {
                enabled = true;
                row["signIn"] = json!(if oauth.grant_id().is_some() {
                    "signed-in"
                } else {
                    "signed-out"
                });
                if !disabled {
                    row.as_object_mut().unwrap().remove("unavailable");
                }
            }
            if let Some(icon) = &entry.icon
                && icon.len() <= budget
            {
                budget -= icon.len();
                icons.insert(name.clone(), icon.clone());
                row["icon"] = json!(icon);
            }
            values.insert(name.clone(), row);
        }
    }
    let state = managed::state(app);
    enabled |= state.raw["mcpGatewayEnabled"] == true;
    let entries = match project {
        Some(id) => &state.raw["projects"][id],
        None => &state.raw["environment"],
    };
    for (name, entry) in entries.as_object().into_iter().flatten() {
        if !entry["url"].is_string() && !entry["command"].is_string() {
            continue;
        }
        let local = entry.get("command").is_some();
        let mut row =
            json!({"name":name,"summary":if local{"stdio"}else{"HTTP"},"signIn":"no-sign-in"});
        if let Some((_, oauth, _)) = state.scoped(project, name) {
            enabled = true;
            row["signIn"] = json!(if oauth.grant_id().is_some() {
                "signed-in"
            } else {
                "signed-out"
            });
        } else if local {
            row["unavailable"] = json!("runs-locally");
        }
        if entry["enabled"] == false {
            row["unavailable"] = json!("turned-off");
        }
        values.insert(name.clone(), row);
        icons.remove(name);
    }
    if icons_only {
        return json!({"icons":icons});
    }
    let mut result = json!({"enabled":enabled,"servers":values.into_values().collect::<Vec<_>>()});
    if let Some(id) = project {
        result["projectId"] = json!(id);
    }
    result
}

mod discovery;
pub(crate) mod sharing;

pub(crate) fn importable(app: &App, read_local: bool) -> Value {
    let mut rows = BTreeMap::<(String, String), Value>::new();
    for provider in app.providers.iter() {
        let config = &provider.mcp;
        for (project, entries) in std::iter::once((None, &config.mcp_servers)).chain(
            config
                .project_settings_overrides
                .iter()
                .map(|(id, p)| (Some(id), &p.mcp_servers)),
        ) {
            for (name, entry) in entries {
                // Command arguments and URL paths can contain credentials. Export only explicit opt-ins.
                if !entry.allow_import {
                    continue;
                }
                let Some(transport) = &entry.transport else {
                    continue;
                };
                let transport = match transport {
                    Transport::Stdio { command, args, .. } => {
                        json!({"type":"stdio","command":command,"args":args,"env":[]})
                    }
                    Transport::Http { url, .. } => json!({"type":"http","url":url,"headers":[]}),
                };
                let mut source = json!({"agent":provider.instance,"driver":provider.driver.name(),"file":config.file,"disabled":entry.enabled==Some(false)});
                if let Some(id) = project {
                    source["project"] = json!(id);
                }
                discovery::append(
                    &mut rows,
                    name,
                    json!({"transport":transport,"valuesToEnter":[],"dropped":[]}),
                    source,
                );
            }
        }
    }
    if read_local {
        discovery::local(&mut rows);
    }
    json!({"servers":rows.into_values().collect::<Vec<_>>()})
}

mod managed;
#[cfg(target_os = "macos")]
mod vault;
#[cfg(not(target_os = "macos"))]
use crate::settings as vault;
use managed::managed;
pub(crate) use managed::{Managed, configure};
