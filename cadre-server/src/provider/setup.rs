//! Provider setup and catalog snapshots. Only the setup feed may carry a sign-in URL.
pub(crate) mod chatgpt;
use super::{Driver, LocalCli, Pool, Provider, Session};
use crate::{App, auth, command::required};
use anyhow::{Context, Result, bail, ensure};
use cadre_provider_core::{AuthMethod, AuthRequired, Consent, Model};
use chrono::{SecondsFormat, Utc};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::Path,
    sync::{Arc, MutexGuard},
    time::Duration,
};
use tokio::{
    sync::{broadcast, mpsc, oneshot},
    time::timeout,
};
use uuid::Uuid;

type Reply = (Value, Option<broadcast::Receiver<Arc<Value>>>);
const LOGIN_SECONDS: i64 = 300;

#[derive(Default)]
pub(super) struct State {
    pub(super) epoch: String,
    models: Vec<Model>,
    pub(super) custom_models: Vec<String>,
    reasoning: std::collections::HashMap<String, Value>,
    fast_tiers: std::collections::HashMap<String, String>,
    methods: Option<Vec<AuthMethod>>,
    native_sessions: Option<Value>,
    configurable_providers: bool,
    commands: Vec<Value>,
    workspace_commands: std::collections::VecDeque<(std::path::PathBuf, Vec<Value>)>,
    workspace_scanned: bool,
    workspace_rescanned_at: Option<String>,
    pub(super) authenticated: Option<bool>,
    pub(super) limits: Option<Value>,
    pub(super) registry_version: Option<String>,
    pub(super) version_advisory: Option<Value>,
    pub(super) update_state: Option<Value>,
    logout: bool,
    local_login: bool,
    checked: String,
    auth: Value,
    owner: Option<Uuid>,
    viewers: std::collections::HashMap<Uuid, broadcast::Sender<Arc<Value>>>,
    cancel: Option<oneshot::Sender<()>>,
    consent: Option<oneshot::Sender<bool>>,
    chatgpt_methods: Option<Vec<Value>>,
    pending: Option<chatgpt::Pending>,
}

pub(super) fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn cached_reasoning(value: &Value, driver: Driver) -> Option<Value> {
    let valid = |v: &Value| {
        v.as_str().is_some_and(|s| {
            !s.trim().is_empty() && s.len() <= 256 && !s.chars().any(char::is_control)
        })
    };
    let choices = value["options"].as_array()?;
    let mut seen = std::collections::HashSet::new();
    if value["type"] != "select"
        || value["role"] != "reasoning"
        || !valid(&value["id"])
        || !valid(&value["label"])
        || choices.len() > 32
        || value.to_string().len() > 8192
        || !choices.iter().all(|v| {
            valid(&v["id"])
                && valid(&v["label"])
                && seen.insert(v["id"].as_str())
                && v["isDefault"] == (v["id"] == value["currentValue"])
        })
        || !seen.contains(&value["currentValue"].as_str())
    {
        return None;
    }
    let mut descriptor = value.clone();
    if driver == Driver::Codex {
        // Older Codex catalogs cached the protocol ID as the display label.
        for choice in descriptor["options"].as_array_mut()? {
            if choice["label"] == choice["id"] {
                choice["label"] =
                    json!(cadre_codex::reasoning_effort_label(choice["id"].as_str()?));
            }
        }
    }
    Some(descriptor)
}

fn private_dir(path: &Path) -> Result<()> {
    if !path.try_exists()? {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(path)?;
        }
        #[cfg(not(unix))]
        fs::create_dir(path)?;
    }
    ensure!(path.symlink_metadata()?.is_dir(), "Invalid ACP directory");
    Ok(())
}

impl State {
    pub(super) fn new(dir: &Path, driver: Driver, auth: bool, models: &[String]) -> Result<Self> {
        private_dir(dir)?;
        private_dir(&dir.join("work"))?;
        let mut state = Self {
            checked: now(),
            ..Self::default()
        };
        if auth || driver == Driver::ClaudeAgent {
            private_dir(&dir.join("home"))?;
            let path = dir.join("epoch");
            if path.try_exists()? {
                ensure!(
                    path.symlink_metadata()?.is_file() && path.metadata()?.len() == 36,
                    "Invalid ACP profile"
                );
                state.epoch = Uuid::parse_str(&fs::read_to_string(path)?)?.to_string();
            } else {
                state.rotate(dir)?;
            }
        }
        if models.is_empty() || driver == Driver::ClaudeAgent {
            let path = dir.join("models.json");
            if path
                .symlink_metadata()
                .is_ok_and(|m| m.is_file() && m.len() <= 1024 * 1024)
                && let Ok(data) = fs::read(path)
                && let Ok(cache) = serde_json::from_slice::<Value>(&data)
                && cache["epoch"] == state.epoch
            {
                state.models = cadre_acp::models(&cache);
                for model in &state.models {
                    if let Some(id @ ("priority" | "fast")) = cache["fastTiers"][&model.id].as_str()
                    {
                        state.fast_tiers.insert(model.id.clone(), id.to_owned());
                    }
                    if let Some(value) = cached_reasoning(&cache["reasoning"][&model.id], driver) {
                        state.reasoning.insert(model.id.clone(), value);
                    }
                }
            }
        }
        Ok(state)
    }

