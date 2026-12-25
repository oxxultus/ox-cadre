//! Pinned Codex packages, matching CodexInstallation.ts. Never replace an executable on PATH.
use crate::{App, auth, rpc::ServiceReply};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tempfile::TempDir;
use tokio::{
    io::AsyncWriteExt,
    sync::{broadcast, oneshot},
};
use uuid::Uuid;

#[derive(Clone, Copy)]
struct Asset {
    version: &'static str,
    target: &'static str,
    sha256: &'static str,
    bytes: u64,
}

fn asset() -> Option<Asset> {
    Some(match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Asset {
            version: "0.166.0",
            target: "aarch64-apple-darwin",
            sha256: "55a440cb579f970abe7c79ab181e54b0ea4c419be99f333bbd868eebac9c21f0",
            bytes: 165951869,
        },
        ("macos", "x86_64") => Asset {
            version: "0.166.0",
            target: "x86_64-apple-darwin",
            sha256: "1cb65690230be5982c654ba2655e3a3b594dce9c55b780e78bfdfeff829d7ad9",
            bytes: 180076524,
        },
        ("linux", "aarch64") => Asset {
            version: "0.166.0",
            target: "aarch64-unknown-linux-musl",
            sha256: "7821b77dda2e6283fb1f63f3165177a271da8833e857cf673c6ca1c9db3bfcc6",
            bytes: 187370368,
        },
        ("linux", "x86_64") => Asset {
            version: "0.166.0",
            target: "x86_64-unknown-linux-musl",
            sha256: "1d44b28bc4ac9937d7d3532264baa68a507ce364956a0d4ebb856f331cdee254",
            bytes: 199694962,
        },
        ("windows", "aarch64") => Asset {
            version: "0.166.0",
            target: "aarch64-pc-windows-msvc",
            sha256: "9383152a72f97bb5dd148493c8214e4fed38d805aa2c3297cb3739f7f130becf",
            bytes: 187024318,
        },
        ("windows", "x86_64") => Asset {
            version: "0.166.0",
            target: "x86_64-pc-windows-msvc",
            sha256: "d559bb88e74d471265857b93b7f19bc250dae527673b9191b33534478093f6bc",
            bytes: 202589789,
        },
        _ => return None,
    })
}

fn command() -> &'static str {
    if cfg!(windows) {
        "bin/codex.exe"
    } else {
        "bin/codex"
    }
}

fn location(home: &Path, release: Asset) -> PathBuf {
    home.join(format!(
        "managed-codex-{}-{}",
        release.version, release.target
    ))
}

fn verify(dir: &Path, release: Asset) -> Result<PathBuf> {
    ensure!(
        dir.symlink_metadata()?.is_dir(),
        "Invalid managed directory"
    );
    let manifest: Value = crate::settings::read(&dir.join("codex-package.json"), Value::Null)?;
    ensure!(
        manifest["target"] == release.target
            && manifest["version"] == release.version
            && manifest["entrypoint"] == command(),
        "Unexpected Codex package"
    );
    for item in [
        command().to_owned(),
        format!("bin/codex-code-mode-host{}", std::env::consts::EXE_SUFFIX),
        format!("codex-path/rg{}", std::env::consts::EXE_SUFFIX),
    ] {
        let file = dir.join(item);
        ensure!(
            file.parent().unwrap().symlink_metadata()?.is_dir(),
            "Invalid package directory"
        );
        let meta = file.symlink_metadata()?;
        ensure!(
            meta.is_file() && meta.len() > 0,
            "Invalid package executable"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            ensure!(
                meta.permissions().mode() & 0o100 != 0,
                "Missing execute permission"
            );
        }
    }
    Ok(dir.join(command()))
}

pub(super) fn target(home: &Path) -> Result<PathBuf> {
    let release = asset().context("Codex is unavailable on this platform")?;
    let root = location(home, release);
    ensure!(
        !root.try_exists()? || installed(home).is_some(),
        "Invalid managed Codex installation"
    );
    Ok(root.join(command()))
}

pub(super) fn version() -> Option<&'static str> {
    asset().map(|a| a.version)
}

fn installed(home: &Path) -> Option<PathBuf> {
    let release = asset()?;
    let dir = location(home, release);
    let marker = dir.join(".cadre-sha256");
    let meta = marker.symlink_metadata().ok()?;
    if !dir.symlink_metadata().ok()?.is_dir()
        || !meta.is_file()
        || meta.len() != 64
        || fs::read_to_string(marker).ok()? != release.sha256
    {
        return None;
    }
    verify(&dir, release).ok()
}

fn managed(record: &Value) -> bool {
    record["driver"] == "codex" && record["config"]["setupMode"] == "managed"
}

struct State {
    snapshot: Value,
    stop: Option<oneshot::Sender<()>>,
}

