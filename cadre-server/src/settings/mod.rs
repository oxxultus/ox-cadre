//! Provider-managed credentials never enter public settings snapshots.
pub(crate) mod generators;
mod keybindings;
pub(crate) mod pasted;
mod suggestions;
pub(crate) use suggestions::Suggestion;
mod telemetry;
#[cfg(windows)]
mod windows;
use crate::{App, auth, command::required};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio::sync::broadcast;

const CAP: usize = 256 * 1024;
pub struct Settings {
    pub(crate) turn_tools: bool,
    pub(crate) agent_servers: Mutex<crate::provider::mcp::Managed>,
    pub(crate) preview_tunnel: Option<tokio::sync::watch::Sender<bool>>,
    github: Option<Arc<crate::git::sign_in::SignIn>>,
    dir: PathBuf,
    state: Mutex<Snapshot>,
    pub events: broadcast::Sender<Arc<Value>>,
}
struct Snapshot {
    themes: Vec<Value>,
    devices: Option<(bool, bool, bool)>,
    suggestions: suggestions::Suggestions,
    preferences: Value,
    custom: Vec<Value>,
    shortcuts: Value,
}

pub(crate) fn read(path: &Path, initial: Value) -> Result<Value> {
    if !path.try_exists()? {
        return Ok(initial);
    }
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= CAP as u64,
        "Invalid preferences file"
    );
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}
pub(crate) fn private_file(dir: &Path, suffix: &str) -> std::io::Result<tempfile::NamedTempFile> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(".pending-").suffix(suffix);
    #[cfg(windows)]
    return builder.make_in(dir, windows::create_private);
    #[cfg(not(windows))]
    builder.tempfile_in(dir)
}

pub(crate) fn save(path: &Path, value: &Value) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    ensure!(bytes.len() <= CAP, "Settings too large");
    let mut tmp = private_file(path.parent().context("Missing directory")?, "")?;
    tmp.write_all(&bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}

fn slug(s: &str) -> bool {
    s.len() <= 64
        && s.starts_with(|c: char| c.is_ascii_alphabetic())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}
fn text(v: &Value) -> bool {
    v.as_str()
        .is_some_and(|s| !s.is_empty() && s.trim() == s && !s.contains('\0'))
}
fn list(v: &Value, check: impl Fn(&Value) -> bool) -> bool {
    v.as_array().is_some_and(|items| items.iter().all(check))
}
pub(crate) fn model(v: &Value) -> bool {
    v["instanceId"].as_str().is_some_and(slug)
        && text(&v["model"])
        && v.as_object().is_some_and(|o| {
            o.keys()
                .all(|k| matches!(k.as_str(), "instanceId" | "model" | "options"))
        })
        && v.get("options").is_none_or(|o| {
            list(o, |e| {
                text(&e["id"]) && (text(&e["value"]) || e["value"].is_boolean())
            })
        })
}

fn skill_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 256
        && name.trim() == name
        && !name.chars().any(char::is_control)
}

pub(crate) fn skill_switches(value: &Value) -> bool {
    value.as_object().is_some_and(|map| {
        map.len() <= 2048
            && map
                .iter()
                .all(|(name, switch)| skill_name(name) && switch.is_boolean())
    })
}

type Skills = std::collections::BTreeMap<String, String>;

fn apply_skills(disabled: &mut Skills, switches: &Value, thread: bool) {
    for (name, value) in switches.as_object().into_iter().flatten() {
        let key = name.to_lowercase();
        // Project switches mean disabled, thread switches mean enabled.
        if value.as_bool() == Some(!thread) {
            disabled.insert(key, name.clone());
        } else {
            disabled.remove(&key);
        }
    }
}

