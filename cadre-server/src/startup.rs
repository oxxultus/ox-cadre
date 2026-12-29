use super::*;
use clap::Parser;
use std::{
    io::{self, BufRead},
    net::Ipv4Addr,
};
#[derive(Parser)]
#[command(
    version,
    name = "cadre",
    about = "Cadre server. Use cadre connect --help for account commands.",
    after_help = "Commands: serve, dev, doctor, pair, auth pairing create, auth session issue, project add, thread start/send/show, connect, migrate-dev-db. Use cadre <command> --help for options."
)]
struct Args {
    #[command(flatten)]
    provider: provider::Options,
    #[command(flatten)]
    git: git::Options,
    /// Cadre home. Private runtime state is stored in the data subdirectory.
    #[arg(long, env = "CADRE_RUST_HOME", hide_env_values = true)]
    home_dir: PathBuf,
    /// Import an offline statev2.sqlite backup into an empty profile and exit.
    #[arg(long, conflicts_with_all = ["pair", "bootstrap_stdin"])]
    import_snapshot: Option<PathBuf>,
    /// Serve a production client directory or a trusted Cadre app.asar on the loopback port.
    #[arg(long)]
    web_root: Option<PathBuf>,
    /// Absolute path to an authenticated 1Password CLI for explicit secret references.
    #[arg(long, requires = "manage_providers")]
    onepassword_cli: Option<PathBuf>,
    /// Expose a trusted, existing local Expo Device Hub. No automatic installation.
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
    device_hub_port: Option<u16>,
    /// Opt into non-interactive SSH host checks using a trusted SSH executable.
    #[arg(long, requires = "editable")]
    device_ssh: Option<PathBuf>,
    /// Optional path to an operator-provided Expo CLI state file for account checks.
    #[arg(long, requires = "editable")]
    expo_state: Option<PathBuf>,
    /// Absolute path to a trusted adb for Android controls.
    #[arg(long, requires = "device_hub_port")]
    device_adb: Option<PathBuf>,
    /// Absolute path to xcrun for iOS simulator controls.
    #[arg(long, requires = "editable")]
    device_xcrun: Option<PathBuf>,
    /// Absolute path to the local agent-device CLI offered to enabled device sessions.
    #[arg(long, requires = "editable")]
    device_agent: Option<PathBuf>,
    /// Bind an available loopback port when zero.
    #[arg(long, default_value_t = 0)]
    port: u16,
    /// Allow thread changes in an isolated working copy of the preview database.
    #[arg(long)]
    editable: bool,
    /// Allow directory browsing, search and text reads in registered projects.
    #[arg(long)]
    files: bool,
    /// Allow an editor launcher, for example vscode=/absolute/path/to/code. Repeat per editor.
    #[arg(long, requires = "editable")]
    editor: Vec<String>,
    /// Allow saving text files in registered projects. Also enables --files.
    #[arg(long, requires = "editable")]
    file_write: bool,
    /// Enable local PTYs with this trusted shell's absolute path (runs as the server user).
    #[arg(long, requires = "editable")]
    terminal_shell: Option<PathBuf>,
    /// Allow terminal operators to open remote desktop previews on this machine's loopback ports.
    #[arg(long, requires = "terminal_shell")]
    preview_tunnel: bool,
    /// Allow authorized clients to install the pinned relay client. Does not open a tunnel.
    #[arg(long, requires = "editable")]
    manage_relay_client: bool,
    /// Enable environment enrollment for the primary local bootstrap session.
    #[arg(
        long,
        requires = "manage_relay_client",
        conflicts_with = "public_origin"
    )]
    connect_host: bool,
    /// Trust only this PEM CA when calling a private Connect relay.
    #[arg(long, requires = "connect_host")]
    connect_ca: Option<PathBuf>,
    /// Enroll this host using CLI login and the trusted CADRE_RELAY_URL.
    #[arg(long, value_enum, requires = "connect_host")]
    connect_account: Option<auth::connect::Mode>,
    /// Allow settings writers to connect Linear and Jira Cloud accounts in this preview home.
    #[arg(long, requires = "editable")]
    issue_trackers: bool,
    /// Use a trusted absolute path to cloudflared instead of installing a managed client.
    #[arg(long, requires = "manage_relay_client")]
    relay_client: Option<PathBuf>,
    /// Print the one-time pairing URL to the launching terminal.
    #[arg(
        long,
        conflicts_with = "bootstrap_stdin",
        required_unless_present_any = ["bootstrap_stdin", "import_snapshot"]
    )]
    pair: bool,
    /// Dedicated HTTPS origin on a trusted local reverse proxy. Requires the original Host and X-Forwarded-Proto: https.
    #[arg(long, requires = "pair", conflicts_with = "bootstrap_stdin", value_parser = parse_public_origin)]
    public_origin: Option<String>,
    /// Read one JSON line with desktopBootstrapToken and optional desktopReadinessSecret.
    #[arg(long)]
    bootstrap_stdin: bool,
    /// The desktop launcher owns stdin and keeps it open until shutdown.
    #[arg(long, requires = "bootstrap_stdin")]
    exit_on_stdin_close: bool,
    /// Accept private IPv4 route updates from the desktop parent.
    #[arg(long, requires = "exit_on_stdin_close")]
    desktop_network: bool,
    /// Accept the desktop's exact MagicDNS HTTPS origin on this Serve port.
    #[arg(long, requires = "exit_on_stdin_close", value_parser=clap::value_parser!(u16).range(1..))]
    desktop_serve_port: Option<u16>,
    /// Allow authorized update requests over the Electron parent pipes.
    #[arg(long, requires = "exit_on_stdin_close")]
    desktop_updates: bool,
    /// Give running providers private, per-turn MCP cards for file secrets, links and local feedback.
    #[arg(long, requires = "editable")]
    agent_requests: bool,
    /// Read existing Antigravity child sessions for this provider instance (instance=/absolute/profile).
    #[arg(long)]
    antigravity_profile: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Bootstrap {
    desktop_bootstrap_token: String,
    desktop_bootstrap_secret: Option<String>,
    desktop_readiness_secret: Option<String>,
    #[cfg(target_os = "macos")]
    desktop_browser_fd: Option<i32>,
    #[cfg(target_os = "macos")]
    desktop_browser_control_fd: Option<i32>,
}