    fn rotate(&mut self, dir: &Path) -> Result<()> {
        // Rotate before the agent may change credentials, including interrupted logins.
        let epoch = Uuid::new_v4().to_string();
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(epoch.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(dir.join("epoch"))?;
        self.commands.clear();
        self.workspace_commands.clear();
        self.workspace_scanned = false;
        self.epoch = epoch;
        self.authenticated = None;
        self.local_login = false;
        self.limits = None;
        self.reasoning.clear();
        self.fast_tiers.clear();
        self.models.clear();
        Ok(())
    }

    fn observe_reasoning(&mut self, session: &Session, requested: &str) -> bool {
        let session = match session {
            Session::Claude(s) => {
                if s.models.is_empty() || self.reasoning == s.reasoning {
                    return false;
                }
                self.reasoning.clone_from(&s.reasoning);
                return true;
            }
            Session::Acp(s) => s,
            Session::Codex(s) => {
                if self.reasoning == s.reasoning && self.fast_tiers == s.fast_tiers {
                    return false;
                }
                self.reasoning.clone_from(&s.reasoning);
                self.fast_tiers.clone_from(&s.fast_tiers);
                return true;
            }
        };
        let model = if requested == "default" {
            session
                .models()
                .iter()
                .find(|m| m.selected)
                .map(|m| m.id.as_str())
                .unwrap_or("default")
        } else {
            requested
        };
        if self.reasoning.get(model) == session.reasoning() {
            return false;
        }
        if let Some(descriptor) = session.reasoning() {
            if self.reasoning.len() >= 32 {
                self.reasoning.clear()
            }
            self.reasoning.insert(model.to_owned(), descriptor.clone());
        } else {
            self.reasoning.remove(model);
        }
        true
    }

    fn catalog(&mut self, provider: &Provider, models: &[Model], reasoning_changed: bool) {
        if !provider.models.is_empty() || (!reasoning_changed && self.models == models) {
            return;
        }
        self.models = models.to_vec();
        if self.local_login {
            return;
        }
        let cache = json!({"epoch":self.epoch, "reasoning":self.reasoning,"fastTiers":self.fast_tiers, "models":{
            "currentModelId":models.iter().find(|m| m.selected).map(|m| &m.id),
            "availableModels":models.iter().map(|m|json!({"modelId":m.id,"name":m.name})).collect::<Vec<_>>()
        }});
        if let Ok(mut file) = tempfile::NamedTempFile::new_in(&provider.directory)
            && serde_json::to_writer(&mut file, &cache).is_ok()
        {
            let _ = file.persist(provider.directory.join("models.json"));
        }
    }

    pub(super) fn allows(&self, explicit: &[String], id: &str) -> bool {
        if !explicit.is_empty() {
            return explicit.iter().any(|model| model == id);
        }
        // Conversations opened before discovery keep their default-model binding.
        id == "default"
            || self.models.iter().any(|model| model.id == id)
            || self.custom_models.iter().any(|m| m == id)
    }

    fn auth_snapshot(&self, provider: &Provider) -> Value {
        let mut value = if self.auth.is_null() {
            json!({"phase":"idle","flowId":null,"authorizationUrl":null,"expiresAt":null,"message":null,"interaction":null})
        } else {
            self.auth.clone()
        };
        value["instanceId"] = json!(provider.instance);
        if let Some(methods) = &self.chatgpt_methods {
            value["credentialOwner"] = json!("t3");
            value["methods"] = json!(methods);
            return value;
        }
        value["credentialOwner"] = json!("provider");
        if let Some(methods) = &self.methods {
            value["methods"] = Value::Array(
                methods
                    .iter()
                    .map(|m| json!({"id":m.id,"name":m.name,"type":"agent","description":null}))
                    .collect(),
            );
        }
        value
    }

    fn for_viewer(&self, mut value: Value, viewer: Uuid) -> Value {
        if self.owner != Some(viewer) {
            for key in ["interaction", "authorizationUrl", "flowId"] {
                value[key] = Value::Null;
            }
        }
        value
    }

    fn broadcast_auth(&mut self, agent: &Provider) -> Value {
        let value = self.auth_snapshot(agent);
        self.viewers.retain(|_, feed| feed.receiver_count() > 0);
        for (viewer, feed) in &self.viewers {
            let _ = feed.send(Arc::new(self.for_viewer(value.clone(), *viewer)));
        }
        value
    }

    fn phase(&mut self, agent: &Provider, phase: &str, interaction: Value) -> Value {
        self.auth["phase"] = json!(phase);
        self.auth["interaction"] = interaction;
        if self.cancel.is_none() {
            self.auth["expiresAt"] = Value::Null;
            self.consent = None;
        }
        self.broadcast_auth(agent)
    }

    pub(super) fn descriptor(&self, agent: &Provider) -> Value {
        let item = |id: &str, name: &str, selected: bool, custom: bool| {
            let mut descriptors: Vec<Value> = self.reasoning.get(id).cloned().into_iter().collect();
            if agent.driver == Driver::Codex
                && let Some(tier) = self.fast_tiers.get(id)
            {
                descriptors.push(json!({"id":"serviceTier","label":"Speed","type":"select","currentValue":"default",
                    "options":[{"id":"default","label":"Standard","isDefault":true},{"id":tier,"label":"Fast","isDefault":false}]}));
            }
            json!({
                "slug":id,"name":name,"isDefault":selected,"isCustom":custom,
                "capabilities":(!descriptors.is_empty()).then(||json!({"optionDescriptors":descriptors})),"supportsTextGeneration":agent.installed(),"supportsAudioInput":false
            })
        };
        let mut models: Vec<_> = if !agent.models.is_empty() {
            agent
                .models
                .iter()
                .enumerate()
                // This allowlist comes from the server. Clients rebuild custom entries from local preferences only.
                .map(|(i, m)| item(m, m, i == 0, false))
                .collect()
        } else if self.models.is_empty() {
            vec![item("default", "default", true, false)]
        } else {
            self.models
                .iter()
                .map(|m| item(&m.id, &m.name, m.selected, false))
                .collect()
        };
        // Chats started before Codex discovery still refer to the CLI's "default" selection.
        if agent.driver == Driver::Codex
            && agent.models.is_empty()
            && !models.iter().any(|m| m["slug"] == "default")
        {
            if let Some(default) = models.iter_mut().find(|m| m["isDefault"] == true) {
                default["aliases"] = json!(["default"]);
            } else {
                models.push(item("default", "default", true, false));
            }
        }
        for id in &self.custom_models {
            if !models.iter().any(|m| m["slug"] == *id) {
                models.push(item(id, id, false, true));
            }
        }
        let auth = match self.authenticated {
            Some(true) => "authenticated",
            Some(false) => "unauthenticated",
            None => "unknown",
        };
        let mut descriptor = json!({"instanceId":agent.instance,"driver":agent.driver.name(),"displayName":agent.display_label(),
            "enabled":true,"installed":true,"version":null,
            "status":if self.authenticated==Some(false) {"warning"} else {"ready"},
            "auth":{"status":auth,"canLogout":agent.auth_enabled && self.logout && self.authenticated != Some(false)},
            "setup":{"canInstall":false,"canAuthenticate":agent.auth_enabled && self.methods.as_ref().is_none_or(|m|!m.is_empty())},
            "checkedAt":self.checked,"models":models,"slashCommands":if agent.driver==Driver::Codex {cadre_codex::slash_commands()} else {json!(self.commands)},"skills":[],
            "supportedRuntimeModes":agent.runtime_modes,"showInteractionModeToggle":agent.supports_interaction("plan"),
            "supportsConversationRollback":false,"supportsTextGeneration":agent.installed()});
        if let Some(at) = &self.workspace_rescanned_at {
            descriptor["workspaceRescannedAt"] = json!(at);
        }
        if let Some(cli) = agent.local_cli {
            descriptor["setup"]["canAuthenticate"] = json!(self.authenticated == Some(false));
            if self.authenticated != Some(true) {
                descriptor["models"] = json!([]);
                descriptor["status"] = json!("warning");
                if self.authenticated == Some(false) {
                    let reason = match cli {
                        LocalCli::Claude => {
                            "Sign in to Claude Code on this Mac (claude auth login)."
                        }
                        LocalCli::Antigravity => "Sign in to Antigravity on this Mac (agy login).",
                    };
                    descriptor["availability"] = json!("unavailable");
                    descriptor["unavailableReason"] = json!(reason);
                    descriptor["message"] = json!(reason);
                }
            } else {
                descriptor["auth"]["label"] = json!(cli.label());
            }
        } else if self.local_login && self.authenticated == Some(true) {
            descriptor["auth"]["label"] = json!("Codex CLI");
        }
        if let Some(limits) = &self.limits {
            descriptor["usageLimits"] = limits.clone();
        }
        if let Some(version) = &self.registry_version {
            descriptor["version"] = json!(version);
        }
        if agent.managed_codex.is_some() {
            descriptor["setup"]["canInstall"] = json!(true);
            if agent.installed() {
                descriptor["version"] = json!(super::install::version());
            } else {
                descriptor["installed"] = json!(false);
                descriptor["status"] = json!("warning");
                descriptor["models"] = json!([]);
                // The setup card waits for this capability before it can initiate installation.
                descriptor["setup"]["canAuthenticate"] = json!(true);
                descriptor["auth"] = json!({"status":"unknown","canLogout":false});
            }
        }
        if let Some(advisory) = &self.version_advisory {
            descriptor["version"] = advisory["currentVersion"].clone();
            descriptor["versionAdvisory"] = advisory.clone();
        }
        if let Some(state) = &self.update_state {
            descriptor["updateState"] = state.clone();
        }
        if let Some(capabilities) = &self.native_sessions {
            descriptor["nativeSessions"] = capabilities.clone();
            descriptor["configurableProviders"] = json!(self.configurable_providers);
        }
        descriptor
    }

    pub(super) fn fresh_descriptor(&mut self, agent: &Provider) -> Value {
        self.checked = now();
        self.descriptor(agent)
    }

    pub(super) fn publish(&mut self, agent: &Provider) {
        let next = self.fresh_descriptor(agent);
        // A providerStatuses event replaces the entire client catalog. Never lock a sibling pool.
        let mut catalog = agent.catalog.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(row) = catalog
            .iter_mut()
            .find(|row| row["instanceId"] == agent.instance)
        {
            *row = next
        } else {
            catalog.push(next)
        }
        if agent.config_events.receiver_count() > 0 {
            let event =
                json!({"version":1,"type":"providerStatuses","payload":{"providers":*catalog}});
            let _ = agent.config_events.send(Arc::new(event));
        }
    }

    fn identify(&mut self, agent: &Provider, session: &Session) {
        if !agent.auth_enabled || agent.chatgpt {
            return;
        }
        if agent.manage_sessions
            && let Session::Acp(client) = session
        {
            self.configurable_providers = client.configurable_providers();
            self.native_sessions = Some(
                json!({"canList":client.can_list(),"canLoad":client.supports_load(),"canDelete":client.can_delete(),"canResume":false}),
            );
        }
        if let Some(cli) = agent.local_cli {
            self.cli_status(agent, cli, true);
            return;
        }
        self.local_login = matches!(session, Session::Codex(s) if s.uses_local_login());
        self.logout = session.can_logout();
        self.set_methods(agent, session.methods());
    }

    fn cli_status(&mut self, agent: &Provider, cli: LocalCli, signed_in: bool) {
        if cli == LocalCli::Antigravity
            && self.cancel.is_none()
            && self.authenticated != Some(signed_in)
            && matches!(
                self.auth["phase"].as_str(),
                Some("failed" | "cancelled" | "succeeded")
            )
        {
            self.auth = Value::Null;
            self.owner = None;
        }
        if !signed_in {
            self.limits = None;
        }
        self.authenticated = Some(signed_in);
        self.local_login = true;
        self.logout = false;
        self.set_methods(agent, if signed_in { vec![] } else { cli.methods() });
    }

    fn set_methods(&mut self, agent: &Provider, methods: Vec<AuthMethod>) {
        if self.methods.as_ref() != Some(&methods) {
            self.methods = Some(methods);
            self.broadcast_auth(agent);
        }
    }
}

impl Provider {
    pub(crate) fn invalidate_workspace_skills(&self) {
        let Ok(mut pool) = self.lock() else { return };
        // One notification covers a batch until a client fetches a workspace again.
        if std::mem::take(&mut pool.setup.workspace_scanned) {
            pool.setup.workspace_rescanned_at = Some(now());
            pool.setup.publish(self);
        }
    }

