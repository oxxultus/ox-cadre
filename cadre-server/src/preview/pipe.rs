//! A fresh profile and private CDP pipes per server tab. No debug TCP listener.
use anyhow::{Context, Result, ensure};
#[cfg(unix)]
use command_fds::{CommandFdExt, FdMapping};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::Child,
    sync::mpsc,
};

#[cfg(unix)]
use tokio::net::UnixStream;
#[cfg(unix)]
type Writer = UnixStream;
#[cfg(windows)]
type Writer = tokio::process::ChildStdin;

pub(super) enum Source {
    Chrome(PathBuf),
    Desktop(super::desktop::Connection),
}
enum Transport {
    Chrome {
        child: Child,
        writer: Writer,
        reader: tokio::task::JoinHandle<()>,
    },
    Desktop(super::desktop::Writer),
}
pub(super) struct Browser {
    transport: Transport,
    events: mpsc::Receiver<Value>,
    session: String,
    sequence: u64,
    pub folder: tempfile::TempDir,
}

impl Browser {
    pub async fn new(binary: &Path) -> Result<Self> {
        let folder = tempfile::Builder::new()
            .prefix("cadre-preview-")
            .tempdir()?;
        let profile = folder.path().join("profile");
        #[cfg(unix)]
        let mut cmd = Command::new(binary);
        #[cfg(windows)]
        let mut cmd = {
            let mut command = Command::new(std::env::current_exe()?);
            command.arg("__browser-pipe").arg(binary);
            command
        };
        cmd.args([
            "--headless",
            "--force-device-scale-factor=2",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-sync",
            "--disable-extensions",
            "--disable-background-networking",
            "--disable-default-apps",
            "--disable-component-update",
            "--remote-debugging-pipe",
            "--password-store=basic",
            "--use-mock-keychain",
            "--mute-audio",
            "--disable-breakpad",
        ])
        .arg(format!("--user-data-dir={}", profile.display()))
        .arg("about:blank")
        .current_dir(folder.path())
        .stderr(Stdio::null());
        for (key, _) in std::env::vars_os() {
            let name = key.to_string_lossy().to_ascii_uppercase();
            let common = matches!(
                name.as_str(),
                "HOME"
                    | "PATH"
                    | "USER"
                    | "LANG"
                    | "TMPDIR"
                    | "XDG_RUNTIME_DIR"
                    | "LC_ALL"
                    | "DISPLAY"
                    | "WAYLAND_DISPLAY"
                    | "XAUTHORITY"
            );
            let windows = cfg!(windows)
                && matches!(
                    name.as_str(),
                    "SYSTEMROOT"
                        | "WINDIR"
                        | "TEMP"
                        | "TMP"
                        | "USERPROFILE"
                        | "LOCALAPPDATA"
                        | "APPDATA"
                        | "PROGRAMDATA"
                        | "PROGRAMFILES"
                        | "PROGRAMFILES(X86)"
                        | "SYSTEMDRIVE"
                        | "USERNAME"
                );
            if !common && !windows {
                cmd.env_remove(key);
            }
        }
        let (process, reader, writer) = connect(cmd)?;
        let (tx, events) = mpsc::channel(16);
        let reader = tokio::spawn(async move {
            let mut pipe = BufReader::new(reader);
            loop {
                let mut bytes = Vec::new();
                if (&mut pipe)
                    .take(16 * 1024 * 1024)
                    .read_until(0, &mut bytes)
                    .await
                    .is_err()
                    || bytes.pop() != Some(0)
                {
                    break;
                }
                let Ok(event) = serde_json::from_slice(&bytes) else {
                    break;
                };
                if tx.send(event).await.is_err() {
                    break;
                }
            }
        });
        let mut browser = Self {
            transport: Transport::Chrome {
                child: process,
                writer,
                reader,
            },
            events,
            session: String::new(),
            sequence: 0,
            folder,
        };
        tokio::time::timeout(Duration::from_secs(15), browser.initialize()).await??;
        Ok(browser)
    }
    pub async fn connect(source: Source) -> Result<Self> {
        let mut link = match source {
            Source::Chrome(binary) => return Self::new(&binary).await,
            Source::Desktop(link) => link,
        };
        link.ready.wait_for(|attached| *attached).await?;
        let mut browser = Self {
            transport: Transport::Desktop(link.writer),
            events: link.events,
            session: String::new(),
            sequence: 0,
            folder: tempfile::Builder::new().prefix("cadre-guest-").tempdir()?,
        };
        browser
            .request(
                "Target.setAutoAttach",
                json!({"autoAttach":true,"flatten":true,"waitForDebuggerOnStart":false}),
            )
            .await?;
        loop {
            let packet = browser.next().await?;
            if packet["method"] == "Target.attachedToTarget"
                && packet["params"]["targetInfo"]["type"] == "page"
            {
                browser.session = packet["params"]["sessionId"]
                    .as_str()
                    .context("No page session")?
                    .to_owned();
                break;
            }
        }
        browser.request("Page.enable", json!({})).await?;
        Ok(browser)
    }
    pub fn desktop(&self) -> Option<&super::desktop::Writer> {
        if let Transport::Desktop(link) = &self.transport {
            Some(link)
        } else {
            None
        }
    }
    async fn initialize(&mut self) -> Result<()> {
        let pages = self.request("Target.getTargets", json!({})).await?;
        let page = pages["targetInfos"]
            .as_array()
            .and_then(|v| v.iter().find(|p| p["type"] == "page"))
            .context("No page")?;
        let attach = self
            .request(
                "Target.attachToTarget",
                json!({"targetId":page["targetId"],"flatten":true}),
            )
            .await?;
        self.session = attach["sessionId"]
            .as_str()
            .context("Cannot attach")?
            .to_owned();
        self.request("Page.enable", json!({})).await?;
        self.request("Runtime.enable", json!({})).await?;
        self.request(
            "Runtime.addBinding",
            json!({"name":"reportSelect","executionContextName":"cadre-select"}),
        )
        .await?;
        self.request(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({"source":include_str!("select.js"),"worldName":"cadre-select"}),
        )
        .await?;
        self.request(
            "Page.setInterceptFileChooserDialog",
            json!({"enabled":true}),
        )
        .await?;
        let downloads = self.downloads();
        tokio::fs::create_dir_all(&downloads).await?;
        self.request(
            "Browser.setDownloadBehavior",
            json!({"behavior":"allowAndName","downloadPath":downloads,"eventsEnabled":true}),
        )
        .await?;
        Ok(())
    }
    pub fn downloads(&self) -> PathBuf {
        self.folder.path().join("downloads")
    }
    pub async fn send(&mut self, method: &str, params: Value) -> Result<u64> {
        let session = if method.starts_with("Browser.") || method.starts_with("Target.") {
            String::new()
        } else {
            self.session.clone()
        };
        self.send_to(&session, method, params).await
    }
    pub(super) async fn send_to(
        &mut self,
        session: &str,
        method: &str,
        params: Value,
    ) -> Result<u64> {
        self.sequence += 1;
        let mut packet = json!({"id":self.sequence,"method":method,"params":params});
        if !session.is_empty() {
            packet["sessionId"] = json!(session);
        }
        let writer = match &mut self.transport {
            Transport::Desktop(link) => {
                tokio::time::timeout(Duration::from_secs(5), link.send(&packet)).await??;
                return Ok(self.sequence);
            }
            Transport::Chrome { writer, .. } => writer,
        };
        let mut bytes = serde_json::to_vec(&packet)?;
        bytes.push(0);
        tokio::time::timeout(Duration::from_secs(5), writer.write_all(&bytes)).await??;
        Ok(self.sequence)
    }
    pub(super) async fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        let seq = self.send(method, params).await?;
        loop {
            let mut packet = self.next().await?;
            if packet["id"] == seq {
                ensure!(
                    packet.get("error").is_none(),
                    "Browser command failed: {method}"
                );
                return Ok(packet["result"].take());
            }
        }
    }
    pub async fn next(&mut self) -> Result<Value> {
        self.events.recv().await.context("Browser closed")
    }
    pub async fn close(&mut self) {
        if self.desktop().is_some() {
            return;
        }
        let _ = self.send("Browser.close", json!({})).await;
        let Transport::Chrome { child, .. } = &mut self.transport else {
            return;
        };
        if tokio::time::timeout(Duration::from_secs(2), child.wait())
            .await
            .is_err()
        {
            let _ = child.kill().await;
        }
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        if let Transport::Chrome { reader, .. } = &self.transport {
            reader.abort()
        }
    }
}