pub(crate) struct Installer {
    home: PathBuf,
    state: Mutex<State>,
    events: broadcast::Sender<Arc<Value>>,
}

fn baseline(home: &Path) -> Value {
    let package = asset();
    let program = installed(home);
    json!({"driver":"codex","phase":"idle","operationId":null,"message":null,"downloadedBytes":0,
        "version":package.map(|a|a.version),"totalBytes":package.map(|a|a.bytes),
        "installedVersion":program.as_ref().and(package).map(|a|a.version),"executablePath":program,
        "source":program.as_ref().map(|_|"managed"),"canRemove":program.is_some()})
}

impl Installer {
    pub(crate) fn new(home: &Path) -> Self {
        Self {
            home: home.into(),
            state: Mutex::new(State {
                snapshot: baseline(home),
                stop: None,
            }),
            events: broadcast::channel(128).0,
        }
    }

    fn publish(&self, value: &Value) {
        let _ = self.events.send(Arc::new(value.clone()));
    }

    fn progress(&self, id: &str, phase: &str, bytes: u64) -> Result<()> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        ensure!(
            state.snapshot["operationId"] == id && state.stop.is_some(),
            "Stale operation"
        );
        state.snapshot["phase"] = json!(phase);
        state.snapshot["downloadedBytes"] = json!(bytes);
        self.publish(&state.snapshot);
        Ok(())
    }

    async fn prepare(&self, id: &str, release: Asset) -> Result<TempDir> {
        let staging = tempfile::Builder::new()
            .prefix(".codex-stage-")
            .tempdir_in(&self.home)?;
        let archive = staging.path().join("codex.tar.gz");
        let mut output = tokio::fs::File::create_new(&archive).await?;
        let url = format!(
            "https://github.com/openai/codex/releases/download/rust-v{}/codex-package-{}.tar.gz",
            release.version, release.target
        );
        let mut response = reqwest::Client::builder()
            .https_only(true)
            .timeout(Duration::from_secs(600))
            .redirect(reqwest::redirect::Policy::limited(4))
            .build()?
            .get(url)
            .send()
            .await?
            .error_for_status()?;
        ensure!(
            response.content_length().is_none_or(|v| v == release.bytes),
            "Unexpected release size"
        );
        let mut written = 0;
        let mut reported = 0;
        let mut hash = Sha256::new();
        while let Some(bytes) = response.chunk().await? {
            written += bytes.len() as u64;
            ensure!(written <= release.bytes, "Package too large");
            hash.update(&bytes);
            output.write_all(&bytes).await?;
            if written - reported >= 4 * 1024 * 1024 {
                self.progress(id, "downloading", written)?;
                reported = written;
            }
        }
        output.flush().await?;
        drop(output);
        ensure!(
            written == release.bytes && format!("{:x}", hash.finalize()) == release.sha256,
            "Codex package does not match the pinned checksum"
        );
        self.progress(id, "extracting", written)?;
        let staging = tokio::task::spawn_blocking(move || -> Result<_> {
            let root = staging.path().join("runtime");
            fs::create_dir(&root)?;
            super::registry::install::unpack(
                fs::File::open(&archive)?,
                &archive,
                &root,
                Path::new(command()),
            )?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                for name in ["bin/codex-code-mode-host", "codex-path/rg"] {
                    fs::set_permissions(root.join(name), fs::Permissions::from_mode(0o700))?;
                }
            }
            verify(&root, release)?;
            fs::write(root.join(".cadre-sha256"), release.sha256)?;
            Ok(staging)
        })
        .await??;
        self.progress(id, "verifying", written)?;
        let mut probe =
            tokio::process::Command::new(staging.path().join("runtime").join(command()));
        probe
            .env_clear()
            .env("HOME", staging.path())
            .env("CODEX_HOME", staging.path())
            .current_dir(staging.path())
            .arg("--version")
            .kill_on_drop(true)
            .stdin(std::process::Stdio::null());
        let check = tokio::time::timeout(Duration::from_secs(15), probe.output()).await??;
        ensure!(
            check.status.success()
                && String::from_utf8_lossy(&check.stdout)
                    .split_whitespace()
                    .any(|v| v == release.version),
            "Codex version verification failed"
        );
        Ok(staging)
    }
    async fn run(app: App, id: String, release: Asset, cancel: oneshot::Receiver<()>) {
        let installer = &app.installer;
        let prepared = tokio::select! {
            _=cancel=>return,
            out=installer.prepare(&id,release)=>out,
        };
        let _lock = app.registry.installs.lock().await;
        let mut state = installer.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.snapshot["operationId"] != id || state.stop.take().is_none() {
            return;
        }
        let result = prepared.and_then(|staging| {
            ensure!(
                app.settings
                    .instances()
                    .as_object()
                    .is_some_and(|rows| rows.values().any(managed)),
                "No managed Codex provider"
            );
            let dir = location(&installer.home, release);
            ensure!(!dir.try_exists()?, "Managed runtime already exists");
            fs::rename(staging.path().join("runtime"), dir)?;
            for agent in app.providers.iter() {
                if let Some(ready) = &agent.managed_codex {
                    ready.store(true, std::sync::atomic::Ordering::Release);
                    agent.lock()?.setup.publish(&agent);
                }
            }
            Ok(())
        });
        let mut snapshot = baseline(&installer.home);
        snapshot["operationId"] = json!(id);
        if result.is_ok() {
            snapshot["phase"] = json!("succeeded");
            snapshot["downloadedBytes"] = json!(release.bytes);
        } else {
            snapshot["phase"] = json!("failed");
            snapshot["message"] =
                json!("Could not download, verify or activate the pinned Codex release.");
        }
        state.snapshot = snapshot;
        installer.publish(&state.snapshot);
    }

    pub(crate) async fn call(
        &self,
        app: &App,
        access: auth::Permissions,
        tag: &str,
        input: &Value,
    ) -> Result<ServiceReply, Value> {
        let subscribe = tag == "provider.install.subscribe";
        if !subscribe && (!access.providers_manage || !app.providers.managed) {
            return Err(
                json!({"_tag":"EnvironmentAuthorizationError","requiredScope":auth::PROVIDERS_MANAGE,"message":"Provider management is disabled."}),
            );
        }
        let key = input["instanceId"].as_str().unwrap_or_default();
        let error = |detail: &str| json!({"_tag":"ProviderSetupError","operation":tag,"instanceId":key,"detail":detail});
        let _lock = app.registry.installs.lock().await;
        let records = app.settings.instances();
        if !app.providers.managed || !managed(&records[key]) {
            return Err(error("Choose a managed Codex provider first."));
        }
        let release =
            asset().ok_or_else(|| error("No managed Codex release for this platform."))?;
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        match tag {
            "provider.install.subscribe" => {
                return Ok((state.snapshot.clone(), Some(self.events.subscribe())));
            }
            "provider.install.start" => {
                if state.stop.is_some() || installed(&self.home).is_some() {
                    return Ok((state.snapshot.clone(), None));
                }
                let (stop, cancel) = oneshot::channel();
                let id = Uuid::new_v4().to_string();
                state.stop = Some(stop);
                state.snapshot = baseline(&self.home);
                state.snapshot["phase"] = json!("downloading");
                state.snapshot["operationId"] = json!(id);
                tokio::spawn(Self::run(app.clone(), id, release, cancel));
            }
            "provider.install.cancel" => {
                if !input["operationId"].is_string()
                    || input["operationId"] != state.snapshot["operationId"]
                {
                    return Err(error("This installation is no longer current."));
                }
                if let Some(stop) = state.stop.take() {
                    let _ = stop.send(());
                    state.snapshot["phase"] = json!("cancelled");
                }
            }
            "provider.install.remove" => {
                if state.stop.is_some() {
                    return Err(error("Cancel the installation first."));
                }
                let dir = location(&self.home, release);
                if dir
                    .try_exists()
                    .map_err(|_| error("Cannot inspect Codex package."))?
                {
                    let root = dir
                        .canonicalize()
                        .map_err(|_| error("Invalid managed directory."))?;
                    let within = |p: &Path| {
                        p.starts_with(&dir) || p.canonicalize().is_ok_and(|p| p.starts_with(&root))
                    };
                    if app.providers.iter().any(|agent| within(&agent.command))
                        || records.as_object().is_some_and(|rows| {
                            rows.values().any(|v| {
                                ["binaryPath", "commandPath"].iter().any(|k| {
                                    v["config"][*k]
                                        .as_str()
                                        .is_some_and(|p| within(Path::new(p)))
                                })
                            })
                        })
                    {
                        return Err(error(
                            "Disable managed Codex instances and remove custom paths to this runtime before removal.",
                        ));
                    }
                    if installed(&self.home).is_none() {
                        return Err(error("Refusing to remove an unrecognized package."));
                    }
                    let trash = tempfile::tempdir_in(&self.home)
                        .map_err(|_| error("Cannot stage removal."))?;
                    fs::rename(&dir, trash.path().join("runtime"))
                        .map_err(|_| error("Cannot remove the managed Codex package."))?;
                    tokio::task::spawn_blocking(move || drop(trash));
                }
                state.snapshot = baseline(&self.home);
            }
            _ => return Err(error("Unknown operation.")),
        }
        self.publish(&state.snapshot);
        Ok((state.snapshot.clone(), None))
    }
}