    pub(super) fn lock(&self) -> Result<MutexGuard<'_, Pool>> {
        let pool = self
            .pool
            .lock()
            .map_err(|_| anyhow::anyhow!("Provider unavailable"))?;
        ensure!(
            !self.retired.load(std::sync::atomic::Ordering::Acquire),
            "Provider removed"
        );
        Ok(pool)
    }

    pub(super) fn remember_commands(&self, cwd: &Path, session: &Session) -> Result<()> {
        let Some(commands) = session.commands() else {
            return Ok(());
        };
        let mut pool = self.lock()?;
        let state = &mut pool.setup;
        let previous = state
            .workspace_commands
            .iter()
            .find(|(path, _)| path == cwd)
            .map_or(&state.commands, |(_, items)| items);
        let changed = previous != &commands;
        state.workspace_commands.retain(|(path, _)| path != cwd);
        state
            .workspace_commands
            .push_front((cwd.to_owned(), commands));
        state.workspace_commands.truncate(8);
        if changed {
            state.workspace_rescanned_at = Some(now());
            state.publish(self);
        }
        Ok(())
    }

    pub(super) fn observe(
        &self,
        session: &Session,
        opened: &Result<()>,
        refresh: bool,
        model: &str,
    ) -> Result<()> {
        let mut pool = self.lock()?;
        let state = &mut pool.setup;
        let changed = opened.is_ok() && state.observe_reasoning(session, model);
        if !refresh
            && !changed
            && (!self.auth_enabled || state.methods.is_some())
            && state.authenticated != Some(false)
            && (self.driver != Driver::Codex || state.authenticated == Some(true))
            && (session.models().is_empty() || !state.models.is_empty() || !self.models.is_empty())
            && opened.is_ok()
        {
            return Ok(());
        }
        if let Some(cli) = self.local_cli {
            if opened.is_ok() {
                state.cli_status(self, cli, true);
            } else if opened.as_ref().is_err_and(|e| e.is::<AuthRequired>()) {
                state.cli_status(self, cli, false);
            }
        } else {
            state.identify(self, session);
        }
        if opened.as_ref().is_err_and(|e| e.is::<AuthRequired>()) {
            state.authenticated = Some(false);
        } else if opened.is_ok() {
            if let Session::Codex(client) = session {
                state.authenticated = client.signed_in;
            } else if state.authenticated == Some(false) && self.local_cli.is_none() {
                state.authenticated = None;
            }
            if refresh
                && let Some(commands) = session.commands()
                && state.commands != commands
            {
                state.commands = commands;
                state.workspace_commands.clear();
                state.workspace_rescanned_at = Some(now());
            }
            if refresh || !session.models().is_empty() && (state.models.is_empty() || changed) {
                state.catalog(self, session.models(), changed);
            }
        }
        state.publish(self);
        Ok(())
    }

