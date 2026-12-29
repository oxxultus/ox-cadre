//! Local, explicitly configured provider instance. Launching a model is never a health check.
mod config;
mod dispatch;
pub(crate) use dispatch::launch_notice;
mod commands;
mod execution;
mod text;
mod thread;
mod title;

pub use config::Options;
use config::{installed_cli, installed_codex};
pub(crate) use dispatch::{
    Launcher, deliver, dispatch, dispatch_forward, dispatch_scheduled, dispatch_watch,
    dispatch_workflow, normalize_launch, preflight, recover,
};
pub(crate) use thread::{Stop, force_stop, forget_thread, with_workspace_change};
pub(crate) mod account;
pub(crate) mod apps;
pub(crate) mod claude;
pub(crate) mod environment;
pub(crate) mod history;
pub(crate) mod install;
mod instances;
mod local_cli;
use local_cli::LocalCli;
pub(crate) mod mcp;
pub(crate) mod registry;
pub(crate) use instances::{Instances, supported_instance};
mod delivery;
mod selection;
mod session;
mod setup;
use crate::{
    App,
    command::{allow_only, required},
    detail,
    turn::{self, Job, Progress},
};
use anyhow::{Context, Result, ensure};
use cadre_provider_core::{Decision, End, PromptEvent, PromptRequest};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use session::{Driver, Session};
pub use setup::call;
pub(crate) use setup::chatgpt;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{RwLock, broadcast, mpsc, oneshot},
    time::{Instant, timeout},
};

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Entry {
    #[serde(default)]
    driver: Driver,
    instance_id: String,
    command: PathBuf,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    models: Vec<String>,
    #[serde(default)]
    auth: bool,
    #[serde(default)]
    chatgpt: bool,
    #[serde(default)]
    manage_sessions: bool,
    #[serde(default)]
    allow_workspace_write: bool,
    #[serde(default)]
    allow_auto_review: bool,
    #[serde(default)]
    allow_full_access: bool,
    mcp_config: Option<PathBuf>,
}

struct LiveSession {
    client: Session,
    routes: mcp::Routes,
    server_revision: u64,
    extension_versions: Vec<String>,
    requests: Option<crate::requests::Session>,
}
type CachedSession = Arc<tokio::sync::Mutex<Option<LiveSession>>>;
struct Idle {
    client: CachedSession,
    supports_load: bool,
    switches: Value,
    disabled_skills: Vec<String>,
    model: String,
    mode: cadre_provider_core::RuntimeMode,
    reasoning: bool,
    suggestions: bool,
    since: Instant,
}

struct PendingApproval {
    key: String,
    answer: oneshot::Sender<Decision>,
    project_grant: Option<Value>,
}

#[derive(Default)]
struct Pool {
    setup: setup::State,
    limits_pending: bool,
    next_limits_read: Option<Instant>,
    steering: HashMap<String, mpsc::Sender<cadre_provider_core::SteerInput>>,
    workflow_stops: HashMap<String, mpsc::Sender<claude::StopRequest>>,
    idle: HashMap<String, Idle>,
    running: HashMap<String, oneshot::Sender<()>>,
    approvals: HashMap<String, PendingApproval>,
    // Keep the forced stop available while a cooperative cancellation drains.
    workers: HashMap<String, tokio::task::AbortHandle>,
}

pub struct Provider {
    usage_allowed: bool,
    pub(crate) use_local_codex_login: bool,
    local_cli: Option<LocalCli>,
    active_steering: bool,
    managed_codex: Option<std::sync::atomic::AtomicBool>,
    display_name: Option<String>,
    retired: std::sync::atomic::AtomicBool,
    driver: Driver,
    mcp: mcp::Config,
    command: PathBuf,
    arguments: Vec<String>,
    environment: environment::Environment,
    instance: String,
    models: Vec<String>,
    pool: Mutex<Pool>,
    directory: PathBuf,
    pub auth_enabled: bool,
    chatgpt: bool,
    manage_sessions: bool,
    runtime_modes: Vec<&'static str>,
    config_events: broadcast::Sender<Arc<Value>>,
    catalog: Arc<Mutex<Vec<Value>>>,
    sessions: Arc<RwLock<()>>,
    probe: tokio::sync::Mutex<()>,
}