fn valid(k: &str, v: &Value, project: bool) -> bool {
    match k {
        "guestSharingEnabled" | "requireConnectDeviceApproval" if !project => v.is_boolean(),
        "defaultModelSelection"
        | "sourceControlWriterModelSelection"
        | "speechPostProcessingModelSelection"
        | "reviewGuideModelSelection" => v.is_null() || model(v),
        "promptSuggestionModelSelection" if !project => v.is_null() || model(v),
        "textGenerationModelSelection" => model(v),
        "defaultRuntimeMode" => v
            .as_str()
            .is_some_and(|m| cadre_provider_core::RuntimeMode::parse(m).is_ok()),
        "defaultThreadEnvMode" => v == "local" || v == "worktree",
        "defaultProjectScripts" => crate::project::metadata::scripts(v, &Value::Null).is_ok(),
        "reviewGuidesEnabled" | "promptSuggestionsEnabled" | "enablePreviewTunnel" if !project => {
            v.is_boolean()
        }
        "agentFeedback" if !project => {
            v.as_object().is_some_and(|o| o.len() == 1)
                && matches!(v["mode"].as_str(), Some("off" | "on-request" | "auto"))
        }
        "telemetryTier" if !project => telemetry::rank(v).is_some(),
        "telemetryTierUpdatedAt" if !project => v
            .as_str()
            .is_some_and(|s| s.parse::<chrono::DateTime<chrono::Utc>>().is_ok()),
        "defaultAutoPull"
        | "newWorktreesStartFromOrigin"
        | "removeAgentCreditsOnMerge"
        | "sidebarAutoSettleKeepPullRequests"
        | "sidebarAutoSettleOnMerge" => v.is_boolean(),
        "threadTitleInstructions"
        | "branchNamePrefix"
        | "branchNameInstructions"
        | "reviewGuideInstructions" => v.as_str().is_some_and(|s| s.trim() == s),
        "responseStreamingMode" => v == "turn" || v == "paragraph",
        "branchNamingMode" => matches!(v.as_str(), Some("static" | "semantic" | "custom")),
        "sidebarAutoSettleAfterDays" => {
            v.is_null() || v.as_f64().is_some_and(|n| (1.0..=90.0).contains(&n))
        }
        "disabledSkills" if project => skill_switches(v),
        "disabledSkills" => v.as_array().is_some_and(|names| {
            names.len() <= 2048 && names.iter().all(|v| v.as_str().is_some_and(skill_name))
        }),
        _ if project => false,
        "favorites" => {
            v.is_null()
                || list(v, |item| {
                    item["provider"].as_str().is_some_and(slug) && text(&item["model"])
                })
        }
        "providerModelPreferences" => {
            v.is_null()
                || v.as_object().is_some_and(|obj| {
                    obj.iter().all(|(id, prefs)| {
                        slug(id)
                            && prefs.as_object().is_some_and(|o| {
                                o.iter().all(|(name, ls)| {
                                    matches!(name.as_str(), "hiddenModels" | "modelOrder")
                                        && list(ls, Value::is_string)
                                })
                            })
                    })
                })
        }
        "fallbackModelSelection" => v.is_null() || model(v),
        "hideTaggedThreads" | "githubStarPromptDismissed" | "keepAwakeWhileAgentsWork" => {
            v.is_boolean()
        }
        "hiddenThreadTags" => list(v, text),
        "environmentName" if !project => v
            .as_str()
            .is_some_and(|name| name.trim() == name && name.chars().count() <= 80),
        "enableProviderUpdateChecks" if !project => v.is_boolean(),
        "backgroundActivity" if !project => matches!(
            v["profile"].as_str(),
            Some("balanced" | "performance" | "battery-saver")
        ),
        "sourceControlWritingStyle" => matches!(
            v["mode"].as_str(),
            Some("repo_conventions" | "conventional_commits" | "custom")
        ),
        "defaultTheme"
        | "defaultThemeSetAt"
        | "defaultSidebarRowLayoutSetAt"
        | "defaultAppearanceSetAt"
            if !project =>
        {
            v.as_str().is_some_and(|s| s.len() <= 64)
        }
        "defaultAppearance" if !project => {
            matches!(v.as_str(), Some("" | "light" | "dark" | "system"))
        }
        "defaultSidebarRowLayout" if !project => layout(v),
        _ => false,
    }
}