    async fn workspace(&self, app: &App, input: &Value, limits: bool) -> Result<Value> {
        let cwd = required(input, "cwd")?;
        let (path, _) = crate::git::registered(app, cwd).await?;
        if limits {
            let _lease = self.sessions.try_read()?;
            let _probe = self.probe.lock().await;
            let work = self.directory.join("work");
            let Session::Codex(mut session) = self.connect(&work, false).await? else {
                unreachable!()
            };
            let mut limits = Vec::new();
            for mode in session.restricted_modes().await? {
                if self.supports_mode(mode) {
                    limits.push(json!({"mode":mode,"reason":"managed-settings"}));
                }
            }
            return Ok(json!({"limits":limits}));
        }
        if self.driver == Driver::AcpRegistry && input["fresh"] == true {
            let _lease = self.sessions.try_read()?;
            let _probe = self.probe.lock().await;
            let scan = async {
                let mut session = self.connect(&path, false).await?;
                session.discover(&path).await?;
                self.remember_commands(&path, &session)
            };
            // A failed optional refresh must not hide the project's registered skills.
            let _ = timeout(Duration::from_secs(8), scan).await;
        }
        let skills = if app.store.can_edit() {
            let path = path.clone();
            let owner = app.clone();
            let instance = self.instance.clone();
            tokio::task::spawn_blocking(move || -> Result<Vec<Value>> {
                use rusqlite::OptionalExtension;
                let project:Option<String>=owner.store.connection()?.query_row(
                    "SELECT project_id FROM projection_projects WHERE workspace_root=COALESCE((SELECT source FROM cadre_git_worktrees WHERE path=?1),?1) AND deleted_at IS NULL AND archived_at IS NULL",
                    [path.to_str().context("Not UTF-8")?], |row|row.get(0)
                ).optional()?;
                match project {
                    Some(key)=>{
                        let mut skills = owner.extensions.tools(&key,&instance)?.0;
                        let (disabled,_) = owner.settings.skills(&key,&Value::Null);
                        skills.retain(|s| s["name"].as_str().is_some_and(|name| !disabled.contains_key(&name.to_lowercase())));
                        Ok(skills)
                    },
                    None=>Ok(vec![])
                }
            }).await??
        } else {
            Vec::new()
        };
        // Workspace data is scoped to this response. Never put paths in machine-wide broadcasts.
        let mut pool = self.lock()?;
        pool.setup.workspace_scanned = true;
        let mut descriptor = pool.setup.descriptor(self);
        let commands = pool
            .setup
            .workspace_commands
            .iter()
            .find(|(root, _)| *root == path)
            .map_or_else(
                || descriptor["slashCommands"].clone(),
                |(_, items)| json!(items),
            );
        descriptor["workspaceSnapshots"] =
            json!([{"cwd":cwd,"checkedAt":now(),"skills":skills,"slashCommands":commands}]);
        Ok(json!({"providers":[descriptor]}))
    }