pub(super) fn parse_public_origin(value: &str) -> Result<String, String> {
    let origin = value.strip_suffix('/').unwrap_or(value);
    if let Ok(parsed) = url::Url::parse(origin)
        && parsed.scheme() == "https"
        && parsed.host().is_some()
        && parsed.origin().ascii_serialization() == origin
    {
        return Ok(origin.to_owned());
    }
    Err("Expected a canonical HTTPS origin without a path, credentials, query or fragment".into())
}

fn bootstrap(pair: bool) -> Result<Bootstrap> {
    if pair {
        return Ok(Bootstrap {
            desktop_bootstrap_token: auth::random_token(),
            desktop_bootstrap_secret: None,
            desktop_readiness_secret: None,
            #[cfg(target_os = "macos")]
            desktop_browser_fd: None,
            #[cfg(target_os = "macos")]
            desktop_browser_control_fd: None,
        });
    }
    let mut bytes = Vec::new();
    use std::io::Read;
    io::stdin()
        .lock()
        .take(16385)
        .read_until(b'\n', &mut bytes)?;
    ensure!(bytes.len() <= 16384, "Bootstrap too large");
    let input: Bootstrap =
        serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("Invalid bootstrap"))?;
    ensure!(
        input.desktop_bootstrap_token.trim().len() >= 32
            && input
                .desktop_bootstrap_secret
                .as_ref()
                .is_none_or(|s| s.trim().len() >= 32)
            && input
                .desktop_readiness_secret
                .as_ref()
                .is_none_or(|s| s.trim().len() >= 32),
        "Missing or short bootstrap secret"
    );
    Ok(input)
}