#[cfg(unix)]
fn connect(mut cmd: Command) -> Result<(Child, UnixStream, Writer)> {
    let (parent, child) = std::os::unix::net::UnixStream::pair()?;
    parent.set_nonblocking(true)?;
    let reader = UnixStream::from_std(parent.try_clone()?)?;
    let writer = UnixStream::from_std(parent)?;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .fd_mappings(vec![
            FdMapping {
                parent_fd: child.try_clone()?.into(),
                child_fd: 3,
            },
            FdMapping {
                parent_fd: child.into(),
                child_fd: 4,
            },
        ])?;

    let child = tokio::process::Command::from(cmd)
        .kill_on_drop(true)
        .spawn()?;
    Ok((child, reader, writer))
}

#[cfg(windows)]
fn connect(mut cmd: Command) -> Result<(Child, tokio::process::ChildStdout, Writer)> {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW);
    let mut child = tokio::process::Command::from(cmd)
        .kill_on_drop(true)
        .spawn()?;
    let reader = child.stdout.take().context("Missing browser output")?;
    let writer = child.stdin.take().context("Missing browser input")?;
    Ok((child, reader, writer))
}

// Keep inheritable CDP handles in a dedicated launcher. Concurrent terminal and agent
// spawns in the host must never inherit a browser's control channel.
#[cfg(windows)]
pub(crate) fn launch_windows(mut args: impl Iterator<Item = std::ffi::OsString>) -> Result<()> {
    use std::os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    };
    use windows_sys::Win32::{
        Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation},
        System::{
            JobObjects::*,
            Threading::{CREATE_NO_WINDOW, GetCurrentProcess},
        },
    };
    let binary = PathBuf::from(args.next().context("Missing browser binary")?);
    ensure!(
        binary.is_absolute() && binary.is_file(),
        "Invalid browser binary"
    );
    let read = std::io::stdin().as_raw_handle();
    let write = std::io::stdout().as_raw_handle();
    let job = unsafe {
        let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        ensure!(!handle.is_null(), "Cannot allocate browser job");
        let job = OwnedHandle::from_raw_handle(handle);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if SetInformationJobObject(
            handle,
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&limits).cast(),
            std::mem::size_of_val(&limits) as u32,
        ) == 0
            || AssignProcessToJobObject(handle, GetCurrentProcess()) == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        for handle in [read, write] {
            if SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) == 0 {
                return Err(std::io::Error::last_os_error().into());
            }
        }
        job
    };
    // Closing this last handle also terminates the launcher. Let Windows close it at process exit.
    std::mem::forget(job);
    let status = Command::new(binary)
        .arg(format!(
            "--remote-debugging-io-pipes={},{}",
            read as usize, write as usize
        ))
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;

    ensure!(status.success(), "Chromium exited unexpectedly");
    Ok(())
}