    async fn inspect(&self, models: bool) -> Result<()> {
        let _probe = self.probe.lock().await;
        let _lease = self.sessions.try_read()?;
        let cwd = self.directory.join("work");
        if let Some(cli) = self.local_cli {
            // A passive status check avoids opening an ACP session and starting user tools.
            if cli == LocalCli::Antigravity {
                let signed_in = self.local_login_current().await?;
                let list_models = {
                    let mut pool = self.lock()?;
                    if !signed_in {
                        pool.idle.clear();
                        pool.setup.models.clear();
                        pool.setup.reasoning.clear();
                        pool.setup.fast_tiers.clear();
                    }
                    pool.setup.cli_status(self, cli, signed_in);
                    pool.setup.publish(self);
                    signed_in && self.models.is_empty() && (models || pool.setup.models.is_empty())
                };
                // Host accounts can change outside Cadre. Rebuild their in-memory
                // options without starting a conversation for each model.
                if list_models
                    && let Ok(catalog) = cli.antigravity_models(self).await
                    && !catalog.models.is_empty()
                {
                    let mut pool = self.lock()?;
                    let state = &mut pool.setup;
                    if state.authenticated == Some(true) && (models || state.models.is_empty()) {
                        state.models = catalog.models;
                        state.reasoning = catalog.reasoning;
                        state.publish(self);
                    }
                }
                if signed_in
                    && self.usage_allowed
                    && (models || self.lock()?.setup.limits.is_none())
                {
                    self.update_agi_limits(cli).await?;
                }
                if !signed_in || !models {
                    return Ok(());
                }
            }
            let result = async {
                let mut session = self.connect(&cwd, false).await?;
                if let Session::Claude(client) = &mut session {
                    client.open_text(&cwd, "default").await?;
                } else {
                    session.discover(&cwd).await?;
                }
                Ok::<_, anyhow::Error>(session)
            }
            .await;
            match result {
                Ok(session) => self.observe(&session, &Ok(()), true, "default")?,
                Err(error) => {
                    let mut pool = self.lock()?;
                    pool.idle.clear();
                    if cli != LocalCli::Antigravity || error.is::<AuthRequired>() {
                        pool.setup.models.clear();
                        pool.setup.reasoning.clear();
                        pool.setup.fast_tiers.clear();
                        pool.setup.cli_status(self, cli, false);
                    }
                    pool.setup.publish(self);
                    if !error.is::<AuthRequired>() {
                        return Err(error);
                    }
                }
            }
            return Ok(());
        }
        let mut session = self.connect(&cwd, self.auth_enabled).await?;
        let status = session.authenticated().await?;
        if let Some(signed_in) = status {
            let mut pool = self.lock()?;
            pool.setup.authenticated = Some(signed_in);
            if !signed_in {
                pool.setup.limits = None;
                if self.use_local_codex_login {
                    pool.idle.clear();
                    pool.setup.models.clear();
                    pool.setup.reasoning.clear();
                    pool.setup.fast_tiers.clear();
                }
            }
        }
        if (models || self.use_local_codex_login) && status != Some(false) {
            let opened = session.discover(&cwd).await;
            self.observe(&session, &opened, true, "default")?;
            if let Err(error) = opened
                && !error.is::<AuthRequired>()
            {
                return Err(error);
            }
        } else {
            let mut pool = self.lock()?;
            pool.setup.identify(self, &session);
            pool.setup.publish(self);
        }
        if self.usage_allowed
            && status == Some(true)
            && let Session::Codex(codex) = &mut session
            && let Ok(Ok(value)) = timeout(Duration::from_secs(4), codex.rate_limits()).await
            && let Ok(limits) = super::account::snapshot(&value)
        {
            let mut pool = self.lock()?;
            pool.setup.limits = Some(limits);
            pool.setup.publish(self);
        }
        Ok(())
    }

    pub(super) fn changing_provider(&self) -> Result<()> {
        let mut pool = self.lock()?;
        ensure!(
            pool.setup.cancel.is_none() && pool.running.is_empty(),
            "Provider busy"
        );
        pool.idle.clear();
        pool.setup.rotate(&self.directory)?;
        pool.setup.publish(self);
        Ok(())
    }

    pub(super) async fn update_agi_limits(&self, cli: LocalCli) -> Result<()> {
        let result = cli.limits(self).await;
        let mut pool = self.lock()?;
        let state = &mut pool.setup;
        if let Ok(mut limits) = result {
            for window in limits["windows"]
                .as_array_mut()
                .context("Missing windows")?
            {
                let gemini = required(window, "id")?.starts_with("gemini-");
                let models: Vec<_> = state
                    .models
                    .iter()
                    .filter(|m| {
                        if gemini {
                            m.id.starts_with("gemini-")
                        } else {
                            m.id.starts_with("claude-") || m.id.starts_with("gpt-")
                        }
                    })
                    .map(|m| &m.id)
                    .collect();
                window["modelIds"] = json!(models);
            }
            state.limits = Some(limits);
        } else if state.limits.is_none() {
            state.limits = Some(
                json!({"windows":[],"checkedAt":now(),"unavailable":{"reason":"probeFailed"}}),
            );
        }
        state.publish(self);
        Ok(())
    }

    pub(crate) async fn refresh(&self, models: bool) -> Result<()> {
        if !self.installed() {
            return Ok(());
        }
        timeout(Duration::from_secs(20), self.inspect(models)).await?
    }