fn patch(base: &Value, update: &Value) -> Result<Value> {
    let mut result = base.clone();
    for (k, v) in update.as_object().context("Invalid settings")? {
        if k == "revokeCodexMcpToolApprovals" {
            let revoked = v.as_array().context("Invalid tool revocation")?;
            if let Some(grants) = result
                .get_mut("codexMcpToolApprovals")
                .and_then(Value::as_array_mut)
            {
                grants.retain(|grant| !revoked.contains(grant));
            }
        } else if k == "storageCleanup" {
            for (key, value) in v.as_object().context("Invalid cleanup preferences")? {
                ensure!(
                    match key.as_str() {
                        "worktreeKeepWhen" => matches!(
                            value.as_str(),
                            Some("any-local-files" | "tracked-changes" | "uncommitted-changes")
                        ),
                        "worktreeOnDelete" | "worktreeUnchanged" | "worktreeOnMerge" =>
                            value.is_boolean(),
                        "worktreeSettledAfterDays" =>
                            value.is_null() || value.as_u64().is_some_and(|days| days <= 3650),
                        "worktreeAfterDays" | "browserArtifactsAfterDays" | "logsAfterDays" =>
                            value.is_null()
                                || value
                                    .as_u64()
                                    .is_some_and(|days| (1..=3650).contains(&days)),
                        _ => false,
                    },
                    "Invalid cleanup preference"
                );
                result[k][key] = value.clone();
            }
        } else if matches!(k.as_str(), "easDeviceHosts" | "simlockDeviceHosts") {
            generators::merge_hosts(&mut result, k, v)?;
        } else if k == "simlockDeviceHostsEnabled" && v.is_boolean() {
            result[k] = v.clone();
        } else if matches!(k.as_str(), "textGenerators" | "secretProviders") {
            generators::merge(&mut result, k, v)?;
        } else if k == "projectSettingsOverrides" {
            if result[k].is_null() {
                result[k] = json!({})
            }
            let projects = result[k].as_object_mut().context("Invalid projects")?;
            for (id, row) in v.as_object().context("Invalid project settings")? {
                ensure!(
                    !id.is_empty() && id.trim() == id && id.len() <= 512,
                    "Invalid project"
                );
                if row.is_null() {
                    projects.remove(id);
                    continue;
                }
                ensure!(
                    row.as_object()
                        .is_some_and(|o| o.iter().all(|(k, v)| valid(k, v, true))),
                    "Unsupported project setting"
                );
                projects.insert(id.clone(), row.clone());
            }
        } else if k == "defaultThreadEnvMode" && v.is_null() {
            result.as_object_mut().unwrap().remove(k);
        } else {
            ensure!(valid(k, v, false), "Unsupported preference");
            result[k] = v.clone();
        }
    }
    Ok(result)
}

impl Settings {
    pub fn open(
        dir: &Path,
        github: Option<Arc<crate::git::sign_in::SignIn>>,
        tunnel: bool,
    ) -> Result<Self> {
        let mut raw = generators::load(dir)?;
        if telemetry::rank(&raw["telemetryTier"]).is_none() {
            raw["telemetryTier"] = json!("off");
        }
        let instances = raw
            .as_object_mut()
            .and_then(|o| o.remove("providerInstances"));
        let grants = raw
            .as_object_mut()
            .and_then(|o| o.remove("codexMcpToolApprovals"));
        let mut preferences = patch(
            &json!({"defaultRuntimeMode":"approval-required","promptSuggestionsEnabled":true}),
            &raw,
        )?;
        if let Some(grants) = grants.filter(Value::is_array) {
            preferences["codexMcpToolApprovals"] = grants;
        }
        if let Some(instances) = instances {
            for record in instances
                .as_object()
                .context("Invalid provider map")?
                .values()
            {
                crate::provider::environment::parse(record)?;
            }
            preferences["providerInstances"] = instances;
        }
        let custom: Vec<Value> =
            serde_json::from_value(read(&dir.join("keybindings.json"), json!([]))?)?;
        let shortcuts = keybindings::compile(&custom)?;
        Ok(Self {
            preview_tunnel: tunnel.then(|| {
                tokio::sync::watch::channel(preferences["enablePreviewTunnel"] != false).0
            }),
            turn_tools: false,
            agent_servers: Mutex::new(crate::provider::mcp::Managed::load(dir)?),
            github,
            dir: dir.into(),
            state: Mutex::new(Snapshot {
                themes: serde_json::from_value(read(
                    &dir.join("environment-themes.json"),
                    json!([]),
                )?)?,
                devices: None,
                suggestions: Default::default(),
                preferences,
                custom,
                shortcuts,
            }),
            events: broadcast::channel(32).0,
        })
    }

