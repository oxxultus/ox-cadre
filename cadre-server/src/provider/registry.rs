pub(super) mod install;
mod updates;
use super::*;
use crate::{auth, net};
pub(super) use install::prepared;
use std::collections::BTreeMap;
pub(crate) use updates::check_updates;

const INDEX: &str = "https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json";
const MB: usize = 1024 * 1024;

pub(crate) struct Registry {
    root: PathBuf,
    index: tokio::sync::Mutex<Option<(Instant, Vec<Agent>)>>,
    pub(crate) installs: tokio::sync::Mutex<()>,
}

#[derive(Clone)]
struct Agent {
    summary: Value,
    package: Value,
}

pub(super) fn supported(id: &str) -> bool {
    matches!(id, "codex-acp" | "antigravity-acp" | "claude-acp")
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
        && id.as_bytes()[0].is_ascii_alphanumeric()
}

fn valid_url(value: &Value) -> bool {
    value.as_str().is_some_and(|s| {
        s.len() <= 2048
            && url::Url::parse(s).is_ok_and(|u| {
                u.scheme() == "https" && u.username().is_empty() && u.password().is_none()
            })
    })
}

fn decode(row: &Value, target: &str) -> Option<Agent> {
    let id = row["id"].as_str()?;
    if !supported(id) {
        return None;
    }
    for (key, max) in [("name", 160), ("version", 128), ("description", 1024)] {
        let value = row[key].as_str()?;
        if value.encode_utf16().count() > max
            || (key != "description" && (value.trim() != value || value.is_empty()))
        {
            return None;
        }
    }
    let authors = row.get("authors").cloned().unwrap_or_else(|| json!([]));
    if authors.as_array()?.len() > 16
        || authors
            .as_array()?
            .iter()
            .any(|a| a.as_str().is_none_or(|s| s.len() > 256))
        || !["website", "repository", "icon"]
            .iter()
            .all(|k| row[*k].is_null() || valid_url(&row[*k]))
        || !row["license"].is_null() && row["license"].as_str().is_none_or(|s| s.len() > 128)
    {
        return None;
    }
    let packages = &row["distribution"];
    let binary = &packages["binary"][target];
    let (kind, package) = if valid_url(&binary["archive"]) && binary["cmd"].is_string() {
        ("binary", binary)
    } else if packages["npx"]["package"].is_string() {
        ("npx", &packages["npx"])
    } else if packages["uvx"]["package"].is_string() {
        ("uvx", &packages["uvx"])
    } else {
        return None;
    };
    let hash = package.get("sha256");
    if hash.is_some_and(|v| {
        v.as_str()
            .is_none_or(|s| s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()))
    }) {
        return None;
    }
    let summary = json!({"id":id,"name":row["name"],"version":row["version"],"description":row["description"],
        "authors":authors,"license":row["license"],"website":row["website"],"repository":row["repository"],"icon":row["icon"],
        "distribution":kind,"integrity":if kind=="binary"&&hash.is_some(){"sha256"}else{"registry"}});
    Some(Agent {
        summary,
        package: package.clone(),
    })
}

fn rank(agent: &Value, query: &str) -> Option<u8> {
    if query.is_empty() {
        return Some(100);
    }
    let id = agent["id"].as_str()?.to_lowercase();
    let name = agent["name"].as_str()?.to_lowercase();
    if id == query || name == query {
        return Some(0);
    }
    if id.starts_with(query) || name.starts_with(query) {
        return Some(10);
    }
    let identity = format!("{id} {name}");
    let authors = agent["authors"]
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let terms = || query.split_whitespace();
    if terms().all(|t| {
        identity
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|s| s.starts_with(t))
    }) {
        return Some(20);
    }
    if terms().all(|t| identity.contains(t)) {
        return Some(30);
    }
    if terms().all(|t| authors.contains(t)) {
        return Some(40);
    }
    let all = format!(
        "{identity} {authors} {}",
        agent["description"].as_str()?.to_lowercase()
    );
    terms().all(|t| all.contains(t)).then_some(50)
}

impl Registry {
    pub(crate) fn new(dir: &Path) -> Self {
        Self {
            root: dir.join("acp-registry"),
            index: Default::default(),
            installs: Default::default(),
        }
    }

    async fn load(&self, refresh: bool) -> Result<Vec<Agent>> {
        let mut cached = self.index.lock().await;
        if !refresh
            && let Some((at, rows)) = &*cached
            && at.elapsed() < Duration::from_secs(3600)
        {
            return Ok(rows.clone());
        }
        let index = net::json(net::client()?.get(INDEX), MB).await?;
        let rows = index["agents"]
            .as_array()
            .filter(|rows| rows.len() <= 512)
            .context("Invalid registry data")?;
        let os = match std::env::consts::OS {
            "macos" => "darwin",
            other => other,
        };
        let target = format!(
            "{}-{}{}",
            os,
            std::env::consts::ARCH,
            if cfg!(target_env = "musl") {
                "-musl"
            } else {
                ""
            }
        );
        let mut agents = BTreeMap::new();
        for agent in rows.iter().filter_map(|row| decode(row, &target)) {
            let id = required(&agent.summary, "id")?.to_owned();
            ensure!(
                agents.insert(id, agent).is_none(),
                "Duplicate registry entry"
            );
        }
        let entries: Vec<_> = agents.into_values().collect();
        *cached = Some((Instant::now(), entries.clone()));
        Ok(entries)
    }