pub(crate) fn capabilities(app: &App) -> Value {
    let providers=app.providers.iter().filter(|p|p.installed()).filter_map(|p|{
        let d=p.lock().ok()?.setup.descriptor(&p);
        Some(json!({"providerInstanceId":p.instance,"driverKind":p.driver.name(),"models":d["models"],"runtimeModes":p.runtime_modes}))
    }).collect::<Vec<_>>();
    json!({"providers":providers,"isolation":["shared","worktree"]})
}
pub(crate) fn driver_name(app: &App, instance: &str) -> Option<&'static str> {
    find(app, instance).map(|agent| agent.driver.name())
}
pub(super) fn find(app: &App, instance: &str) -> Option<Arc<Provider>> {
    app.providers.get(instance)
}
fn thread_provider(app: &App, id: &str) -> Result<Option<Arc<Provider>>> {
    let thread = detail::thread(&*app.store.connection()?, id)?;
    Ok(find(app, required(&thread, "providerInstanceId")?))
}

impl Provider {
    fn display_label(&self) -> &str {
        let label = self
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.instance);
        if self.driver == Driver::Codex
            && self.instance == "localCodex"
            && label.eq_ignore_ascii_case("localCodex")
        {
            "Codex"
        } else {
            label
        }
    }
    pub(crate) fn uses_local_login(&self) -> bool {
        self.use_local_codex_login || self.local_cli.is_some()
    }
    fn installed(&self) -> bool {
        self.managed_codex
            .as_ref()
            .is_none_or(|v| v.load(std::sync::atomic::Ordering::Acquire))
    }
    async fn connect(&self, cwd: &Path, interactive: bool) -> Result<Session> {
        self.connect_for_prompt(
            cwd,
            interactive,
            false,
            cadre_provider_core::RuntimeMode::Supervised,
        )
        .await
    }

    fn steering(&self, session: Option<&Session>) -> turn::Steering {
        if !self.active_steering {
            return turn::Steering::Off;
        }
        match self.driver {
            Driver::ClaudeAgent => turn::Steering::Images,
            Driver::Codex if session.is_none() => turn::Steering::Images,
            _ if session.is_some_and(Session::supports_images) => turn::Steering::Images,
            _ => turn::Steering::Text,
        }
    }

    async fn connect_for_prompt(
        &self,
        cwd: &Path,
        interactive: bool,
        suggestions: bool,
        mode: cadre_provider_core::RuntimeMode,
    ) -> Result<Session> {
        ensure!(self.installed(), "Install managed Codex first");
        let home = self.directory.join("home");
        let environment = self.environment.resolve().await?;
        if self.local_cli.is_some() {
            ensure!(
                environment.is_empty(),
                "Local login requires the default environment"
            );
            if !self.local_login_current().await? {
                return Err(cadre_provider_core::AuthRequired.into());
            }
        }
        if self.driver == Driver::ClaudeAgent {
            return Ok(Session::Claude(claude::Claude::new(
                &self.command,
                home,
                environment,
                if self.local_cli.is_some() {
                    claude::Account::Local
                } else if self.environment.sources.is_none() {
                    claude::Account::Startup
                } else {
                    claude::Account::Isolated
                },
            )));
        }
        if self.driver == Driver::Codex {
            if self.use_local_codex_login
                && environment.is_empty()
                && !home.join("auth.json").try_exists()?
                && !home.join("config.toml").try_exists()?
            {
                return Ok(Session::Codex(
                    cadre_codex::Session::connect_with_local_login(
                        &self.command,
                        cwd,
                        &home,
                        &self.directory.join("work"),
                    )
                    .await?,
                ));
            }
            let config = if self.chatgpt {
                chatgpt::config(&self.directory)?
            } else {
                Vec::new()
            };
            return Ok(Session::Codex(
                cadre_codex::Session::connect_with_environment(
                    &self.command,
                    cwd,
                    &home,
                    &config,
                    &environment,
                )
                .await?,
            ));
        }
        let mut arguments = self.arguments.clone();
        if self.local_cli == Some(LocalCli::Antigravity) {
            arguments.push(local_cli::antigravity_flag(mode)?.to_owned());
        }
        cadre_acp::Session::connect(
            &self.command,
            &arguments,
            &environment,
            cwd,
            (self.auth_enabled && self.local_cli.is_none()).then_some(home.as_path()),
            interactive && self.local_cli.is_none(),
            suggestions,
        )
        .await
        .map(Session::Acp)
    }

    fn binding(&self, job: &Job, epoch: &str) -> Result<String> {
        self.workspace_binding(&job.project, &job.model, &job.cwd, epoch)
    }

    pub(crate) fn workspace_binding(
        &self,
        project: &str,
        model: &str,
        cwd: &str,
        epoch: &str,
    ) -> Result<String> {
        let identity =
            serde_json::to_vec(&(&self.command, &self.arguments, &self.instance, model, cwd))?;
        let mut digest = Sha256::new();
        digest.update(identity);
        if self.driver == Driver::Codex {
            digest.update(b"codex-app-server");
        }
        self.mcp.binding(project, &mut digest)?;
        if self.auth_enabled {
            if self.local_cli.is_some() {
                digest.update(b"mac-cli");
            } else {
                digest.update(b"isolated-auth");
            }
            digest.update(epoch);
        }
        Ok(format!("{:x}", digest.finalize()))
    }
}

