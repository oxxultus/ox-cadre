use crate::{App, auth};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    sync::{Mutex, mpsc},
    time::timeout,
};
use tokio_stream::wrappers::ReceiverStream;

const VERSION: &str = "2026.12.2";
const MINIMUM: [u32; 3] = [2026, 10, 3];
const LIMIT: u64 = 128 * 1024 * 1024;

struct Release {
    file: &'static str,
    sha256: &'static str,
    binary: &'static str,
}

// Keep the archive pins in sync with packages/shared/src/relayClient.ts.
// macOS publishes tarballs. Also pin the extracted file to check the installed client without executing it.
fn release() -> Option<Release> {
    let (file, sha256, binary) = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => (
            "cloudflared-darwin-arm64.tgz",
            "9a01239dc2fbdb1af4b7ea7230db612069ae2e6a2ca4466ee70e18b04b7156e3",
            Some("fc141a98e7ea45a691b9c5b72fde614b1e5f17bf4ae3e499084a8da6d6595082"),
        ),
        ("macos", "x86_64") => (
            "cloudflared-darwin-amd64.tgz",
            "f64432dc7b116f78f70853900cc2bb2fd8bc2d9b38acd704b23dcdce2cacfa97",
            Some("9baf2bba0c2d8e7cf4e78e7a452cd69a045d4c02d4b46e2267d2bb8e5230bbe7"),
        ),
        ("linux", "aarch64") => (
            "cloudflared-linux-arm64",
            "4dcab96c353485a9b7f3919c2762f2875560553469460c821a696b6f16e2d947",
            None,
        ),
        ("linux", "x86_64") => (
            "cloudflared-linux-amd64",
            "758796d8fdea3c095a6899865e50a7a80b99d12d63a6e0e881ac14dcb1da51c2",
            None,
        ),
        ("windows", "x86_64" | "aarch64") => (
            "cloudflared-windows-amd64.exe",
            "6957105acaf646bd45a85f651057bde93738a7124dc41d6324f8abfe530a7264",
            None,
        ),
        _ => return None,
    };
    Some(Release {
        file,
        sha256,
        binary: binary.unwrap_or(sha256),
    })
}

pub(crate) struct Client {
    root: PathBuf,
    override_path: Option<PathBuf>,
    lock: Mutex<()>,
}

fn failure(reason: &str, message: &str) -> Value {
    json!({"_tag":"RelayClientInstallFailedError","reason":reason,"message":message})
}
fn denied(scope: &str) -> Value {
    json!({"_tag":"EnvironmentAuthorizationError","requiredScope":scope,"message":"Relay client access is disabled."})
}
fn available(path: &Path, version: &str, source: &str) -> Value {
    json!({"status":"available","executablePath":path,"version":version,"source":source})
}
fn write_error(_: impl std::fmt::Display) -> Value {
    failure(
        "write_failed",
        "Cannot stage the relay client in the preview directory.",
    )
}
fn download_error(_: reqwest::Error) -> Value {
    failure(
        "download_failed",
        "Could not download the pinned relay client.",
    )
}
fn checksum_failure() -> Value {
    failure(
        "invalid_checksum",
        "Relay client checksum does not match the pinned release.",
    )
}

async fn version(path: &Path, root: &Path) -> Option<String> {
    let result = timeout(
        Duration::from_secs(5),
        tokio::process::Command::new(path)
            .arg("version")
            .env_clear()
            .current_dir(root)
            .kill_on_drop(true)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !result.status.success() {
        return None;
    }
    let text = std::str::from_utf8(&result.stdout).ok()?;
    let value = text
        .trim()
        .strip_prefix("cloudflared version ")?
        .split_whitespace()
        .next()?;
    let parts: [u32; 3] = value
        .split('.')
        .map(str::parse)
        .collect::<Result<Vec<_>, _>>()
        .ok()?
        .try_into()
        .ok()?;
    (parts >= MINIMUM).then(|| value.to_owned())
}

fn intact(path: &Path, sha256: &str) -> io::Result<bool> {
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || meta.len() > LIMIT {
        return Ok(false);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o122 != 0o100 {
            return Ok(false);
        }
    }
    let mut hash = Sha256::new();
    io::copy(&mut fs::File::open(path)?.take(LIMIT + 1), &mut hash)?;
    Ok(format!("{:x}", hash.finalize()) == sha256)
}

fn stage(root: &Path, asset: &Release, data: Vec<u8>) -> Result<tempfile::TempPath, Value> {
    let mut file = tempfile::Builder::new()
        .prefix(".relay-")
        .suffix(std::env::consts::EXE_SUFFIX)
        .tempfile_in(root)
        .map_err(write_error)?;
    if asset.file.ends_with(".tgz") {
        let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(data.as_slice()));
        let mut entries = archive.entries().map_err(write_error)?;
        let Some(Ok(mut entry)) = entries.next() else {
            return Err(checksum_failure());
        };
        if !entry.header().entry_type().is_file()
            || entry.size() > LIMIT
            || entry.path_bytes().as_ref() != b"cloudflared"
        {
            return Err(checksum_failure());
        }
        io::copy(&mut entry, file.as_file_mut()).map_err(write_error)?;
    } else {
        use std::io::Write;
        file.write_all(&data).map_err(write_error)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o700))
            .map_err(write_error)?;
    }
    file.as_file().sync_all().map_err(write_error)?;
    let path = file.into_temp_path();
    if !intact(&path, asset.binary).map_err(write_error)? {
        return Err(checksum_failure());
    }
    Ok(path)
}