    async fn search(&self, input: &Value) -> Result<Value> {
        let query = input["query"]
            .as_str()
            .filter(|v| v.encode_utf16().count() <= 120)
            .context("Invalid query")?
            .trim()
            .to_lowercase();
        let limit = input["limit"].as_u64().unwrap_or(20);
        ensure!((1..=512).contains(&limit), "Invalid search limit");
        let mut rows = self
            .load(false)
            .await?
            .into_iter()
            .filter_map(|agent| {
                let item = agent.summary;
                Some((
                    rank(&item, &query)?,
                    item["name"].as_str()?.to_lowercase(),
                    item,
                ))
            })
            .collect::<Vec<_>>();
        rows.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        Ok(
            json!({"agents":rows.into_iter().take(limit as usize).map(|row|row.2).collect::<Vec<_>>()}),
        )
    }
}

pub(crate) fn handles(tag: &str) -> bool {
    matches!(
        tag,
        "server.updateProvider"
            | "server.searchAcpRegistry"
            | "server.prepareAcpRegistryAgent"
            | "server.uninstallAcpRegistryManagedBinary"
    )
}

pub(crate) async fn call(
    app: &App,
    access: auth::Permissions,
    tag: &str,
    input: &Value,
) -> Result<Value, Value> {
    let fail = |reason: &str, message: &str| json!({"_tag":"AcpRegistryOperationError","reason":reason,"message":message});
    let unavailable = || fail("registry_unavailable", "Could not load the ACP registry.");
    let registry = &app.registry;
    if tag == "server.searchAcpRegistry" {
        return registry.search(input).await.map_err(|_| unavailable());
    }
    if !access.providers_manage || !app.providers.managed {
        return Err(
            json!({"_tag":"EnvironmentAuthorizationError","requiredScope":auth::PROVIDERS_MANAGE,"message":"Provider installation is disabled."}),
        );
    }
    if tag == "server.updateProvider" {
        let _lock = registry.installs.lock().await;
        let failure = |reason: &str| json!({"_tag":"ServerProviderUpdateError","provider":input["provider"],"reason":reason});
        if input["provider"] != "acpRegistry"
            || input["instanceId"] == "localGoogle"
                && app
                    .providers
                    .get("localGoogle")
                    .is_some_and(|p| p.local_cli == Some(LocalCli::Antigravity))
        {
            return updates::update_local(app, input).await
                .map_err(|_|failure("Could not update this CLI. Check the installation and stop active sessions before retrying."));
        }
        let records = app.settings.instances();
        let mut targets = records
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(key, row)| {
                row["driver"] == "acpRegistry"
                    && row["config"]["agentId"].as_str().is_some_and(supported)
                    && input
                        .get("instanceId")
                        .is_none_or(|v| v.as_str() == Some(key.as_str()))
            });
        let Some((key, row)) = targets.next() else {
            return Err(failure("Choose an installed registry provider."));
        };
        if targets.next().is_some() {
            return Err(failure("Choose a single provider instance."));
        }
        app.providers
            .get(key)
            .ok_or_else(|| failure("Enable the provider before updating."))?;
        let agent_id = required(&row["config"], "agentId")
            .map_err(|_| failure("Invalid registry identifier."))?;
        let agent = registry
            .load(true)
            .await
            .map_err(|_| failure("Cannot load the ACP registry."))?
            .into_iter()
            .find(|entry| entry.summary["id"] == agent_id)
            .ok_or_else(|| failure("No compatible registry release."))?;
        if input
            .get("targetVersion")
            .is_some_and(|v| v != &agent.summary["version"])
        {
            return Err(failure(
                "The requested version is not the current registry distribution.",
            ));
        }
        let started = setup::now();
        install::update(app,&registry.root,agent_id,&agent,&records).await
            .map_err(|_|failure("Could not replace this runtime. Stop active sessions and check the distribution and installation layout."))?;
        for provider in app
            .providers
            .iter()
            .filter(|p| records[&p.instance]["config"]["agentId"] == agent_id)
        {
            let version =
                required(&agent.summary, "version").map_err(|_| failure("Invalid version."))?;
            updates::publish(&provider, version, version, Some(&started))
                .map_err(|_| failure("Provider state unavailable."))?;
        }
        return Ok(json!({"providers":app.providers.snapshot()}));
    }
    let id = input["agentId"]
        .as_str()
        .filter(|s| valid_id(s))
        .ok_or_else(|| fail("agent_not_found", "Invalid agent identifier."))?;
    if tag != "server.uninstallAcpRegistryManagedBinary" && !supported(id) {
        return Err(fail("agent_not_found", "Unsupported provider."));
    }
    let _lock = registry.installs.lock().await;
    let in_use = app
        .providers
        .iter()
        .any(|agent| agent.command.starts_with(registry.root.join(id)))
        || app.settings.instances().as_object().is_some_and(|map| {
            map.values()
                .any(|v| v["driver"] == "acpRegistry" && v["config"]["agentId"] == id)
        });
    let root = registry.root.clone();
    if tag == "server.uninstallAcpRegistryManagedBinary" {
        if in_use {
            return Err(fail(
                "install_failed",
                "Remove all instances of this agent first.",
            ));
        }
        let key = id.to_owned();
        let removed = tokio::task::spawn_blocking(move || install::remove(&root, &key))
            .await
            .ok()
            .and_then(Result::ok)
            .ok_or_else(|| fail("install_failed", "Cannot remove the managed installation."))?;
        return Ok(json!({"agentId":id,"removed":removed}));
    }
    let agent = registry
        .load(true)
        .await
        .map_err(|_| unavailable())?
        .into_iter()
        .find(|a| a.summary["id"] == id)
        .ok_or_else(|| {
            fail(
                "agent_not_found",
                "No compatible distribution for this agent.",
            )
        })?;
    install::prepare(&root, id, &agent, in_use)
        .await
        .map_err(|code| fail(code, "Could not prepare this registry distribution."))?;
    Ok(
        json!({"agentId":id,"version":agent.summary["version"],"distribution":agent.summary["distribution"],"prepared":true}),
    )
}