    pub(crate) fn default_providers(&self, providers: Value, local_cli_logins: bool) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        // Retire only the generated entry. A custom ACP command may reuse this id.
        if local_cli_logins
            && let Some(records) = state
                .preferences
                .get_mut("providerInstances")
                .and_then(Value::as_object_mut)
            && let Some(record) = records.get("localGemini")
            && record["driver"] == "acpRegistry"
            && record["displayName"] == "Gemini CLI"
            && record["config"]["source"] == "local"
            && record["config"]["commandPath"]
                .as_str()
                .is_some_and(|path| std::path::Path::new(path).ends_with("gemini"))
            && record["config"]["commandArgs"] == json!(["--acp", "--extensions", "none"])
        {
            records.remove("localGemini");
        }
        // An explicit map, including an empty one after removal, takes precedence on restart.
        if providers.as_object().is_some_and(|v| !v.is_empty())
            && state.preferences.get("providerInstances").is_none()
        {
            state.preferences["providerInstances"] = providers;
        }
    }

    pub(crate) fn provider_update_checks(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .preferences["enableProviderUpdateChecks"]
            != false
    }

    pub(crate) fn instances(&self) -> Value {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .preferences
            .get("providerInstances")
            .cloned()
            .unwrap_or_else(|| json!({}))
    }
    fn apply_preferences(&self, state: &mut Snapshot, next: Value) {
        if let Some(tx) = &self.preview_tunnel {
            let enabled = next["enablePreviewTunnel"] != false;
            tx.send_if_modified(|v| std::mem::replace(v, enabled) != enabled);
        }
        if next["promptSuggestionsEnabled"] == false
            || next["promptSuggestionModelSelection"]
                != state.preferences["promptSuggestionModelSelection"]
        {
            state.suggestions.clear();
        }
        state.preferences = next;
    }

    fn update_instance(&self, app: &App, input: &Value) -> Result<Value> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("Settings unavailable"))?;
        let mut delta = input["patch"].clone();
        let replacement = delta
            .as_object_mut()
            .context("Invalid patch")?
            .remove("providerInstances");
        ensure!(
            delta["enablePreviewTunnel"] != true || self.preview_tunnel.is_some(),
            "Preview tunnelling requires --preview-tunnel"
        );
        let mut next = patch(&state.preferences, &delta)?;
        let records = next
            .get("providerInstances")
            .cloned()
            .unwrap_or_else(|| json!({}));
        app.providers.update(
            &records,
            input.get("providerInstanceMutation"),
            replacement,
            |records| {
                next["providerInstances"] = records.clone();
                generators::save_preferences(&self.dir, &next)
            },
        )?;
        self.apply_preferences(&mut state, next);
        let result = self.public(&state);
        drop(state);
        self.notify();
        Ok(result)
    }
    pub(crate) fn skills(&self, project: &str, switches: &Value) -> (Skills, Skills) {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let prefs = &state.preferences;
        let mut defaults: Skills = prefs["disabledSkills"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|name| (name.to_lowercase(), name.to_owned()))
            .collect();
        apply_skills(
            &mut defaults,
            &prefs["projectSettingsOverrides"][project]["disabledSkills"],
            false,
        );
        let mut effective = defaults.clone();
        apply_skills(&mut effective, switches, true);
        (defaults, effective)
    }

    pub(crate) fn settlement(&self, project: &str) -> (Option<i64>, bool, bool) {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let root = &state.preferences;
        let setting = |key: &str| {
            root["projectSettingsOverrides"][project]
                .get(key)
                .or_else(|| root.get(key))
        };
        let days = setting("sidebarAutoSettleAfterDays").map_or(Some(7), Value::as_i64);
        (
            days,
            setting("sidebarAutoSettleOnMerge")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            setting("sidebarAutoSettleKeepPullRequests")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        )
    }

    pub(crate) fn dictation_model(&self) -> Value {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        [
            "speechPostProcessingModelSelection",
            "textGenerationModelSelection",
            "defaultModelSelection",
        ]
        .into_iter()
        .find_map(|key| {
            state
                .preferences
                .get(key)
                .filter(|value| value.is_object())
                .cloned()
        })
        .unwrap_or(Value::Null)
    }

    pub(crate) fn thread_title(&self, project: &str) -> (Option<Value>, String) {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let root = &state.preferences;
        let local = &root["projectSettingsOverrides"][project];
        let setting = |k: &str| local.get(k).unwrap_or(&root[k]);
        let configured = setting("textGenerationModelSelection");
        (
            configured.is_object().then(|| configured.clone()),
            setting("threadTitleInstructions")
                .as_str()
                .unwrap_or_default()
                .trim()
                .to_string(),
        )
    }

    pub(crate) fn review(&self, project: &str) -> Result<(Value, String)> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let root = &state.preferences;
        ensure!(
            root["reviewGuidesEnabled"] == true,
            "Review guides disabled"
        );
        let local = &root["projectSettingsOverrides"][project];
        let setting = |k: &str| local.get(k).unwrap_or(&root[k]);
        let model = [
            "reviewGuideModelSelection",
            "sourceControlWriterModelSelection",
            "textGenerationModelSelection",
            "defaultModelSelection",
        ]
        .into_iter()
        .map(setting)
        .find(|v| {
            v.is_object()
                && v["instanceId"]
                    .as_str()
                    .is_some_and(|id| root["textGenerators"].get(id).is_none())
        })
        .cloned()
        .unwrap_or(Value::Null);
        Ok((
            model,
            setting("reviewGuideInstructions")
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        ))
    }

    pub(crate) fn sync_project(&self, input: &Value, project: &Value) -> Result<()> {
        let id = project["id"].as_str().context("Missing project ID")?;
        let mut state = self
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("Preferences unavailable"))?;
        let mut next = state.preferences.clone();
        let mut row = next["projectSettingsOverrides"][id]
            .as_object()
            .cloned()
            .unwrap_or_default();
        if project["deletedAt"].is_string() {
            row.clear();
        } else {
            for (field, key) in [
                ("defaultModelSelection", "defaultModelSelection"),
                ("defaultThreadEnvMode", "defaultThreadEnvMode"),
                ("scripts", "defaultProjectScripts"),
                ("autoPull", "defaultAutoPull"),
            ] {
                if input.get(field).is_none() {
                    continue;
                }
                if project[field].is_null() {
                    row.remove(key);
                } else {
                    row.insert(key.to_owned(), project[field].clone());
                }
            }
        }
        if row.is_empty() {
            if let Some(entries) = next
                .get_mut("projectSettingsOverrides")
                .and_then(Value::as_object_mut)
            {
                entries.remove(id);
            }
        } else {
            next["projectSettingsOverrides"][id] = Value::Object(row);
        }
        if next != state.preferences {
            generators::save_preferences(&self.dir, &next)?;
            self.apply_preferences(&mut state, next);
            let _=self.events.send(Arc::new(json!({"version":1,"type":"settingsUpdated","payload":{"settings":self.public(&state)}})));
        }
        Ok(())
    }
    pub(crate) fn cleanup_deleted(&self) -> bool {
        self.state
            .lock()
            .is_ok_and(|s| s.preferences["storageCleanup"]["worktreeOnDelete"] == true)
    }

    pub(crate) fn require_connect_approval(&self) -> bool {
        self.state.lock().map_or(true, |s| {
            s.preferences["requireConnectDeviceApproval"] == true
        })
    }
    pub(crate) fn guests(&self) -> bool {
        self.state
            .lock()
            .is_ok_and(|s| s.preferences["guestSharingEnabled"] == true)
    }
    pub(crate) fn feedback_enabled(&self) -> bool {
        self.state
            .lock()
            .is_ok_and(|s| s.preferences["agentFeedback"]["mode"] != "off")
    }
    pub(crate) fn devices(&self, enabled: bool, onboarded: bool, agent: bool) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).devices =
            Some((enabled, onboarded, agent));
        self.notify();
    }

    pub(crate) fn allows_tool(&self, grant: &Value) -> bool {
        self.state.lock().is_ok_and(|state| {
            state.preferences["codexMcpToolApprovals"]
                .as_array()
                .is_some_and(|grants| grants.contains(grant))
        })
    }

    pub(crate) fn remember_tool(&self, grant: Value) -> Result<()> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("Preferences unavailable"))?;
        let mut next = state.preferences.clone();
        let grants = next
            .as_object_mut()
            .context("Invalid preferences")?
            .entry("codexMcpToolApprovals")
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .context("Invalid project approvals")?;
        if grants.contains(&grant) {
            return Ok(());
        }
        grants.push(grant);
        generators::save_preferences(&self.dir, &next)?;
        self.apply_preferences(&mut state, next);
        drop(state);
        self.notify();
        Ok(())
    }

    fn public(&self, state: &Snapshot) -> Value {
        let mut value = state.preferences.clone();
        if let Some(instances) = value
            .get_mut("providerInstances")
            .and_then(Value::as_object_mut)
        {
            instances.retain(|_, record| crate::provider::supported_instance(record));
        }
        generators::redact(&mut value);
        self.agent_servers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .expose(&mut value);
        value["enablePreviewTunnel"] =
            json!(self.preview_tunnel.as_ref().is_some_and(|tx| *tx.borrow()));
        if let Some((enabled, onboarded, agent)) = state.devices {
            value["enableDeviceSupport"] = json!(enabled);
            value["enableAgentDeviceAccess"] = json!(agent);
            value["deviceOnboardingCompleted"] = json!(onboarded);
        }
        if self.github.as_ref().is_some_and(|g| g.signed_in()) {
            value["sourceControlHosts"] = json!({"github":{"signIns":{"github.com":"[REDACTED]"}}});
        }
        value
    }
    pub(crate) fn notify(&self) {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let _=self.events.send(Arc::new(json!({"version":1,"type":"settingsUpdated","payload":{"settings":self.public(&state)}})));
    }
    pub fn config(&self, base: &Value) -> Value {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut result = base.clone();
        result["settings"] = self.public(&state);
        result["environmentThemes"] = json!(state.themes);
        result["observability"]["telemetry"] = telemetry::status(&state.preferences);
        result["observability"]["relayTracingAllowed"] = json!(false);
        result["keybindings"] = state.shortcuts.clone();
        result
    }

    fn execute(&self, method: &str, input: &Value) -> Result<Value> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("Preferences unavailable"))?;
        if method == "server.getSettings" {
            return Ok(self.public(&state));
        }
        if method == "server.updateSettings" {
            ensure!(
                input.get("providerInstanceMutation").is_none(),
                "Provider changes require startup configuration"
            );
            if input["patch"]
                == json!({"sourceControlHosts":{"github":{"signIns":{"github.com":""}}}})
            {
                self.github
                    .as_ref()
                    .context("GitHub App is not configured")?
                    .logout();
                drop(state);
                self.notify();
                return self.execute("server.getSettings", &Value::Null);
            }
            ensure!(
                input["patch"].as_object().is_some_and(|o| o
                    .keys()
                    .all(|k| !k.starts_with("defaultTheme")
                        && !k.starts_with("defaultAppearance")
                        && !k.starts_with("defaultSidebarRowLayout"))),
                "Use the theme service"
            );
            let mut delta = input["patch"].clone();
            let mut servers = self.agent_servers.lock().unwrap_or_else(|e| e.into_inner());
            let changes = servers
                .changes(&delta)
                .then(|| servers.update(&mut delta))
                .transpose()?;
            let next = patch(&state.preferences, &delta)?;
            ensure!(
                input["patch"]["enablePreviewTunnel"] != true || self.preview_tunnel.is_some(),
                "Preview tunnelling requires --preview-tunnel"
            );
            let changed = if let Some(raw) = changes {
                servers.replace(raw)?
            } else {
                false
            };
            drop(servers);
            if next != state.preferences || changed {
                if next != state.preferences {
                    generators::save_preferences(&self.dir, &next)?;
                    self.apply_preferences(&mut state, next);
                }
                let _=self.events.send(Arc::new(json!({"version":1,"type":"settingsUpdated","payload":{"settings":self.public(&state)}})));
            }
            return Ok(self.public(&state));
        }
        let next = keybindings::edit(&state.custom, input, method == "server.removeKeybinding")?;
        if next != state.custom {
            let resolved = keybindings::compile(&next)?;
            save(&self.dir.join("keybindings.json"), &json!(next))?;
            state.custom = next;
            state.shortcuts = resolved;
            let _=self.events.send(Arc::new(json!({"version":1,"type":"keybindingsUpdated","payload":{"keybindings":state.shortcuts,"issues":[]}})));
        }
        Ok(json!({"keybindings":state.shortcuts,"issues":[]}))
    }
}