    async fn start(&self, app: &App, viewer: Uuid, input: &Value, logout: bool) -> Result<Value> {
        ensure!(
            input
                .get("callbackMode")
                .is_none_or(|mode| mode == "client" || mode == "server"),
            "Invalid callback mode"
        );
        let device = self.driver == Driver::Codex && input["callbackMode"] == "client";
        let exclusive = self.sessions.clone().try_write_owned()?;
        let cwd = self.directory.join("work");
        let session = if let Some(cli) = self.local_cli {
            ensure!(!logout, "Manage this account in the CLI");
            if self.local_login_current().await? {
                let mut pool = self.lock()?;
                pool.setup.cli_status(self, cli, true);
                pool.setup.publish(self);
                pool.setup.auth = json!({"flowId":null,"authorizationUrl":null,"message":null});
                let reply = pool.setup.phase(self, "succeeded", Value::Null);
                drop(pool);
                drop(exclusive);
                self.discover_after_login(app);
                return Ok(reply);
            }
            self.lock()?.setup.cli_status(self, cli, false);
            None
        } else {
            Some(timeout(Duration::from_secs(15), self.connect(&cwd, !logout)).await??)
        };
        let id = Uuid::new_v4().to_string();
        let (cancel, cancelled) = oneshot::channel();
        let (method, initial) = {
            let mut pool = self.lock()?;
            ensure!(
                pool.setup.cancel.is_none() && pool.running.is_empty(),
                "Provider busy"
            );
            if let Some(session) = &session {
                pool.setup.identify(self, session);
            }
            let methods = pool.setup.methods.as_deref().unwrap_or_default();
            let method = if logout {
                ensure!(
                    session.as_ref().is_some_and(Session::can_logout),
                    "Logout unavailable"
                );
                None
            } else {
                let method = match input.get("methodId") {
                    Some(key) => methods.iter().find(|m| key == &m.id),
                    None if methods.len() == 1 => methods.first(),
                    _ => None,
                }
                .context("Choose an available method")?;
                Some(method.id.clone())
            };
            pool.idle.clear();
            let state = &mut pool.setup;
            let signed_out = state.authenticated == Some(false);
            state.rotate(&self.directory)?;
            // Welcome closes the sign-in prompt if a signed-out provider becomes "ready".
            if signed_out {
                state.authenticated = Some(false);
            }
            state.owner = Some(viewer);
            state.cancel = Some(cancel);
            state.auth = json!({"flowId":id,"authorizationUrl":null,"message":null,
                "expiresAt":(Utc::now()+chrono::Duration::seconds(LOGIN_SECONDS)).to_rfc3339_opts(SecondsFormat::Millis,true)});
            state.publish(self);
            (method, state.phase(self, "starting", Value::Null))
        };
        let app = app.clone();
        let instance = self.instance.clone();
        let task = tokio::spawn(async move {
            let agent = super::find(&app, &instance).context("Missing provider")?;
            let result = tokio::select! {
                biased;
                _ = cancelled => return Ok(agent.lock()?.setup.auth_snapshot(&agent)),
                result = timeout(Duration::from_secs(LOGIN_SECONDS as u64),agent.authenticate(session,method,device)) => result,
            };
            let mut pool = agent.lock()?;
            let state = &mut pool.setup;
            if state.cancel.take().is_none() {
                return Ok(state.auth_snapshot(&agent));
            }
            let phase = if let Ok(Ok(verified)) = result {
                if let Some(cli @ LocalCli::Antigravity) = agent.local_cli {
                    state.cli_status(&agent, cli, true);
                } else {
                    state.authenticated = Some(verified.is_some());
                }
                if let Some(verified) = verified {
                    state.identify(&agent, &verified);
                    state.observe_reasoning(&verified, "default");
                    state.catalog(&agent, verified.models(), true);
                }
                "succeeded"
            } else {
                state.auth["message"] = json!("The agent could not verify the account change.");
                "failed"
            };
            state.publish(&agent);
            let reply = state.phase(&agent, phase, Value::Null);
            drop(pool);
            drop(exclusive);
            if phase == "succeeded" && agent.local_cli == Some(LocalCli::Antigravity) {
                agent.discover_after_login(&app);
            }
            Ok::<_, anyhow::Error>(reply)
        });
        if logout { task.await? } else { Ok(initial) }
    }

    fn discover_after_login(&self, app: &App) {
        if let Some(agent) = super::find(app, &self.instance) {
            tokio::spawn(async move {
                let _ = agent.refresh(true).await;
            });
        }
    }

    async fn authenticate(
        &self,
        session: Option<Session>,
        method: Option<String>,
        device: bool,
    ) -> Result<Option<Session>> {
        if let Some(cli) = self.local_cli {
            ensure!(
                method.as_deref() == Some("local-cli"),
                "Wrong CLI login method"
            );
            cli.login(self).await?;
            if cli == LocalCli::Antigravity {
                // Account verification has completed. ACP discovery must not block sign-in.
                return Ok(None);
            }
            return self.verify_login().await.map(Some);
        }
        let mut session = session.context("Missing login session")?;
        let Some(method) = method else {
            timeout(Duration::from_secs(20), session.logout()).await??;
            return Ok(None);
        };
        let (requests, mut rx) = mpsc::channel::<Consent>(1);
        {
            let login = session.login(&method, device, requests);
            tokio::pin!(login);
            loop {
                tokio::select! {
                    result = &mut login => { result?; break; }
                    Some(consent) = rx.recv() => {
                        ensure!(valid_url(&consent.url),"Invalid sign-in URL");
                        let mut pool = self.lock()?;
                        let state = &mut pool.setup;
                        ensure!(state.cancel.is_some(),"Login cancelled");
                        let id = Uuid::new_v4().to_string();
                        if let Some(code) = consent.user_code {
                            state.phase(self,"waiting",json!({"type":"deviceCode","id":id,
                                "url":consent.url,"userCode":code}));
                            let _ = consent.answer.send(true);
                        } else {
                            state.consent = Some(consent.answer);
                            state.phase(self,"waiting",json!({"type":"browser","id":id,
                                "url":consent.url,"requiresConsent":true}));
                        }
                    }
                }
            }
        }
        drop(session);
        {
            let mut pool = self.lock()?;
            ensure!(pool.setup.cancel.is_some(), "Login cancelled");
            pool.setup.phase(self, "verifying", Value::Null);
        }
        self.verify_login().await.map(Some)
    }

    async fn verify_login(&self) -> Result<Session> {
        // Turns launch a fresh process. A successful, process-local login alone is insufficient.
        let cwd = self.directory.join("work");
        let mut verified = self.connect(&cwd, false).await?;
        ensure!(
            match verified.authenticated().await? {
                Some(signed_in) => signed_in,
                None => self.driver != Driver::Codex,
            },
            "Agent is not signed in"
        );
        verified.discover(&cwd).await?;
        Ok(verified)
    }

