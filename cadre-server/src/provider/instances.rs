//! Startup providers are immutable. Changing a managed provider requires exclusive ownership
//! of its sessions, and a successful atomic preferences write before the catalog is published.
use super::*;
use std::sync::{RwLock as SyncRwLock, atomic::Ordering};

pub(crate) struct Instances {
    pub(crate) managed: bool,
    use_local_codex_login: bool,
    use_local_cli_logins: bool,
    fixed: Vec<Arc<Provider>>,
    added: SyncRwLock<Vec<Arc<Provider>>>,
    catalog: Arc<Mutex<Vec<Value>>>,
    events: broadcast::Sender<Arc<Value>>,
    dir: PathBuf,
    sources: environment::Sources,
}

fn keys(value: &Value, names: &[&str]) -> Result<()> {
    ensure!(
        value
            .as_object()
            .is_some_and(|o| o.keys().all(|k| names.contains(&k.as_str()))),
        "Unsupported provider settings"
    );
    Ok(())
}

pub(super) fn is_agy(path: &Path) -> bool {
    matches!(
        path.file_name().and_then(|s| s.to_str()),
        Some("agy" | "agy.exe")
    )
}

pub(crate) fn supported_instance(record: &Value) -> bool {
    match record["driver"].as_str() {
        Some("codex" | "claudeAgent") => true,
        Some("acpRegistry") => {
            let cfg = &record["config"];
            match cfg["agentId"].as_str().filter(|id| !id.is_empty()) {
                Some(id) => registry::supported(id),
                None => cfg["commandPath"]
                    .as_str()
                    .is_some_and(|s| is_agy(Path::new(s))),
            }
        }
        _ => false,
    }
}

impl Instances {
    pub(super) fn new(
        managed: bool,
        use_local_codex_login: bool,
        use_local_cli_logins: bool,
        dir: &Path,
        entries: Vec<Entry>,
        sources: environment::Sources,
    ) -> Result<Self> {
        let events = sources.0.events.clone();
        let stored = sources.0.instances();
        let catalog = Arc::new(Mutex::new(Vec::new()));
        let mut fixed = Vec::new();
        for entry in entries {
            let agent = entry.build(dir, events.clone(), catalog.clone(), false)?;
            agent.lock()?.setup.publish(&agent);
            fixed.push(Arc::new(agent));
        }
        let instances = Self {
            managed,
            use_local_codex_login,
            use_local_cli_logins,
            dir: dir.into(),
            sources,
            fixed,
            added: Default::default(),
            catalog,
            events,
        };
        if managed {
            let records = stored.as_object().context("Invalid provider map")?;
            let mut entries: Vec<_> = records.iter().collect();
            if use_local_cli_logins {
                // Preserve the existing default when other Mac CLIs are also installed.
                entries.sort_by_key(|(id, _)| id.as_str() != "localCodex");
            }
            for (id, record) in entries {
                if !supported_instance(record) {
                    continue;
                }
                match instances.prepare(id, record) {
                    Ok(Some(agent)) if instances.len() < 16 => {
                        agent.lock()?.setup.publish(&agent);
                        instances.added.write().unwrap().push(Arc::new(agent));
                    }
                    Ok(None) => {}
                    _ => eprintln!(
                        "A saved provider is unavailable. Check the executable and provider settings."
                    ),
                }
            }
        }
        Ok(instances)
    }

    pub(crate) fn install_sources(&self) -> Value {
        let codex = self.managed && installed_codex().is_some();
        let local = self.managed && self.use_local_cli_logins;
        json!({
            "managed":self.managed,
            "existingCodex":codex,
            "localCodex":codex && self.use_local_codex_login,
            "localClaude":local && installed_cli("claude").is_some(),
            "localGoogle":local && installed_cli("agy").is_some(),
        })
    }