pub fn handles(tag: &str) -> bool {
    matches!(
        tag,
        "server.getSettings"
            | "server.listTextGeneratorModels"
            | "server.checkSecretSource"
            | "secrets.storePasted"
            | "server.checkOtlpEndpoint"
            | "server.setTelemetryTier"
            | "server.updateSettings"
            | "server.upsertKeybinding"
            | "server.removeKeybinding"
    )
}

pub async fn call(
    app: &App,
    access: auth::Permissions,
    tag: String,
    input: Value,
) -> Result<Value, Value> {
    if tag == "secrets.storePasted" {
        return pasted::save(app, access, input).await;
    }
    if tag != "server.getSettings" && !access.settings_write {
        return Err(
            json!({"_tag":"EnvironmentAuthorizationError","requiredScope":auth::SETTINGS_WRITE,"message":"Settings are read-only."}),
        );
    }
    if matches!(
        tag.as_str(),
        "server.listTextGeneratorModels" | "server.checkSecretSource"
    ) {
        return generators::call(app, access, &tag, &input).await;
    }
    if tag == "server.checkOtlpEndpoint" {
        return Ok(telemetry::check(&input).await);
    }
    if tag == "server.setTelemetryTier" {
        let app = app.clone();
        return tokio::task::spawn_blocking(move || app.settings.set_telemetry(&input))
            .await
            .unwrap_or_else(|_| Err(telemetry::failed()));
    }
    let patch = &input["patch"];
    if let Some(mode) = patch["defaultRuntimeMode"].as_str()
        && mode != "approval-required"
    {
        let mut providers = app.providers.iter().peekable();
        if !access.providers_manage
            || providers.peek().is_none()
            || !providers.all(|p| p.supports_mode(mode))
        {
            return Err(
                json!({"_tag":"ServerSettingsError","settingsPath":app.settings.dir.join("settings.json"),"operation":"normalize"}),
            );
        }
    }
    if patch.get("requireConnectDeviceApproval").is_some() && !access.access_write {
        return Err(
            json!({"_tag":"EnvironmentAuthorizationError","requiredScope":"access:write","message":"Access management is restricted."}),
        );
    }
    if tag == "server.updateSettings"
        && !access.terminal_operate
        && (patch.get("defaultProjectScripts").is_some()
            || patch["projectSettingsOverrides"]
                .as_object()
                .is_some_and(|projects| {
                    projects
                        .values()
                        .any(|row| row.get("defaultProjectScripts").is_some())
                }))
    {
        return Err(
            json!({"_tag":"EnvironmentAuthorizationError","requiredScope":auth::TERMINAL_OPERATE,"message":"Project scripts require terminal access."}),
        );
    }
    if tag == "server.updateSettings"
        && (patch.get("telemetryTier").is_some() || patch.get("telemetryTierUpdatedAt").is_some())
    {
        return Err(telemetry::failed());
    }
    if tag == "server.updateSettings"
        && !access.providers_manage
        && (app
            .settings
            .agent_servers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .changes(patch)
            || patch.get("secretProviders").is_some()
            || generators::HOST_FIELDS.iter().any(|(field, token)| {
                patch[*field]
                    .as_array()
                    .is_some_and(|hosts| hosts.iter().any(|h| h[*token].is_object()))
            })
            || patch["textGenerators"].as_object().is_some_and(|map| {
                map.values()
                    .any(|v| v["apiKey"].is_object() || v["update"]["apiKey"].is_object())
            }))
    {
        return Err(generators::denied());
    }
    let error = if tag.ends_with("Settings") {
        json!({"_tag":"ServerSettingsError","settingsPath":app.settings.dir.join("settings.json"),"operation":if tag=="server.getSettings"{"read-file"}else{"normalize"}})
    } else {
        json!({"_tag":"KeybindingsConfigError","configPath":app.config["keybindingsConfigPath"],"detail":"Cannot save this shortcut or condition."})
    };
    let mutate = tag == "server.updateSettings"
        && (input.get("providerInstanceMutation").is_some()
            || patch.get("providerInstances").is_some());
    if mutate && !access.providers_manage {
        return Err(
            json!({"_tag":"EnvironmentAuthorizationError","requiredScope":auth::PROVIDERS_MANAGE,"message":"Provider management permission required."}),
        );
    }
    let _registry = if mutate {
        Some(app.registry.installs.lock().await)
    } else {
        None
    };
    let logout =
        tag == "server.updateSettings" && input["patch"].get("sourceControlHosts").is_some();
    let owner = app.clone();
    let result = tokio::task::spawn_blocking(move || {
        let sharing =
            tag == "server.updateSettings" && input["patch"].get("guestSharingEnabled").is_some();
        let _guard = sharing.then(|| {
            owner
                .guest_changes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
        });
        if sharing && !owner.settings.guests() {
            crate::guest::revoke_all(&owner)?;
        }
        let updated = if mutate {
            owner.settings.update_instance(&owner, &input)
        } else {
            owner.settings.execute(&tag, &input)
        }?;
        if sharing && !owner.settings.guests() {
            crate::guest::revoke_all(&owner)?;
        }
        Ok::<Value, anyhow::Error>(updated)
    })
    .await
    .map_err(|_| error.clone())?
    .map_err(|_| error)?;
    if logout {
        app.pr_refreshes.invalidate(app.git.as_ref()).await;
    }
    Ok(result)
}