type Event = Result<Value, Value>;
async fn progress(events: &mpsc::Sender<Event>, stage: &str) -> Result<(), Value> {
    events
        .send(Ok(json!({"type":"progress","stage":stage})))
        .await
        .map_err(|_| Value::Null)
}

impl Client {
    pub(crate) fn new(root: &Path, override_path: Option<PathBuf>) -> Self {
        Self {
            root: root.to_owned(),
            override_path,
            lock: Mutex::new(()),
        }
    }

    fn target(&self) -> PathBuf {
        self.root.join(format!(
            "cloudflared-{VERSION}-{}{}",
            std::env::consts::ARCH,
            std::env::consts::EXE_SUFFIX
        ))
    }

    async fn current(&self) -> Option<Value> {
        if let Some(path) = &self.override_path {
            return version(path, &self.root)
                .await
                .map(|v| available(path, &v, "override"));
        }
        let asset = release()?;
        let path = self.target();
        tokio::task::spawn_blocking(move || {
            intact(&path, asset.binary)
                .ok()?
                .then(|| available(&path, VERSION, "managed"))
        })
        .await
        .ok()?
    }

    pub(crate) async fn status(app: &App, access: auth::Permissions) -> Event {
        let client = app
            .relay
            .as_ref()
            .filter(|_| access.relay_read)
            .ok_or_else(|| denied(auth::RELAY_READ))?;
        Ok(client.local_status().await)
    }

    pub(crate) async fn local_status(&self) -> Value {
        let _guard = self.lock.lock().await;
        self.current().await.unwrap_or_else(||{
            if self.override_path.is_none() && release().is_none() {
                json!({"status":"unsupported","platform":std::env::consts::OS,"arch":std::env::consts::ARCH,"version":VERSION})
            }else{
                json!({"status":"missing","version":VERSION})
            }
        })
    }

    async fn install(&self, events: &mpsc::Sender<Event>) -> Event {
        progress(events, "checking").await?;
        let _guard = match self.lock.try_lock() {
            Ok(guard) => guard,
            Err(_) => {
                progress(events, "waiting_for_lock").await?;
                timeout(Duration::from_secs(30), self.lock.lock())
                    .await
                    .map_err(|_| {
                        failure(
                            "install_locked",
                            "Another relay installation is in progress.",
                        )
                    })?
            }
        };
        if let Some(value) = self.current().await {
            return Ok(value);
        }
        if self.override_path.is_some() {
            return Err(failure(
                "override_missing",
                "The specified relay client is missing or incompatible.",
            ));
        }
        let asset = release().ok_or_else(|| {
            failure(
                "unsupported_platform",
                "No relay client is available for this platform.",
            )
        })?;
        let path = self.target();
        if path.symlink_metadata().is_ok() {
            return Err(checksum_failure());
        }
        progress(events, "downloading").await?;
        let url = format!(
            "https://github.com/cloudflare/cloudflared/releases/download/{VERSION}/{}",
            asset.file
        );
        let mut reply = reqwest::Client::builder()
            .https_only(true)
            .timeout(Duration::from_secs(180))
            .redirect(reqwest::redirect::Policy::limited(4))
            .build()
            .map_err(download_error)?
            .get(url)
            .send()
            .await
            .map_err(download_error)?
            .error_for_status()
            .map_err(download_error)?;
        let mut data = Vec::new();
        let mut hash = Sha256::new();
        while let Some(chunk) = reply.chunk().await.map_err(download_error)? {
            if data.len() + chunk.len() > LIMIT as usize {
                return Err(failure(
                    "download_failed",
                    "Relay client exceeds the download limit.",
                ));
            }
            hash.update(&chunk);
            data.extend_from_slice(&chunk);
        }
        progress(events, "verifying").await?;
        if format!("{:x}", hash.finalize()) != asset.sha256 {
            return Err(checksum_failure());
        }
        progress(events, "installing").await?;
        let root = self.root.clone();
        let staged = tokio::task::spawn_blocking(move || stage(&root, &asset, data))
            .await
            .map_err(write_error)??;
        progress(events, "validating").await?;
        if version(&staged, &self.root).await.as_deref() != Some(VERSION) {
            return Err(failure(
                "validation_failed",
                "The staged relay client did not report the pinned version.",
            ));
        }
        progress(events, "activating").await?;
        staged.persist_noclobber(&path).map_err(write_error)?;
        Ok(available(&path, VERSION, "managed"))
    }
}

pub(crate) fn subscribe(app: App, access: auth::Permissions) -> ReceiverStream<Event> {
    let (tx, rx) = mpsc::channel(2);
    tokio::spawn(async move {
        let result = match &app.relay {
            Some(client) if access.relay_write => tokio::select! {
                biased;
                _=tx.closed()=>return,
                result=client.install(&tx)=>result.map(|status|json!({"type":"complete","status":status})),
            },
            _ => Err(denied(auth::RELAY_WRITE)),
        };
        let _ = tx.send(result).await;
    });
    ReceiverStream::new(rx)
}