    fn pending_browser(&self, viewer: Uuid) -> Option<Value> {
        if self.driver != Driver::AcpRegistry {
            return None;
        }
        let pool = self.lock().ok()?;
        let state = &pool.setup;
        let interaction = &state.auth["interaction"];
        let expiry = state.auth["expiresAt"]
            .as_str()?
            .parse::<chrono::DateTime<Utc>>()
            .ok()?;
        if state.owner != Some(viewer)
            || state.cancel.is_none()
            || state.consent.is_none()
            || interaction["type"] != "browser"
            || interaction["url"].as_str()?.len() > 2048
            || expiry <= Utc::now()
        {
            return None;
        }
        // The RPC uses the one-time id we exposed to this viewer, never a reusable agent id.
        Some(
            json!({"elicitationId":interaction["id"],"url":interaction["url"],"message":"","expiresAt":state.auth["expiresAt"]}),
        )
    }

    fn accept_url(&self, viewer: Uuid, input: &Value) -> Result<bool> {
        let mut pool = self.lock()?;
        let state = &mut pool.setup;
        if self.driver != Driver::AcpRegistry
            || state.owner != Some(viewer)
            || state.cancel.is_none()
            || state.auth["interaction"]["type"] != "browser"
            || required(input, "elicitationId")? != state.auth["interaction"]["id"]
            || required(&state.auth, "expiresAt")?.parse::<chrono::DateTime<Utc>>()? <= Utc::now()
        {
            return Ok(false);
        }
        let sender = state.consent.take().context("No pending approval")?;
        let accepted = sender.send(true).is_ok();
        state.phase(self, "waiting", Value::Null);
        Ok(accepted)
    }

    fn respond(&self, viewer: Uuid, input: &Value, cancel: bool) -> Result<Value> {
        let mut pool = self.lock()?;
        let state = &mut pool.setup;
        ensure!(
            state.owner == Some(viewer)
                && state.cancel.is_some()
                && required(input, "flowId")? == state.auth["flowId"],
            "Stale login"
        );
        if !cancel {
            let response = &input["response"];
            ensure!(
                response["type"] == "browser"
                    && required(input, "interactionId")? == state.auth["interaction"]["id"],
                "Invalid interaction"
            );
            let accept = match required(response, "action")? {
                "accept" => true,
                "decline" => false,
                _ => bail!("Invalid action"),
            };
            let answer = state.consent.take().context("No browser request")?;
            let _ = answer.send(accept);
            if accept {
                return Ok(state.phase(self, "waiting", Value::Null));
            }
        }
        if let Some(tx) = state.cancel.take() {
            let _ = tx.send(());
        }
        Ok(state.phase(self, "cancelled", Value::Null))
    }

    async fn request(&self, app: &App, viewer: Uuid, tag: &str, input: &Value) -> Result<Reply> {
        match tag {
            "server.getConfig" | "subscribeServerConfig" => {
                let updates = self.config_events.subscribe();
                let mut config = app.configuration();
                // Shared provider events must never contain another session's authorization URL.
                for row in config["providers"].as_array_mut().into_iter().flatten() {
                    if let Some(action) = row["instanceId"]
                        .as_str()
                        .and_then(|key| app.providers.get(key))
                        .and_then(|agent| agent.pending_browser(viewer))
                    {
                        row["auth"]["action"] = action;
                    }
                }
                if tag == "server.getConfig" {
                    return Ok((config, None));
                }
                Ok((
                    json!({"version":1,"type":"snapshot","config":config}),
                    Some(updates),
                ))
            }
            "server.refreshProviders" => {
                ensure!(
                    input
                        .get("instanceId")
                        .is_none_or(|id| id == &self.instance),
                    "Unknown provider"
                );
                if input["limitsOnly"] == true {
                    self.refresh_limits().await?;
                } else if should_probe(input) {
                    self.refresh(input["refreshModels"] == true).await?;
                }
                if input.get("instanceId").is_some()
                    && input.get("cwd").is_some()
                    && input["modelCatalogOnly"] != true
                    && input["limitsOnly"] != true
                {
                    return Ok((
                        timeout(Duration::from_secs(15), self.workspace(app, input, false))
                            .await??,
                        None,
                    ));
                }
                let omit = input["omitProviders"] == true
                    && !(input.get("instanceId").is_some() && input.get("cwd").is_some());
                let list = if omit {
                    json!([])
                } else {
                    json!([self.lock()?.setup.descriptor(self)])
                };
                Ok((json!({"providers":list}), None))
            }
            _ => {
                ensure!(
                    self.auth_enabled && required(input, "instanceId")? == self.instance,
                    "Unknown provider"
                );
                if self.chatgpt && tag != "provider.auth.subscribe" {
                    return Ok((self.chatgpt_request(app, viewer, tag, input).await?, None));
                }
                let state = match tag {
                    "provider.auth.subscribe" => {
                        let probe = {
                            let pool = self.lock()?;
                            pool.setup.methods.is_none()
                                || (self.local_cli == Some(LocalCli::Antigravity)
                                    && pool.setup.authenticated != Some(true)
                                    && pool.setup.cancel.is_none())
                        };
                        if !self.chatgpt && probe {
                            self.refresh(false).await?;
                        }
                        let mut pool = self.lock()?;
                        let state = &mut pool.setup;
                        state.viewers.retain(|_, feed| feed.receiver_count() > 0);
                        let receiver = state
                            .viewers
                            .entry(viewer)
                            .or_insert_with(|| broadcast::channel(16).0)
                            .subscribe();
                        return Ok((
                            state.for_viewer(state.auth_snapshot(self), viewer),
                            Some(receiver),
                        ));
                    }
                    "provider.auth.start" => self.start(app, viewer, input, false).await?,
                    "provider.auth.cancel" => self.respond(viewer, input, true)?,
                    "provider.auth.respond" => self.respond(viewer, input, false)?,
                    "provider.auth.logout" => self.start(app, viewer, input, true).await?,
                    _ => bail!("Unsupported authentication operation"),
                };
                Ok((state, None))
            }
        }
    }
}

