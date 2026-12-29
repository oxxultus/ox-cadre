use super::*;
use clap::Args;

#[derive(Args)]
#[group(id = "ProviderOptions")]
pub struct Options {
    /// Allow settings administrators to configure local executables as agents.
    #[arg(long, requires = "editable")]
    pub manage_providers: bool,
    /// Register an installed Codex CLI from standard installation locations, without launching it.
    #[arg(long,requires="editable",conflicts_with_all=["acp_config","acp_command"])]
    discover_codex: bool,
    /// Reuse the host CLI's ChatGPT login only for the auto-discovered localCodex.
    #[arg(long, requires_all = ["discover_codex", "manage_providers"])]
    use_local_codex_login: bool,
    /// Discover standard Claude Code and Google CLIs and let them use their native sign-ins.
    #[arg(long, requires="manage_providers",conflicts_with_all=["acp_config","acp_command"])]
    use_local_cli_logins: bool,
    /// Absolute path to a trusted JSON array of provider instances.
    #[arg(long, requires = "editable")]
    acp_config: Option<PathBuf>,
    /// Absolute path to a trusted ACP v1 stdio agent. Disabled unless supplied.
    #[arg(long, requires = "editable")]
    acp_command: Option<PathBuf>,
    /// One literal argument to the agent. May be repeated.
    #[arg(long, requires = "acp_command")]
    acp_arg: Vec<String>,
    /// Instance id used by modelSelection (default local-acp).
    #[arg(long, requires = "acp_command")]
    acp_instance: Option<String>,
    /// Allowed agent model id. Repeat for multiple choices. Omit for ACP model discovery.
    #[arg(long, requires = "acp_command")]
    acp_model: Vec<String>,
    /// Allow agent-managed sign-in using an isolated home for this ACP instance.
    #[arg(long, requires = "acp_command")]
    acp_auth: bool,
    /// Absolute path to trusted MCP settings for this instance and its projects.
    #[arg(long, requires = "acp_command")]
    acp_mcp_config: Option<PathBuf>,
}

pub(super) fn installed_codex() -> Option<PathBuf> {
    installed_cli("codex")
}

pub(super) fn installed_cli(binary: &str) -> Option<PathBuf> {
    let name = format!("{binary}{}", std::env::consts::EXE_SUFFIX);
    let mut candidates = Vec::new();
    if let Some(home) = std::env::home_dir() {
        candidates.push(home.join(".local/bin").join(&name));
    }
    #[cfg(unix)]
    for dir in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"] {
        candidates.push(PathBuf::from(dir).join(&name));
    }
    #[cfg(windows)]
    if binary == "codex"
        && let Some(base) = std::env::var_os("APPDATA")
    {
        let arch = if cfg!(target_arch = "aarch64") {
            "arm64"
        } else {
            "x64"
        };
        let target = format!("{}-pc-windows-msvc", std::env::consts::ARCH);
        let npm = PathBuf::from(base).join("npm/node_modules/@openai");
        let pkg = format!("codex-win32-{arch}");
        for dir in [
            npm.join("codex/node_modules/@openai").join(&pkg),
            npm.join(&pkg),
            npm.join("codex"),
        ] {
            let vendor = dir.join("vendor").join(&target);
            candidates.push(vendor.join("codex").join(&name));
            candidates.push(vendor.join("bin").join(&name));
        }
    }
    candidates.into_iter().find(|path| {
        if !path.is_absolute() || !path.is_file() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            path.metadata()
                .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
        }
        #[cfg(not(unix))]
        {
            true
        }
    })
}
impl Options {
    pub fn build(
        self,
        dir: &Path,
        settings: Arc<crate::settings::Settings>,
        cli: Option<PathBuf>,
    ) -> Result<Instances> {
        let mut entries = Vec::new();
        let mut defaults = json!({});
        if self.discover_codex
            && let Some(command) = installed_codex()
        {
            if self.manage_providers {
                // Welcome edits discovered instances. Only operator-supplied entries stay fixed.
                defaults["localCodex"] = json!({"driver":"codex","displayName":"Codex","enabled":true,"config":{"setupMode":"existing"}});
            } else {
                entries.push(Entry {
                    driver: Driver::Codex,
                    instance_id: "localCodex".into(),
                    command,
                    args: Vec::new(),
                    models: Vec::new(),
                    auth: true,
                    chatgpt: false,
                    manage_sessions: false,
                    allow_workspace_write: false,
                    allow_auto_review: false,
                    allow_full_access: cfg!(target_os = "macos") && settings.turn_tools,
                    mcp_config: None,
                });
            }
        }
        if self.use_local_cli_logins {
            LocalCli::defaults(&mut defaults);
        }
        settings.default_providers(defaults, self.use_local_cli_logins);
        if let Some(command) = self.acp_command {
            entries.push(Entry {
                driver: Driver::AcpRegistry,
                instance_id: self.acp_instance.unwrap_or_else(|| "local-acp".into()),
                command,
                args: self.acp_arg,
                models: self.acp_model,
                auth: self.acp_auth,
                chatgpt: false,
                manage_sessions: false,
                allow_workspace_write: false,
                allow_auto_review: false,
                allow_full_access: false,
                mcp_config: self.acp_mcp_config,
            });
        }
        if let Some(path) = self.acp_config {
            ensure!(
                path.is_absolute()
                    && path.symlink_metadata()?.is_file()
                    && path.metadata()?.len() <= 1024 * 1024,
                "Expected a trusted ACP configuration file"
            );
            let additional: Vec<Entry> = serde_json::from_slice(&std::fs::read(path)?)?;
            ensure!(!additional.is_empty(), "Empty ACP configuration");
            entries.extend(additional);
        }
        entries.retain(|entry| {
            entry.driver != Driver::AcpRegistry
                || instances::is_agy(&entry.command)
                || (entry.instance_id == "devReplay"
                    && matches!(entry.args.as_slice(), [script] if Path::new(script).ends_with("scripts/dev-replay-agent.ts")))
        });
        ensure!(entries.len() <= 16, "Too many ACP instances");
        let mut seen = std::collections::HashSet::new();
        ensure!(
            entries
                .iter()
                .all(|e| seen.insert(e.instance_id.to_ascii_lowercase())),
            "Duplicate ACP instance id"
        );
        Instances::new(
            self.manage_providers,
            self.use_local_codex_login,
            self.use_local_cli_logins,
            dir,
            entries,
            environment::Sources(settings, cli),
        )
    }
}

