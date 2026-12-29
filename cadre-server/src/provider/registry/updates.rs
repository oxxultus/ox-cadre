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
    if provider.retired.load(std::sync::atomic::Ordering::Acquire) {
        return Ok(());
    }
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
    let registry_version = provider.lock()?.setup.registry_version.clone();
    let installed = match registry_version {
        Some(version) if version == current => version,
        Some(_) => return Ok(()),
        None => native_cli(provider)
            .await
            .context("Cannot verify CLI version")?
            .version
            .to_string(),
    };
    publish(provider, &installed, &latest, None)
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

const CHECK_AGAIN: &str = "Check for provider updates again before installing.";
const BUSY: &str = "This provider is busy. Wait for its active work to finish and retry.";
const UNAVAILABLE: &str = "Could not verify the installed CLI. Check its installation.";
const STATE_ERROR: &str = "Provider state unavailable.";

struct ReleaseCheck {
    observed: Version,
    latest: Version,
    can_update: bool,
}

impl ReleaseCheck {
    fn cached(provider: &Provider) -> Option<Self> {
        let pool = provider.lock().ok()?;
        let advisory = pool.setup.version_advisory.as_ref()?;
        Some(Self {
            observed: parse_version(advisory["currentVersion"].as_str()?).ok()?,
            latest: parse_version(advisory["latestVersion"].as_str()?).ok()?,
            can_update: advisory["canUpdate"] == true,
        })
    }

    fn action(&self, installed: &Version) -> UpdateAction {
        if installed >= &self.latest {
            UpdateAction::Current
        } else if self.can_update && installed == &self.observed {
            UpdateAction::Install
        } else {
            UpdateAction::Recheck
        }
    }
}

#[derive(Debug, PartialEq)]
enum UpdateAction {
    Current,
    Recheck,
    Install,
}

// agy may replace itself in the background shortly after the first account probe.
// Re-read the local executable once without starting a session or polling the feed.
pub(crate) fn recheck_antigravity(app: &App) {
    let Some(provider) = app.providers.get("localGoogle") else {
        return;
    };
    if provider.local_cli != Some(LocalCli::Antigravity)
        || ReleaseCheck::cached(&provider).is_none_or(|check| !check.can_update)
    {
        return;
    }
    let server = Arc::downgrade(app);
    let provider = Arc::downgrade(&provider);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(30)).await;
        let (Some(app), Some(provider)) = (server.upgrade(), provider.upgrade()) else {
            return;
        };
        if !app.settings.provider_update_checks() {
            return;
        }
        let _guard = app.registry.installs.lock().await;
        if let Some(check) = ReleaseCheck::cached(&provider)
            && check.can_update
            && let Some(cli) = native_cli(&provider).await
            && cli.version != check.observed
        {
            let _ = publish(
                &provider,
                &cli.version.to_string(),
                &check.latest.to_string(),
                None,
            );
        }
    });
}

pub(super) async fn update_local(app: &App, input: &Value) -> Result<Value, &'static str> {
    let provider = input["instanceId"]
        .as_str()
        .and_then(|id| app.providers.get(id))
        .ok_or("Choose an installed provider.")?;
    if input["provider"] != provider.driver.name() || input.get("targetVersion").is_some() {
        return Err("This installation does not support the requested update.");
    }
    let started = setup::now();
    let cli = native_cli(&provider).await.ok_or(UNAVAILABLE)?;
    let check = ReleaseCheck::cached(&provider).ok_or(CHECK_AGAIN)?;
    let latest = check.latest.to_string();
    // A self-update needs no exclusive lease and must not evict a conversation.
    match check.action(&cli.version) {
        UpdateAction::Current => {
            publish(&provider, &cli.version.to_string(), &latest, Some(&started))
                .map_err(|_| STATE_ERROR)?;
            return Ok(json!({"providers":app.providers.snapshot()}));
        }
        UpdateAction::Recheck => {
            publish(&provider, &cli.version.to_string(), &latest, None).map_err(|_| STATE_ERROR)?;
            return Err(CHECK_AGAIN);
        }
        UpdateAction::Install => {}
    }
    let _exclusive = provider.sessions.try_write().map_err(|_| BUSY)?;
    {
        let mut pool = provider.lock().map_err(|_| STATE_ERROR)?;
        if provider.retired.load(std::sync::atomic::Ordering::Acquire) || !pool.running.is_empty() {
            return Err(BUSY);
        }
        pool.idle.clear();
    }
    let mut cmd = Process::command(&cli.executable, &provider.directory.join("work"), None)
        .map_err(|_| UNAVAILABLE)?;
    cmd.arg("update")
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let result = timeout(Duration::from_secs(180), cmd.status()).await;
    let next = native_cli(&provider).await.ok_or(UNAVAILABLE)?;
    let reached = next.version >= check.latest;
    publish(
        &provider,
        &next.version.to_string(),
        &latest,
        reached.then_some(started.as_str()),
    )
    .map_err(|_| STATE_ERROR)?;
    if !reached {
        return Err(match result {
            Err(_) => "The CLI update timed out. Check for updates again.",
            Ok(Err(_)) => "Could not start the CLI updater. Check its installation.",
            Ok(Ok(status)) if !status.success() => {
                "The CLI updater failed. Check for updates and retry."
            }
            _ => "The CLI is still below the requested version. Check for updates and retry.",
        });
    }
    Ok(json!({"providers":app.providers.snapshot()}))
}

#[test]
fn self_updates_between_check_and_click_do_not_run_the_installer() {
    let check = ReleaseCheck {
        observed: Version::new(1, 6, 4),
        latest: Version::new(1, 6, 6),
        can_update: true,
    };
    assert_eq!(check.action(&check.observed), UpdateAction::Install);
    assert_eq!(check.action(&Version::new(1, 6, 5)), UpdateAction::Recheck);
    assert_eq!(check.action(&check.latest), UpdateAction::Current);
    assert_eq!(check.action(&Version::new(1, 7, 0)), UpdateAction::Current);
}