fn layout(v: &Value) -> bool {
    let Some(map) = v.as_object() else {
        return false;
    };
    let mut ids = std::collections::HashSet::new();
    map.iter().all(|(line, values)| {
        matches!(line.as_str(), "top" | "middle" | "bottom" | "hidden")
            && values.as_array().is_some_and(|a| {
                a.len() <= 24
                    && a.iter().all(|item| {
                        let Some(key) = item.as_str() else {
                            return false;
                        };
                        let (id, form) = key.split_once(':').unwrap_or((key, ""));
                        let ok = match id {
                            "environment" | "branch" => matches!(form, "" | "compact" | "wide"),
                            "title" => line != "hidden" && matches!(form, "" | "truncate" | "wrap"),
                            "projectIcon" | "projectName" | "terminals" | "issues"
                            | "pullRequest" | "agents" | "subagents" | "time" | "spacer" => {
                                form.is_empty()
                            }
                            _ => false,
                        };
                        ok && (id == "spacer" || ids.insert(id))
                    })
            })
    }) && (map.is_empty() || ids.contains("title"))
}
impl Settings {
    pub(crate) fn theme(&self, p: &Value, write: bool) -> Result<Value> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut themes = state.themes.clone();
        let builtin = ["t3-code", "t3-chat", "grove", "ocean", "ember", "iris"];
        let id = p["themeId"].as_str();
        if let Some(theme) = p.get("theme") {
            let key = id.context("Choose a theme id")?;
            ensure!(
                write
                    && !builtin.contains(&key)
                    && !matches!(
                        key,
                        "system"
                            | "light"
                            | "dark"
                            | "t3-chat-dark"
                            | "t3-grove"
                            | "t3-ocean"
                            | "t3-ember"
                            | "t3-iris"
                    )
                    && (1..=48).contains(&key.len())
                    && !key.starts_with('-')
                    && key
                        .bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-'),
                "Invalid theme id"
            );
            let mut t = theme.clone();
            t["id"] = json!(key);
            ensure!(
                t.get("canvas").is_some()
                    || t.get("accent").is_some()
                    || t.get("colors").is_some()
                    || t.get("variants").is_some()
                    || t.get("css").is_some(),
                "Empty theme"
            );
            themes.retain(|v| v["id"] != key);
            themes.push(t);
            ensure!(themes.len() <= 64, "Theme limit");
        }
        if write {
            let stamp = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
            let mut patch_data = json!({});
            if let Some(key) = id {
                ensure!(
                    builtin.contains(&key) || themes.iter().any(|t| t["id"] == key),
                    "Unknown theme"
                );
                patch_data["defaultTheme"] = json!(if key == "t3-code" { "" } else { key });
                patch_data["defaultThemeSetAt"] = json!(stamp);
            }
            for (k, field) in [
                ("appearance", "defaultAppearance"),
                ("sidebarRowLayout", "defaultSidebarRowLayout"),
            ] {
                if let Some(v) = p.get(k) {
                    patch_data[field] = v.clone();
                    patch_data[format!("{field}SetAt")] = json!(stamp);
                }
            }
            ensure!(!patch_data.as_object().unwrap().is_empty(), "No changes");
            let next = patch(&state.preferences, &patch_data)?;
            if themes != state.themes {
                save(&self.dir.join("environment-themes.json"), &json!(themes))?;
            }
            generators::save_preferences(&self.dir, &next)?;
            if themes != state.themes {
                state.themes = themes;
                let _=self.events.send(Arc::new(json!({"version":1,"type":"environmentThemesUpdated","payload":{"themes":state.themes}})));
            }
            self.apply_preferences(&mut state, next);
        }
        let result = json!({"current":state.preferences["defaultTheme"].as_str().unwrap_or("t3-code"),"appearance":state.preferences["defaultAppearance"],"sidebarRowLayout":state.preferences["defaultSidebarRowLayout"],"builtIn":builtin,"themes":state.themes.iter().map(|theme|&theme["id"]).collect::<Vec<_>>(),"theme":state.themes.iter().find(|t|t["id"]==p["themeId"])});
        drop(state);
        if write {
            self.notify();
        }
        Ok(result)
    }
}

#[cfg(test)]
#[test]
fn project_approval_survives_restart_and_can_be_revoked() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let settings = Settings::open(dir.path(), None, false)?;
    let grant =
        json!({"projectId":"one","instanceId":"codex","server":"t3-code","tool":"preview_open"});
    assert!(
        settings
            .execute(
                "server.updateSettings",
                &json!({"patch":{"codexMcpToolApprovals":[grant]}})
            )
            .is_err()
    );
    settings.remember_tool(grant.clone())?;
    settings.remember_tool(grant.clone())?;
    drop(settings);
    let settings = Settings::open(dir.path(), None, false)?;
    assert!(settings.allows_tool(&grant));
    let mut other = grant.clone();
    other["projectId"] = json!("two");
    assert!(!settings.allows_tool(&other));
    assert_eq!(
        settings.execute("server.getSettings", &json!({}))?["codexMcpToolApprovals"],
        json!([grant])
    );
    settings.execute(
        "server.updateSettings",
        &json!({"patch":{"revokeCodexMcpToolApprovals":[grant]}}),
    )?;
    assert!(!Settings::open(dir.path(), None, false)?.allows_tool(&grant));
    Ok(())
}