pub(crate) async fn isolated_text(
    app: &App,
    mut selection: Value,
    prompt: String,
    purpose: &'static str,
    schema: &Value,
) -> Result<(Value, String)> {
    if selection.is_null() {
        let mut available = app.providers.iter().filter(|p| p.installed());
        let mut codex = available.clone().filter(|p| p.driver == Driver::Codex);
        let agent = if let Some(first) = codex.next() {
            ensure!(codex.next().is_none(), "Select a text generation model");
            first
        } else {
            let first = available.next().context("No configured text generator")?;
            ensure!(available.next().is_none(), "Select a text generation model");
            first
        };
        selection = json!({"instanceId":agent.instance,"model":agent.models.first().map_or("default",String::as_str)});
    }
    let agent =
        find(app, required(&selection, "instanceId")?).context("Unknown text generation model")?;
    let _permit = app.agent_slots.clone().try_acquire_owned()?;
    let _lease = agent.sessions.clone().try_read_owned()?;
    let model = required(&selection, "model")?;
    ensure!(
        agent.models.is_empty() || agent.models.iter().any(|m| m == model),
        "Model disabled"
    );
    let cwd = tempfile::tempdir()?;
    let mut client = agent.connect(cwd.path(), false).await?;
    match &mut client {
        Session::Codex(c) => selection["model"] = json!(c.ephemeral(cwd.path(), model).await?),
        Session::Claude(c) => c.open_text(cwd.path(), model).await?,
        Session::Acp(c) => c.open(cwd.path(), model, None, &[]).await?,
    }
    client
        .select_options(&crate::command::model_options(&selection)?)
        .await?;
    let usage_id = format!("{purpose}:{}", uuid::Uuid::new_v4());
    let send = |tx| async move {
        if let Session::Codex(c) = &mut client {
            return c
                .prompt_with_schema(
                    vec![json!({"type":"text","text":prompt})],
                    tx,
                    false,
                    &Value::Null,
                    schema,
                )
                .await;
        }
        let text = if schema.is_null() {
            prompt
        } else {
            format!(
                "{prompt}\nReturn only a JSON object matching this schema, without Markdown.\n{schema}"
            )
        };
        client
            .prompt(
                vec![json!({"type":"text","text":text})],
                tx,
                false,
                &Value::Null,
            )
            .await
    };
    let text = text::generate(send, schema, purpose == "agent-room", |usage| {
        crate::diagnostics::usage::record_generation(app, &usage_id, usage)
    })
    .await?;
    if purpose == "agent-room" {
        agent.schedule_limits();
    }
    Ok((selection, text))
}

pub(crate) fn validate_model(app: &App, selection: &Value, mode: &str) -> Result<()> {
    let agent = find(app, required(selection, "instanceId")?).context("Unknown ACP provider")?;
    ensure!(agent.installed(), "Install managed Codex first");
    ensure!(agent.supports_mode(mode), "Unsupported runtime mode");
    ensure!(
        agent
            .lock()?
            .setup
            .allows(&agent.models, required(selection, "model")?),
        "Unavailable model"
    );
    Ok(())
}