impl Entry {
    pub(super) fn build(
        self,
        dir: &Path,
        config_events: broadcast::Sender<Arc<Value>>,
        catalog: Arc<Mutex<Vec<Value>>>,
        managed_codex: bool,
    ) -> Result<Provider> {
        ensure!(
            !self.manage_sessions || self.auth,
            "Session management requires an isolated instance"
        );
        ensure!(
            self.driver == Driver::Codex
                || !(self.allow_workspace_write
                    || self.allow_auto_review
                    || self.allow_full_access),
            "Additional access modes require Codex"
        );
        let runtime_modes = cadre_provider_core::RuntimeMode::ALL
            .into_iter()
            .filter(|mode| {
                use cadre_provider_core::RuntimeMode;
                match mode {
                    RuntimeMode::Supervised => true,
                    RuntimeMode::Edits => self.allow_workspace_write,
                    RuntimeMode::Auto => self.allow_auto_review,
                    RuntimeMode::Full => self.allow_full_access,
                }
            })
            .map(|mode| mode.id())
            .collect();
        ensure!(
            !self.chatgpt || self.driver == Driver::Codex,
            "Managed sign-in requires Codex"
        );
        if self.driver == Driver::ClaudeAgent {
            ensure!(
                !self.auth
                    && self.args.is_empty()
                    && !self.models.is_empty()
                    && self.mcp_config.is_none(),
                "Claude requires explicit models and no account, argument or MCP overrides"
            );
        }
        let program = self.command;
        if self.driver == Driver::Codex {
            ensure!(
                self.auth && self.args.is_empty(),
                "Codex requires isolated login and no custom arguments"
            );
        }
        ensure!(
            self.args.len() <= 256
                && self
                    .args
                    .iter()
                    .all(|arg| arg.len() <= 32768 && !arg.contains('\0')),
            "Invalid ACP arguments"
        );
        let installed = program.is_file();
        ensure!(
            program.is_absolute() && (installed || managed_codex),
            "Expected an absolute ACP executable path"
        );
        #[cfg(unix)]
        if installed {
            use std::os::unix::fs::PermissionsExt;
            ensure!(
                program.metadata()?.permissions().mode() & 0o111 != 0,
                "ACP command is not executable"
            );
        }
        let instance = self.instance_id;
        ensure!(
            instance.len() <= 64
                && instance.starts_with(|c: char| c.is_ascii_alphabetic())
                && instance
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')),
            "Invalid ACP instance id"
        );
        let models = self.models;
        ensure!(models.len() <= 512, "Too many models");
        for (i, model) in models.iter().enumerate() {
            ensure!(
                !model.is_empty()
                    && model.len() <= 512
                    && model.trim() == model
                    && !models[..i].contains(model),
                "Invalid or duplicate model"
            );
        }
        // Concurrent session/prompt is an agent extension, not a general ACP capability.
        let active_steering = match self.driver {
            Driver::Codex | Driver::ClaudeAgent => true,
            Driver::AcpRegistry => instances::is_agy(&program),
        };
        // Codex installers rotate the version-specific target of a stable CLI symlink.
        let command = if self.driver == Driver::Codex {
            program
        } else {
            program.canonicalize()?
        };
        let key = Sha256::digest(serde_json::to_vec(&(
            &command, &self.args, &instance, self.auth,
        ))?);
        let directory = dir.join(match self.driver {
            Driver::Codex if self.chatgpt => format!("chatgpt-{key:x}"),
            Driver::Codex => format!("codex-{key:x}"),
            Driver::ClaudeAgent => format!("claude-{key:x}"),
            Driver::AcpRegistry => format!("acp-{key:x}"),
        });
        let mut setup = setup::State::new(&directory, self.driver, self.auth, &models)?;
        if self.chatgpt {
            setup.load_profiles(&directory)?;
        }
        Ok(Provider {
            usage_allowed: true,
            use_local_codex_login: false,
            local_cli: None,
            active_steering,
            managed_codex: managed_codex.then(|| std::sync::atomic::AtomicBool::new(installed)),
            display_name: None,
            retired: Default::default(),
            driver: self.driver,
            mcp: mcp::Config::load(self.mcp_config)?,
            command,
            arguments: self.args,
            environment: Default::default(),
            instance,
            models,
            pool: Mutex::new(Pool {
                setup,
                ..Pool::default()
            }),
            directory,
            auth_enabled: self.auth,
            chatgpt: self.chatgpt,
            manage_sessions: self.manage_sessions,
            runtime_modes,
            catalog,
            config_events,
            sessions: Arc::default(),
            probe: tokio::sync::Mutex::new(()),
        })
    }
}
