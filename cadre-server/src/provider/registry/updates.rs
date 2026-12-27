use super::*;
use cadre_provider_core::Process;
use semver::Version;
use std::process::Stdio;

struct NativeCli {
    executable: PathBuf,
    version: Version,
    release_url: String,
}

// An arbitrary configured command, a package-manager shim or a pinned Cadre binary must
// never become a host-level updater. Only accept the native installer's own release link.
async fn native_cli(provider: &Provider) -> Option<NativeCli> {
    let home = std::env::home_dir()?;
    let executable = &provider.command;
    let real = executable.canonicalize().ok()?;
    if provider.local_cli == Some(LocalCli::Antigravity)
        && real == home.join(".local/bin/agy")
        && executable == &real
    {
        let platform = match (std::env::consts::OS, std::env::consts::ARCH) {
            ("macos", "aarch64") => "darwin_arm64",
            ("macos", "x86_64") => "darwin_amd64",
            ("linux", "aarch64") => "linux_arm64",
            ("linux", "x86_64") => "linux_amd64",
            _ => return None,
        };
        let mut cmd = Process::command(&real, &provider.directory.join("work"), None).ok()?;
        cmd.kill_on_drop(true)
            .arg("--version")
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        let version = timeout(Duration::from_secs(5), cmd.output())
            .await
            .ok()?
            .ok()?;
        if !version.status.success() {
            return None;
        }
        return Some(NativeCli {
            executable: real,
            version: parse_version(std::str::from_utf8(&version.stdout).ok()?.trim()).ok()?,
            // Query only the version from the platform manifest. The CLI handles installation.
            release_url: format!(
                "https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests/{platform}.json"
            ),
        });
    }
    let (release, package) = if provider.use_local_codex_login
        && executable == &home.join(".local/bin/codex")
        && real.ends_with("bin/codex")
    {
        let dir = real.parent()?.parent()?;
        if dir.parent()? != home.join(".codex/packages/standalone/releases") {
            return None;
        }
        (
            dir.file_name()?.to_str()?.split_once('-')?.0,
            "@openai%2fcodex",
        )
    } else if provider.local_cli == Some(LocalCli::Claude)
        && executable == &home.join(".local/bin/claude")
        && real.parent()? == home.join(".local/share/claude/versions")
    {
        (real.file_name()?.to_str()?, "@anthropic-ai%2fclaude-code")
    } else {
        return None;
    };
    Some(NativeCli {
        version: Version::parse(release).ok()?,
        executable: real,
        release_url: format!("https://registry.npmjs.org/{package}/latest"),
    })
}

fn parse_version(raw: &str) -> Result<Version> {
    Ok(Version::parse(raw.trim_start_matches('v'))?)
}

pub(super) fn publish(
    provider: &Provider,
    current: &str,
    latest: &str,
    started: Option<&str>,
) -> Result<()> {
    let behind = parse_version(current)? < parse_version(latest)?;
    let now = setup::now();
    let mut pool = provider.lock()?;
    pool.setup.version_advisory = Some(json!({
        "status": if behind {"behind_latest"} else {"current"},
        "currentVersion":current, "latestVersion":latest, "updateCommand":null,
        "canUpdate":behind, "checkedAt":now, "message":null
    }));
    if let Some(started) = started {
        pool.setup.update_state = Some(json!({
            "status":"succeeded","startedAt":started,"finishedAt":now,"message":null,"output":null
        }));
    }
    pool.setup.publish(provider);
    Ok(())
}

async fn check_one(app: &App, provider: &Provider) -> Result<()> {
    let registry_version = provider.lock()?.setup.registry_version.clone();
    let (current, latest) = if let Some(cli) = native_cli(provider).await {
        let info = net::json(net::client()?.get(cli.release_url), MB).await?;
        (
            cli.version.to_string(),
            required(&info, "version")?.to_owned(),
        )
    } else if let Some(version) = registry_version {
        let records = app.settings.instances();
        let id = required(&records[&provider.instance]["config"], "agentId")?;
        let agent = app
            .registry
            .load(false)
            .await?
            .into_iter()
            .find(|a| a.summary["id"] == id)
            .context("Provider is not in the registry")?;
        (version, required(&agent.summary, "version")?.to_owned())
    } else {
        return Ok(());
    };
    let _guard = app.registry.installs.lock().await;
    let mut installed = provider.lock()?.setup.registry_version.clone();
    if installed.is_none() {
        installed = native_cli(provider).await.map(|c| c.version.to_string());
    }
    if !provider.retired.load(std::sync::atomic::Ordering::Acquire)
        && installed.as_ref() == Some(&current)
    {
        publish(provider, &current, &latest, None)?;
    }
    Ok(())
}

pub(crate) async fn check_updates(app: &App) -> Result<()> {
    let mut tasks = tokio::task::JoinSet::new();
    for provider in app.providers.iter() {
        let app = app.clone();
        tasks.spawn(async move { check_one(&app, &provider).await });
    }
    let mut failed = false;
    while let Some(result) = tasks.join_next().await {
        failed |= !matches!(result, Ok(Ok(())));
    }
    ensure!(!failed, "Some provider versions could not be verified");
    Ok(())
}

pub(super) async fn update_local(app: &App, input: &Value) -> Result<Value> {
    let provider = app
        .providers
        .get(required(input, "instanceId")?)
        .context("Unknown provider")?;
    ensure!(
        input["provider"] == provider.driver.name() && input.get("targetVersion").is_none(),
        "Unsupported update"
    );
    let _exclusive = provider.sessions.try_write()?;
    let cli = native_cli(&provider).await.context("No native installer")?;
    {
        let mut pool = provider.lock()?;
        let advisory = pool
            .setup
            .version_advisory
            .as_ref()
            .context("Check for updates first")?;
        ensure!(
            advisory["canUpdate"] == true && advisory["currentVersion"] == cli.version.to_string(),
            "Check for updates again"
        );
        ensure!(pool.running.is_empty(), "Provider in use");
        pool.idle.clear();
    }
    let started = setup::now();
    let mut cmd = Process::command(&cli.executable, &provider.directory.join("work"), None)?;
    cmd.arg("update")
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    ensure!(
        timeout(Duration::from_secs(180), cmd.status())
            .await??
            .success(),
        "Provider update failed"
    );
    let next = native_cli(&provider)
        .await
        .context("No updated distribution")?;
    ensure!(
        next.version > cli.version,
        "Installer left version unchanged"
    );
    let version = next.version.to_string();
    publish(&provider, &version, &version, Some(&started))?;
    Ok(json!({"providers":app.providers.snapshot()}))
}