pub(super) async fn run() -> Result<()> {
    let mut argv = std::env::args_os().skip(1);
    let first = argv.next();
    if first.as_deref() == Some(std::ffi::OsStr::new("mcp-catalog")) {
        println!("{}", crate::requests::mcp::catalog(true, true, true));
        return Ok(());
    }
    #[cfg(windows)]
    if first.as_deref() == Some(std::ffi::OsStr::new("__browser-pipe")) {
        return preview::launch_windows(argv);
    }
    if first.as_deref() == Some(std::ffi::OsStr::new("__read-worker")) {
        return speech::run_read_worker();
    }
    if first.as_deref() == Some(std::ffi::OsStr::new("__speech-worker")) {
        return speech::run_worker();
    }
    if first.as_deref() == Some(std::ffi::OsStr::new("connect")) {
        return connect::run().await;
    }
    if first.as_deref() == Some(std::ffi::OsStr::new("--cadre-codex-token")) {
        let dir = argv.next().context("Missing profile")?;
        let generation = argv
            .next()
            .and_then(|s| s.into_string().ok())
            .and_then(|s| Uuid::parse_str(&s).ok())
            .context("Missing generation")?;
        return provider::chatgpt::helper(dir.into(), generation)
            .await
            .map_err(|_| anyhow::anyhow!("ChatGPT sign-in required"));
    }
    let mut launch = match first.as_deref().and_then(|s| s.to_str()) {
        Some("dev") => Some(cli::launch(true)?),
        Some("serve" | "start") => Some(cli::launch(false)?),
        Some("auth" | "pair" | "doctor" | "thread" | "project") => {
            return cli::request().await;
        }
        Some("__ssh-helper") => return cli::ssh_helper().await,
        Some("migrate-dev-db") => return cli::import(),
        _ => None,
    };
    let args = match &mut launch {
        Some(l) => Args::parse_from(std::mem::take(&mut l.args)),
        None => Args::parse(),
    };
    let dir = args.home_dir.join("data");
    fs::create_dir_all(&dir)?;
    ensure!(
        dir.symlink_metadata()?.is_dir(),
        "Expected a dedicated Cadre data directory"
    );
    let dir = dir.canonicalize()?;
    let home = dir.parent().context("Missing Cadre home")?;
    let lock = fs::File::options()
        .create(true)
        .append(true)
        .open(dir.join("server.lock"))?;
    lock.try_lock()
        .context("Cannot acquire exclusive access to the Rust preview home")?;
    if let Some(source) = args.import_snapshot {
        store::Store::import(&dir, &source)?;
        println!("Imported workspace into {}", dir.display());
        return Ok(());
    }
    let input = bootstrap(args.pair)?;
    #[cfg(target_os = "macos")]
    let desktop_browser = if args.exit_on_stdin_close
        && args.editable
        && (input.desktop_browser_fd, input.desktop_browser_control_fd) == (Some(3), Some(4))
    {
        Some(preview::desktop::Pipes::inherit()?)
    } else {
        None
    };
    let updates = args.desktop_updates.then(updates::Desktop::new);
    let cli_routes = launch.as_mut().and_then(|l| l.routes.take());
    let remote = args.desktop_network || args.desktop_serve_port.is_some();
    let (tx, rx) = tokio::sync::watch::channel(direct::Routes::default());
    let reader = updates::Desktop::reader(updates.as_ref(), remote.then_some(tx));
    let parent = if args.exit_on_stdin_close {
        let (done, receiver) = tokio::sync::oneshot::channel();
        std::thread::Builder::new()
            .name("desktop-lifetime".into())
            .spawn(move || {
                use std::io::Read;
                if let Some(run) = reader {
                    run()
                } else {
                    let _ = io::stdin().read_exact(&mut [0]);
                }
                let _ = done.send(());
            })?;
        Some(receiver)
    } else {
        None
    };
    ensure!(
        args.relay_client.as_ref().is_none_or(|p| p.is_absolute()),
        "--relay-client requires an absolute path"
    );
    let mut store = if args.editable {
        store::Store::editable(&dir)
    } else {
        store::Store::open(&dir)
    }
    .context("Cannot open preview database")?;
    let terminals = args
        .terminal_shell
        .map(terminal::Manager::new)
        .transpose()?;
    let git = args.git.build(home)?;
    let mut settings = settings::Settings::open(
        &dir,
        git.as_ref().and_then(|g| g.sign_in.clone()),
        args.preview_tunnel,
    )?;
    settings.turn_tools = args.agent_requests && args.editable;
    let settings = Arc::new(settings);
    let profiles = home.join("providers");
    fs::create_dir_all(&profiles)?;
    ensure!(
        profiles.symlink_metadata()?.is_dir(),
        "Invalid providers directory"
    );
    let providers =
        args.provider
            .build(&profiles, settings.clone(), args.onepassword_cli.clone())?;
    store.recover_turns()?;
    let mut config = config(&dir, args.editable)?;
    if args.editable && cfg!(any(unix, windows)) {
        config["pastedSecretFiles"] = json!(true);
        if args.onepassword_cli.is_some() {
            config["secretRequestReferences"] = json!(args.agent_requests);
            config["pastedSecretReferences"] = json!(true);
            config["secretProviderSettings"] = json!(true);
        }
    }
    let preview = preview::Registry::new(
        args.bootstrap_stdin
            .then(|| home.join("config/client-settings.json")),
    );
    #[cfg(target_os = "macos")]
    let preview = preview.with_desktop(desktop_browser.as_ref());
    let caps = &mut config["environment"]["capabilities"];
    caps["providerInstallSources"] = providers.install_sources();
    // Workspace skills are returned by refreshProviders, never broadcast in the global config.
    caps["providerWorkspaceSnapshotsOnDemand"] = json!(true);
    if args.editable {
        caps["voiceTranscription"] = json!(speech::available());
        caps["cloudVoiceTranscription"] = json!(true);
        caps["voicePcm16"] = json!(true);
        caps["voiceM4a"] = json!("passthrough");
    }
    caps["serverBrowser"] = json!(preview.available() && args.editable);
    if args.bootstrap_stdin {
        caps["privateDesktopRoutes"] = json!(true);
    }
    caps["environmentThemes"] = json!(args.agent_requests);
    caps["agentFeedback"] = json!(args.agent_requests && cfg!(any(unix, windows)));
    caps["peerLinks"] = json!(args.editable && cfg!(any(unix, windows)));
    caps["mcpModeLimitHeader"] = caps["peerLinks"].clone();
    caps["linkFence"] = caps["peerLinks"].clone();
    caps["threadHandoffBlocked"] = json!(args.editable);
    caps["linkThreadStream"] = json!(args.editable);
    caps["previewTunnelSetting"] = json!(args.preview_tunnel);
    if updates.is_some() {
        caps["serverSelfUpdate"] = json!("desktop-managed")
    }
    caps["npmReleaseLookup"] = json!(true);
    if args.editable {
        advertise_editing(
            caps,
            terminals.is_some(),
            providers.managed,
            args.onepassword_cli.is_some(),
        );
    }
    if let Some(git) = &git {
        git.advertise(caps);
    }
    if args.issue_trackers {
        caps["issueTrackerAccounts"] = json!(true);
        caps["issues"] = json!(true);
        caps["issueLinkedThreads"] = json!(true);
    }
    let editors = editor::configure(args.editor)?;
    config["availableEditors"] = json!(editors.keys().collect::<Vec<_>>());
    if !providers.is_empty() || providers.managed {
        config["environment"]["capabilities"]["threadStop"] = json!(true);
        config["environment"]["capabilities"]["threadForceStop"] = json!(true);
    }
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, args.port)).await?;
    let port = listener.local_addr()?.port();
    let local = format!("http://127.0.0.1:{port}");
    let origin = args.public_origin.as_ref().unwrap_or(&local);
    let mut startup = json!({"editable":args.editable,"origin":origin,"environmentId":config["environment"]["environmentId"]});
    if args.public_origin.is_some() {
        startup["listen"] = json!(local);
    }
    if args.pair {
        startup["pairingUrl"] = json!(format!(
            "{origin}/pair#token={}",
            input.desktop_bootstrap_token
        ));
    }
    let file_write = args.file_write && cfg!(any(unix, windows));
    project::managed::configure(
        &mut config,
        home,
        args.editable,
        file_write && git.as_ref().is_some_and(|g| g.write),
    );
    let mut auth = auth::Auth::new(
        input.desktop_bootstrap_token,
        input.desktop_bootstrap_secret,
        port,
        args.public_origin.is_some(),
        auth::oauth::key(&dir, args.editable)?,
    );
    auth.dev_token = launch.as_mut().and_then(|l| l.dev_token.take());
    config["auth"] = auth.descriptor();
    ensure!(
        args.device_hub_port != Some(port),
        "Choose a separate device hub port"
    );
    if let Some(cli) = &args.onepassword_cli {
        ensure!(
            cli.is_absolute() && cli.is_file(),
            "Expected a trusted absolute 1Password CLI path"
        );
    }
    let providers = Arc::new(providers);
    let reserved = crate::provider::mcp::sharing::reservations(providers.clone(), settings.clone());
    let extensions = Arc::new(crate::extensions::Manager::open(home, reserved)?);
    if args.editable {
        let manager = extensions.clone();
        let providers = providers.clone();
        let settings = settings.clone();
        let scratch = home.join("scratch");
        store.on_project_created = Some(Box::new(move |id, root| {
            if root == scratch {
                return;
            }
            // Reserve reviewed MCP names before assigning plugin components.
            if let Err(error) = settings
                .agent_servers
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .initialize_project(id)
            {
                eprintln!("Could not apply project MCP defaults: {error}");
            }
            if let Err(error) = manager.initialize_project(id, root, &providers.snapshot()) {
                eprintln!("Could not apply project extension defaults: {error}");
            }
        }));
    }
    let app = Arc::new(Server {
        extensions,
        cli_key: auth::random_token(),
        dev_origin: launch.as_ref().and_then(|l| l.dev_origin.clone()),
        direct: Default::default(),
        port,
        cloud: args
            .connect_host
            .then(|| {
                auth::connect::Host::open(
                    &dir,
                    args.connect_ca.as_deref(),
                    port,
                    config["environment"]["environmentId"].as_str().unwrap(),
                )
            })
            .transpose()?,
        updates,
        native_profiles: native::profiles(args.antigravity_profile)?,
        requests: (args.agent_requests && cfg!(any(unix, windows)))
            .then(requests::Requests::default),
        peers: peers::Peers::new(origin, &dir, args.editable)?,
        onepassword_cli: args.onepassword_cli,
        devices: devices::Devices::new(
            &dir,
            &settings,
            args.device_hub_port,
            devices::DeviceTools {
                adb: args.device_adb,
                xcrun: args.device_xcrun,
                agent_cli: args.device_agent,
            },
            args.device_ssh,
            args.expo_state,
        )?,
        assets: assets::Assets::new(home, args.editable)?,
        pr_refreshes: Default::default(),
        clones: Default::default(),
        setup: Default::default(),
        installer: provider::install::Installer::new(&profiles),
        registry: provider::registry::Registry::new(&profiles),
        relay: args
            .manage_relay_client
            .then(|| relay::Client::new(&dir, args.relay_client)),
        trackers: args
            .issue_trackers
            .then(|| git::issues::trackers::Trackers::load(&dir))
            .transpose()?,
        preview,
        tunnel: preview::tunnel::Tunnel::new(port, args.device_hub_port),
        commands: Default::default(),
        widgets: tokio::sync::broadcast::channel(8).0,
        workflows: workflows::Engine::new(),
        scheduled: scheduled::Scheduler::new(origin.clone()),
        diagnostics: diagnostics::Diagnostics::new(dir.clone()),
        settings,
        speech: speech::Speech::new(&dir)?,
        started: chrono::Utc::now().to_rfc3339(),
        guest_media: Default::default(),
        guest_changes: Default::default(),
        guest_host: args
            .public_origin
            .as_deref()
            .filter(|_| args.web_root.is_some() && args.editable)
            .and_then(|s| s.strip_prefix("https://"))
            .map(str::to_owned),
        web_root: args.web_root.map(|r| web::validate(r, &dir)).transpose()?,
        files: args.files || file_write,
        file_write,
        saves: Default::default(),
        auth,
        readiness_secret: input.desktop_readiness_secret,
        config,
        store,
        providers,
        editors,
        agent_slots: Arc::new(Semaphore::new(8)),
        git,
        terminals,
        event_log_id: Uuid::new_v4().to_string(),
        sockets: Arc::new(Semaphore::new(32)),
        readers: Arc::new(Semaphore::new(4)),
    });
    #[cfg(target_os = "macos")]
    if let Some(pipes) = desktop_browser {
        pipes.run(Arc::downgrade(&app))?;
    }
    if args.editable && (args.public_origin.is_some() || args.bootstrap_stdin) {
        auth::dpop::restore(&app, &dir, args.bootstrap_stdin)?;
    }
    for agent in app
        .providers
        .iter()
        .filter(|agent| agent.uses_local_login())
    {
        tokio::spawn(async move {
            let _ = agent.refresh(false).await;
        });
    }
    if app.providers.managed {
        let server = Arc::downgrade(&app);
        tokio::spawn(async move {
            while let Some(app) = server.upgrade() {
                if app.settings.provider_update_checks() {
                    let _ = provider::registry::check_updates(&app).await;
                    provider::registry::recheck_antigravity(&app);
                }
                drop(app);
                tokio::time::sleep(std::time::Duration::from_secs(12 * 60 * 60)).await;
            }
        });
    }
    let _cli_listener = cli_routes.map(|routes| {
        let (tx, rx) = tokio::sync::watch::channel(routes);
        tokio::spawn(direct::monitor(app.clone(), port, rx, true, None));
        tx
    });
    if remote {
        tokio::spawn(direct::monitor(
            app.clone(),
            port,
            rx,
            args.desktop_network,
            args.desktop_serve_port,
        ));
    }
    if let Some(host) = &app.cloud {
        if let Some(mode) = args.connect_account {
            host.enroll(&app, mode).await?;
        }
        host.restore(&app)?
    }
    peers::handoff::recover(&app)?;
    assets::start_cleanup(&app);
    diagnostics::start(&app);
    if app.store.can_edit() && !app.settings.guests() {
        guest::revoke_all(&app)?;
    }
    crate::turn::delegation::remote::resume(&app)?;
    scheduled::start(&app);
    workflows::start(&app);
    git::watch::start(&app);
    crate::command::maintenance::start(&app);
    let server = Arc::downgrade(&app);
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(30));
        loop {
            tick.tick().await;
            let Some(app) = server.upgrade() else { break };
            app.auth.expire();
        }
    });
    #[cfg(unix)]
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let _runtime = if args.editable {
        Some(cli::publish(&dir, &app, &local)?)
    } else {
        None
    };
    if let Some(launch) = launch {
        if let Some(workspace) = launch.workspace {
            rpc::add_workspace(&app, workspace).await?;
        }
        let origin = launch.dev_origin.as_deref().unwrap_or(origin);
        if let Some(url) = startup["pairingUrl"].as_str()
            && let Some((_, token)) = url.split_once("#token=")
        {
            println!("pairingUrl: {origin}/pair#token={token}");
        }
    } else {
        println!("{startup}");
    }
    axum::serve(
        listener,
        routes(app.clone(), port, args.public_origin, None),
    )
    .with_graceful_shutdown(async move {
        tokio::select! {
            _=tokio::signal::ctrl_c()=>{},
            _=async{
                #[cfg(unix)]
                {terminate.recv().await;}
                #[cfg(not(unix))]
                std::future::pending::<()>().await;
            }=>{},
            _=async {
                match parent {
                    Some(done)=>{let _=done.await;},
                    None=>std::future::pending::<()>().await,
                }
            }=>{},
        }
    })
    .await?;
    if let Some(host) = &app.cloud
        && host.release().await.is_err()
    {
        eprintln!("Could not release the managed Connect tunnel.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_a_dedicated_https_origin_for_proxy_pairing() {
        assert_eq!(
            parse_public_origin("https://cadre.example:8443/").unwrap(),
            "https://cadre.example:8443"
        );
        for invalid in [
            "http://cadre.example",
            "https://user@cadre.example",
            "https://cadre.example/api",
            "https://cadre.example#token",
        ] {
            assert!(parse_public_origin(invalid).is_err());
        }
        assert!(
            Args::try_parse_from([
                "cadre-server",
                "--home-dir",
                "/unused",
                "--bootstrap-stdin",
                "--public-origin",
                "https://cadre.example"
            ])
            .is_err()
        );
    }

    #[test]
    fn retains_identity_across_restarts_and_refuses_to_replace_a_damaged_id() -> Result<()> {
        let home = tempfile::tempdir()?;
        let first = environment_id(home.path(), false)?;
        assert_eq!(environment_id(home.path(), false)?, first);
        assert_ne!(environment_id(home.path(), true)?, first);
        let path = home.path().join("environment-id");
        fs::write(&path, "")?;
        assert!(environment_id(home.path(), false).is_err());
        assert_eq!(fs::read_to_string(path)?, "");
        Ok(())
    }
}