    fn prepare(&self, id: &str, record: &Value) -> Result<Option<Provider>> {
        ensure!(
            id.len() <= 64
                && id.starts_with(|c: char| c.is_ascii_alphabetic())
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
                && !self
                    .fixed
                    .iter()
                    .any(|p| p.instance.eq_ignore_ascii_case(id)),
            "Reserved provider ID"
        );
        keys(
            record,
            &[
                "driver",
                "displayName",
                "accentColor",
                "enabled",
                "usageAccess",
                "config",
                "environment",
            ],
        )?;
        for key in ["displayName", "accentColor"] {
            if let Some(value) = record.get(key) {
                ensure!(
                    value
                        .as_str()
                        .is_some_and(|s| !s.trim().is_empty() && s.len() <= 256 && s.trim() == s),
                    "Invalid provider label"
                );
            }
        }
        ensure!(
            record
                .get("usageAccess")
                .is_none_or(|v| v == "allowed" || v == "denied"),
            "Invalid usage access"
        );
        ensure!(
            record.get("enabled").is_none_or(Value::is_boolean),
            "Invalid provider switch"
        );
        ensure!(supported_instance(record), "Unsupported provider");
        let defaults = json!({});
        let config = record.get("config").unwrap_or(&defaults);
        let driver = match required(record, "driver")? {
            "codex" => Driver::Codex,
            "claudeAgent" => Driver::ClaudeAgent,
            "acpRegistry" => Driver::AcpRegistry,
            _ => anyhow::bail!("Unsupported provider driver"),
        };
        let mut environment = environment::parse(record)?;
        environment.sources = Some(self.sources.clone());
        let mut models = Vec::new();
        let mut registry_version = None;
        let (program, args) = match driver {
            Driver::ClaudeAgent => {
                keys(
                    config,
                    &[
                        "enabled",
                        "binaryPath",
                        "homePath",
                        "customModels",
                        "launchArgs",
                        "autoCompactWindow",
                        "idleCompaction",
                    ],
                )?;
                ensure!(
                    config.get("enabled").is_none_or(Value::is_boolean)
                        && config.get("binaryPath").is_none_or(Value::is_string)
                        && ["homePath", "launchArgs", "autoCompactWindow"]
                            .iter()
                            .all(|k| config.get(*k).is_none_or(|v| v == ""))
                        && config.get("idleCompaction").is_none_or(|v| v == "default"),
                    "Invalid Claude configuration"
                );
                let path = config["binaryPath"]
                    .as_str()
                    .filter(|s| !s.is_empty() && *s != "claude")
                    .map(PathBuf::from)
                    .or_else(|| installed_cli("claude"))
                    .context("Claude not installed")?;
                models.push("default".to_owned());
                if let Some(items) = config.get("customModels") {
                    for item in items.as_array().context("Expected Claude models")? {
                        let slug = if let Some(name) = item.as_str() {
                            name
                        } else {
                            required(item, "slug")?
                        };
                        if slug != "default" {
                            models.push(slug.to_owned());
                        }
                    }
                }
                (path, Vec::new())
            }
            Driver::Codex => {
                keys(
                    config,
                    &[
                        "setupMode",
                        "binaryPath",
                        "enabled",
                        "homePath",
                        "shadowHomePath",
                        "launchArgs",
                        "customModels",
                    ],
                )?;
                ensure!(
                    ["homePath", "shadowHomePath", "launchArgs"]
                        .iter()
                        .all(|k| config.get(*k).is_none_or(|v| v == ""))
                        && config
                            .get("customModels")
                            .is_none_or(|v| v.as_array().is_some_and(Vec::is_empty)),
                    "Codex requires an isolated home and default arguments"
                );
                ensure!(
                    config.get("enabled").is_none_or(Value::is_boolean)
                        && config.get("binaryPath").is_none_or(Value::is_string),
                    "Invalid Codex configuration"
                );
                if config["setupMode"] == "managed" {
                    ensure!(
                        config["binaryPath"]
                            .as_str()
                            .is_none_or(|p| p.is_empty() || p == "codex"),
                        "Managed Codex cannot use a custom path"
                    );
                    (super::install::target(&self.dir)?, Vec::new())
                } else {
                    ensure!(
                        config.get("setupMode").is_none_or(|v| v == "existing"),
                        "Install Codex before adding it"
                    );
                    let path = config["binaryPath"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .map(PathBuf::from)
                        .filter(|path| path != Path::new("codex"))
                        .or_else(installed_codex)
                        .context("Codex not installed")?;
                    (path, Vec::new())
                }
            }
            Driver::AcpRegistry => {
                keys(
                    config,
                    &[
                        "source",
                        "agentId",
                        "commandPath",
                        "commandArgs",
                        "distribution",
                        "registryIconUrl",
                        "enabled",
                    ],
                )?;
                ensure!(
                    config
                        .get("source")
                        .is_none_or(|v| v == "local" || v == "registry"),
                    "Invalid ACP source"
                );
                let args: Vec<String> = serde_json::from_value(
                    config
                        .get("commandArgs")
                        .cloned()
                        .unwrap_or_else(|| json!([])),
                )?;
                if let Some(agent) = config["agentId"].as_str().filter(|id| !id.is_empty()) {
                    ensure!(
                        args.is_empty() && config.get("commandPath").is_none_or(|s| s == ""),
                        "Cannot override a registry agent"
                    );
                    let installed = super::registry::prepared(&self.dir, agent)?;
                    registry_version = Some(installed.version);
                    for (name, value) in installed.env {
                        environment.values.entry(name).or_insert(value);
                    }
                    (installed.path, installed.args)
                } else {
                    (PathBuf::from(required(config, "commandPath")?), args)
                }
            }
        };
        if record["enabled"] == false || config["enabled"] == false {
            return Ok(None);
        }
        let mut provider = Entry {
            driver,
            instance_id: id.into(),
            command: program,
            args,
            models,
            auth: driver != Driver::ClaudeAgent,
            chatgpt: driver == Driver::Codex && config["setupMode"] == "managed",
            manage_sessions: driver != Driver::ClaudeAgent,
            allow_workspace_write: false,
            allow_auto_review: false,
            allow_full_access: cfg!(target_os = "macos")
                && driver == Driver::Codex
                && self.sources.0.turn_tools,
            mcp_config: None,
        }
        .build(
            &self.dir,
            self.events.clone(),
            self.catalog.clone(),
            driver == Driver::Codex && config["setupMode"] == "managed",
        )?;
        if driver == Driver::ClaudeAgent {
            // UI custom models supplement discovery. An operator manifest remains an allowlist.
            let custom = std::mem::take(&mut provider.models);
            provider.lock()?.setup.custom_models = custom;
        }
        if driver == Driver::AcpRegistry && config["agentId"] == "antigravity-acp" {
            provider.active_steering = true;
        }
        provider.usage_allowed = record["usageAccess"] != "denied";
        provider.environment = environment;
        if self.use_local_cli_logins
            && let Some(cli) = LocalCli::trusted(&provider, record)
        {
            // The native Claude updater switches this link to the new release.
            if cli == LocalCli::Claude {
                provider.command = installed_cli("claude").context("Claude not installed")?;
            } else if cfg!(target_os = "macos") && self.sources.0.turn_tools {
                provider.runtime_modes = vec!["approval-required", "auto", "full-access"];
            }
            provider.local_cli = Some(cli);
            provider.auth_enabled = true;
            provider.manage_sessions = false;
        }
        // A custom binary, environment or account must never receive the host login.
        provider.use_local_codex_login = self.use_local_codex_login
            && id == "localCodex"
            && driver == Driver::Codex
            && !provider.chatgpt
            && config
                .get("binaryPath")
                .is_none_or(|v| v == "" || v == "codex")
            && record
                .get("environment")
                .is_none_or(|v| v.as_array().is_some_and(Vec::is_empty));
        {
            let mut pool = provider.lock()?;
            pool.setup.registry_version = registry_version;
            // Host credentials are ephemeral. An empty profile only rules out an isolated login.
            if driver == Driver::Codex
                && !provider.chatgpt
                && !provider.use_local_codex_login
                && record
                    .get("environment")
                    .is_none_or(|v| v.as_array().is_some_and(Vec::is_empty))
                && !provider.directory.join("home/auth.json").try_exists()?
                && !provider.directory.join("home/config.toml").try_exists()?
            {
                pool.setup.authenticated = Some(false);
            }
        }
        provider.display_name = record["displayName"].as_str().map(str::to_owned);
        Ok(Some(provider))
    }

    pub(crate) fn update(
        &self,
        stored: &Value,
        mutation: Option<&Value>,
        replacement: Option<Value>,
        save: impl FnOnce(&Value) -> Result<()>,
    ) -> Result<()> {
        ensure!(self.managed, "Provider management is disabled");
        ensure!(
            mutation.is_some() != replacement.is_some(),
            "Expected one provider edit"
        );
        let old = stored.as_object().context("Invalid stored providers")?;
        let mut next = replacement.unwrap_or_else(|| stored.clone());
        let map = next.as_object_mut().context("Invalid provider settings")?;
        if let Some(input) = mutation {
            let id = required(input, "instanceId")?;
            match required(input, "operation")? {
                "remove" => {
                    ensure!(map.remove(id).is_some(), "Unknown provider");
                }
                op @ ("create" | "upsert") => {
                    ensure!(
                        op != "create" || !map.contains_key(id),
                        "Duplicate provider"
                    );
                    let mut record = input["instance"].clone();
                    // Resolve the named Mac account on its host, never through a caller's PATH.
                    if op == "create"
                        && self.use_local_cli_logins
                        && id == "localGoogle"
                        && record["driver"] == "acpRegistry"
                        && record["config"]["commandPath"] == "agy"
                    {
                        ensure!(
                            record["config"]
                                == json!({"source":"local","commandPath":"agy","commandArgs":["acp"]})
                                && record
                                    .get("environment")
                                    .is_none_or(|e| e.as_array().is_some_and(Vec::is_empty)),
                            "Invalid local Antigravity account"
                        );
                        record["config"]["commandPath"] =
                            json!(installed_cli("agy").context("Antigravity not installed")?);
                    }
                    map.insert(id.to_owned(), record);
                }
                _ => anyhow::bail!("Invalid provider operation"),
            }
        }
        // Old clients replace the entire visible map. Keep retired accounts private and inert.
        for (id, record) in old.iter().filter(|(_, record)| !supported_instance(record)) {
            ensure!(
                map.get(id).is_none_or(|next| next == record),
                "Reserved provider ID"
            );
            map.insert(id.clone(), record.clone());
        }
        ensure!(
            map.values().filter(|r| supported_instance(r)).count() + self.fixed.len() <= 16,
            "Too many providers"
        );
        let mut seen = std::collections::HashSet::new();
        let mut prepared = Vec::new();
        for (id, record) in map.iter_mut() {
            environment::restore(record, &stored[id])?;
            ensure!(seen.insert(id.to_ascii_lowercase()), "Ambiguous provider");
            if old.get(id) != Some(record)
                && let Some(agent) = self.prepare(id, record)?
            {
                let descriptor = agent.lock()?.setup.fresh_descriptor(&agent);
                prepared.push((Arc::new(agent), descriptor));
            }
        }
        let changed = |id: &str| old.get(id) != next.get(id);
        let mut added = self
            .added
            .write()
            .map_err(|_| anyhow::anyhow!("Catalog unavailable"))?;
        let retiring: Vec<_> = added
            .iter()
            .filter(|a| changed(&a.instance))
            .cloned()
            .collect();
        // Never wait for a pool under the preferences lock. A dispatcher may need it in reverse order.
        let mut guards = Vec::new();
        for agent in &retiring {
            let lease = agent.sessions.try_write()?;
            let pool = agent
                .pool
                .try_lock()
                .map_err(|_| anyhow::anyhow!("Provider busy"))?;
            ensure!(pool.running.is_empty(), "Provider busy");
            guards.push((lease, pool));
        }
        save(&next)?;
        if prepared.is_empty() && retiring.is_empty() {
            return Ok(());
        }
        for agent in &retiring {
            agent.retired.store(true, Ordering::Release);
        }
        added.retain(|agent| !changed(&agent.instance));
        let mut catalog = self.catalog.lock().unwrap_or_else(|e| e.into_inner());
        catalog.retain(|row| !row["instanceId"].as_str().is_some_and(changed));
        for (agent, descriptor) in prepared {
            added.push(agent);
            catalog.push(descriptor);
        }
        let _ = self.events.send(Arc::new(
            json!({"version":1,"type":"providerStatuses","payload":{"providers":*catalog}}),
        ));
        Ok(())
    }
    pub(crate) fn snapshot(&self) -> Value {
        json!(*self.catalog.lock().unwrap_or_else(|e| e.into_inner()))
    }
    pub(crate) fn iter(&self) -> std::vec::IntoIter<Arc<Provider>> {
        let added = self.added.read().unwrap_or_else(|e| e.into_inner());
        self.fixed
            .iter()
            .chain(added.iter())
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
    }
    pub(crate) fn first(&self) -> Option<Arc<Provider>> {
        self.iter().next()
    }
    pub(crate) fn len(&self) -> usize {
        self.fixed.len() + self.added.read().unwrap_or_else(|e| e.into_inner()).len()
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub(super) fn get(&self, id: &str) -> Option<Arc<Provider>> {
        self.fixed
            .iter()
            .find(|agent| agent.instance == id)
            .cloned()
            .or_else(|| {
                self.added
                    .read()
                    .ok()?
                    .iter()
                    .find(|agent| agent.instance == id)
                    .cloned()
            })
    }
}

#[cfg(all(test, unix))]
#[test]
fn custom_programs_cannot_inherit_mac_logins_or_manage_cli_accounts() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let settings = Arc::new(crate::settings::Settings::open(temp.path(), None, false)?);
    let providers = Instances::new(
        true,
        true,
        true,
        temp.path(),
        vec![],
        environment::Sources(settings, None),
    )?;
    let executable = std::env::current_exe()?;
    let claude = json!({"driver":"claudeAgent","config":{"binaryPath":executable}});
    let path = temp.path().join("agy");
    std::os::unix::fs::symlink(&executable, &path)?;
    let google = json!({"driver":"acpRegistry","config":{
        "source":"local","commandPath":path,"commandArgs":["acp"]
    }});
    for (id, custom) in [("localClaude", claude), ("localGoogle", google)] {
        let instance = providers.prepare(id, &custom)?.expect("installed");
        assert!(instance.local_cli.is_none());
        assert!(!instance.uses_local_login());
    }
    for id in ["antigravity-acp", "claude-acp", "codex-acp"] {
        assert!(supported_instance(
            &json!({"driver":"acpRegistry","config":{"agentId":id}})
        ));
    }
    for retired in [
        json!({"driver":"acpRegistry","config":{"agentId":"kilo"}}),
        json!({"driver":"acpRegistry","config":{"commandPath":"/bin/other"}}),
        json!({"driver":"cursor"}),
    ] {
        assert!(providers.prepare("old", &retired).is_err());
        let stored = json!({"old":retired});
        providers.update(&stored, None, Some(json!({})), |saved| {
            assert_eq!(saved, &stored);
            Ok(())
        })?;
        assert!(providers.is_empty());
    }
    let google_account = json!({
        "operation":"create","instanceId":"localGoogle",
        "instance":{"driver":"acpRegistry","config":{
            "source":"local","commandPath":"agy","commandArgs":["acp"]
        }}
    });
    let mut with_args = google_account.clone();
    with_args["instance"]["config"]["commandArgs"] = json!(["acp", "--extra"]);
    let mut with_env = google_account;
    with_env["instance"]["environment"] = json!([{"name":"EXTRA","value":"1"}]);
    for request in [with_args, with_env] {
        let error = providers
            .update(&json!({}), Some(&request), None, |_| unreachable!())
            .unwrap_err();
        assert_eq!(error.to_string(), "Invalid local Antigravity account");
    }
    Ok(())
}

#[cfg(all(test, unix))]
#[test]
fn local_codex_login_waits_for_the_host_before_reporting_signed_out() -> Result<()> {
    if installed_codex().is_none() {
        return Ok(());
    }
    let temp = tempfile::tempdir()?;
    let settings = Arc::new(crate::settings::Settings::open(temp.path(), None, false)?);
    let providers = Instances::new(
        true,
        true,
        true,
        temp.path(),
        vec![],
        environment::Sources(settings, None),
    )?;
    let config = json!({"driver":"codex","config":{"setupMode":"existing"}});
    let local = providers.prepare("localCodex", &config)?.unwrap();
    let isolated = providers.prepare("otherCodex", &config)?.unwrap();
    let mut pool = local.lock()?;
    let first = pool.setup.descriptor(&local);
    assert_eq!(first["auth"]["status"], "unknown");
    assert_eq!(first["status"], "ready");
    pool.setup.authenticated = Some(true);
    assert_eq!(
        pool.setup.descriptor(&local)["auth"]["status"],
        "authenticated"
    );
    pool.setup.authenticated = Some(false);
    assert_eq!(
        pool.setup.descriptor(&local)["auth"]["status"],
        "unauthenticated"
    );
    assert_eq!(
        isolated.lock()?.setup.descriptor(&isolated)["auth"]["status"],
        "unauthenticated"
    );
    Ok(())
}