pub(super) fn valid_url(raw: &str) -> bool {
    if raw.trim() != raw || raw.chars().any(char::is_control) {
        return false;
    }
    let Ok(url) = url::Url::parse(raw) else {
        return false;
    };
    url.username().is_empty()
        && url.password().is_none()
        && (raw.starts_with("https://")
            || raw.starts_with("http://")
                && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")))
}

fn should_probe(input: &Value) -> bool {
    input["limitsOnly"] != true
        && input["modelCatalogOnly"] != true
        && (input["refreshModels"] == true || input["fresh"] == true)
}

pub async fn call(
    app: &App,
    access: auth::Permissions,
    viewer: Uuid,
    tag: &str,
    input: Value,
) -> Result<Reply, Value> {
    let deny = |scope: &str| json!({"_tag":"EnvironmentAuthorizationError","message":"Missing provider permission","requiredScope":scope});
    if matches!(
        tag,
        "provider.mcpSignIn.start"
            | "provider.mcpSignIn.complete"
            | "mcpGateway.signIn.start"
            | "mcpGateway.signIn.complete"
            | "mcpGateway.signOut"
    ) {
        if !access.providers_manage {
            return Err(deny(auth::PROVIDERS_MANAGE));
        }
        return super::mcp::call(app, viewer, tag, &input)
            .await
            .map(|v| (v, None));
    }
    if (tag.starts_with("provider.auth.")
        || tag.starts_with("provider.chatgpt.")
        || matches!(
            tag,
            "tools.agentMcpServers"
                | "server.logoutAcpRegistry"
                | "server.acceptAcpRegistryUrlAuth"
        ))
        && !access.providers_manage
    {
        return Err(deny(auth::PROVIDERS_MANAGE));
    }
    if tag == "server.acceptAcpRegistryUrlAuth" {
        let accepted = input["instanceId"]
            .as_str()
            .and_then(|id| app.providers.get(id))
            .and_then(|agent| agent.accept_url(viewer, &input).ok())
            .unwrap_or(false);
        return Ok((json!({"accepted":accepted}), None));
    }
    if tag == "server.logoutAcpRegistry" {
        if let Some(agent) = input["instanceId"]
            .as_str()
            .and_then(|id| super::find(app, id))
            && agent.driver == Driver::AcpRegistry
            && agent.auth_enabled
            && let Ok(state) = agent.start(app, viewer, &input, true).await
            && state["phase"] == "succeeded"
        {
            return Ok((json!({"loggedOut":true}), None));
        }
        return Err(
            json!({"_tag":"AcpRegistryOperationError","reason":"logout_failed","message":"Could not sign out of this ACP provider."}),
        );
    }
    if tag == "server.getProviderRuntimeModeLimits" {
        if (access.editable || access.providers_manage)
            && let Some(agent) = input["instanceId"]
                .as_str()
                .and_then(|id| super::find(app, id))
            && agent.driver == Driver::Codex
            && let Ok(Ok(result)) =
                timeout(Duration::from_secs(8), agent.workspace(app, &input, true)).await
        {
            return Ok((result, None));
        }
        return Ok((json!({"limits":[]}), None));
    }
    match tag {
        "tools.agentMcpServers" => {
            let owner = app.clone();
            let servers = tokio::task::spawn_blocking(move || {
                super::mcp::importable(&owner, access.file_read)
            })
            .await
            .map_err(|_| deny(auth::PROVIDERS_MANAGE))?;
            return Ok((servers, None));
        }
        "mcpGateway.servers" | "mcpGateway.serverIcons" => {
            return Ok((
                super::mcp::catalog(app, &input, tag == "mcpGateway.serverIcons"),
                None,
            ));
        }
        _ => {}
    }
    if tag == "server.refreshProviders" && input["checkForUpdates"] == true {
        if !access.providers_manage || !app.providers.managed {
            return Err(deny(auth::PROVIDERS_MANAGE));
        }
        super::registry::check_updates(app).await.map_err(|_| json!({
            "_tag":"ProviderSetupError","operation":tag,"instanceId":"local-acp",
            "detail":"Could not verify a provider release. Check the network connection and try again."
        }))?;
        return Ok((json!({"providers":app.providers.snapshot()}), None));
    }
    if tag == "server.refreshProviders" && app.providers.is_empty() {
        return Ok((json!({"providers":[]}), None));
    }
    if tag == "server.refreshProviders"
        && (should_probe(&input)
            || input["limitsOnly"] == true
            || (input.get("instanceId").is_some() && input.get("cwd").is_some()))
        && !access.editable
        && !access.providers_manage
    {
        return Err(deny("orchestration:operate"));
    }
    let requested = input["instanceId"].as_str();
    let error = || {
        json!({"_tag":"ProviderSetupError","operation":tag,
        "instanceId":requested.unwrap_or("local-acp"),
        "detail":"Provider unavailable, busy or unsupported setup request."})
    };
    let agent = match requested {
        Some(id) => super::find(app, id),
        None => app.providers.first(),
    }
    .ok_or_else(error)?;
    if tag == "server.refreshProviders" && requested.is_none() && app.providers.len() > 1 {
        if should_probe(&input) || input["limitsOnly"] == true {
            let limits = input["limitsOnly"] == true;
            let models = input["refreshModels"] == true;
            let mut probes = tokio::task::JoinSet::new();
            for provider in app.providers.iter() {
                probes.spawn(async move {
                    if limits {
                        provider.refresh_limits().await
                    } else {
                        provider.refresh(models).await
                    }
                });
            }
            let mut refreshed = false;
            while let Some(result) = probes.join_next().await {
                refreshed |= matches!(result, Ok(Ok(())));
            }
            if !refreshed {
                return Err(error());
            }
        }
        let providers = if input["omitProviders"] == true {
            json!([])
        } else {
            json!(*agent.catalog.lock().unwrap_or_else(|e| e.into_inner()))
        };
        return Ok((json!({"providers":providers}), None));
    }
    agent
        .request(app, viewer, tag, &input)
        .await
        .map_err(|_| error())
}
