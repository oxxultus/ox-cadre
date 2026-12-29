//! A tab has one Electron guest. Only the parent process can attach it or end login mode.
use super::*;
use tokio::sync::{mpsc, watch};

pub(super) type Commands = mpsc::Sender<Value>;

#[derive(Default)]
pub(super) struct Page {
    ready: watch::Sender<bool>,
    packets: Option<mpsc::Sender<Value>>,
}

pub(super) struct Connection {
    pub ready: watch::Receiver<bool>,
    pub events: mpsc::Receiver<Value>,
    pub writer: Writer,
}

pub(super) struct Writer {
    commands: Commands,
    thread: String,
    tab: String,
}

impl Page {
    pub fn connect(&mut self, commands: Commands, thread: &str, tab: &str) -> Connection {
        let (tx, events) = mpsc::channel(64);
        self.packets = Some(tx);
        Connection {
            ready: self.ready.subscribe(),
            events,
            writer: Writer {
                commands,
                thread: thread.to_owned(),
                tab: tab.to_owned(),
            },
        }
    }
}
impl Writer {
    pub async fn send(&self, packet: &Value) -> Result<()> {
        self.commands.send(json!({"type":"cdp","threadId":self.thread,"tabId":self.tab,"message":packet.to_string()})).await.context("Desktop browser disconnected")
    }
    pub fn size(&self, width: u32, height: u32) {
        let _=self.commands.try_send(json!({"type":"viewerSize","threadId":self.thread,"tabId":self.tab,"size":{"width":width,"height":height}}));
    }
}
impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self
            .commands
            .try_send(json!({"type":"release","threadId":self.thread,"tabId":self.tab}));
    }
}

#[cfg(any(test, target_os = "macos"))]
impl Registry {
    fn desktop_event(&self, event: Value) {
        let (Some(id), Some(thread)) = (event["tabId"].as_str(), event["threadId"].as_str()) else {
            return;
        };
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(slot) = state
            .tabs
            .iter()
            .position(|v| v["threadId"] == thread && v["tabId"] == id)
        else {
            return;
        };
        let Some(page) = state.native.get_mut(id) else {
            return;
        };
        match event["type"].as_str() {
            Some("attached") => {
                page.ready.send_replace(true);
            }
            Some("detached") => {
                page.ready.send_replace(false);
                page.packets = None;
                state.browsers.remove(id);
            }
            Some("loginMode") => {
                let Some(active) = event["active"].as_bool() else {
                    return;
                };
                if active {
                    page.packets = None;
                    state.browsers.remove(id);
                }
                let tab = &mut state.tabs[slot];
                tab["loginMode"] = json!(active);
                tab["updatedAt"] = json!(Utc::now());
                let copy = tab.clone();
                self.emit(&mut state, &copy, json!({"type":"resized"}));
            }
            Some("cdp") => {
                if let Some(target) = &page.packets
                    && let Some(raw) = event["message"].as_str()
                    && let Ok(packet) = serde_json::from_str(raw)
                    && target.try_send(packet).is_err()
                {
                    // Never lose a command response or stall another tab behind a slow reader.
                    page.packets = None;
                    state.browsers.remove(id);
                }
            }
            _ => {}
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) use mac::Pipes;

#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use std::{
        fs::File,
        io::{BufRead, BufReader, Read, Write},
        os::fd::FromRawFd,
        sync::Weak,
        thread,
    };
    pub(crate) struct Pipes {
        input: File,
        output: File,
        commands: Commands,
        rx: mpsc::Receiver<Value>,
    }

    impl Registry {
        pub(crate) fn with_desktop(mut self, pipes: Option<&Pipes>) -> Self {
            self.desktop = pipes.map(|p| p.commands.clone());
            self
        }
    }
    impl Pipes {
        pub(crate) fn inherit() -> Result<Self> {
            fn take(fd: i32) -> Result<File> {
                // Only take the two explicitly inherited descriptors, never a Rust runtime fd.
                // Stop later child processes from inheriting the browser control channel.
                unsafe {
                    ensure!(
                        libc::fcntl(fd, libc::F_GETFD) == 0
                            && libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) == 0,
                        "Missing desktop browser pipe"
                    );
                    Ok(File::from_raw_fd(fd))
                }
            }
            let (commands, rx) = mpsc::channel(128);
            Ok(Self {
                input: take(3)?,
                output: take(4)?,
                commands,
                rx,
            })
        }
        pub(crate) fn run(self, app: Weak<crate::Server>) -> Result<()> {
            let Self {
                input,
                mut output,
                mut rx,
                ..
            } = self;
            thread::Builder::new()
                .name("browser-commands".into())
                .spawn(move || {
                    while let Some(packet) = rx.blocking_recv() {
                        if writeln!(output, "{packet}").is_err() {
                            break;
                        }
                    }
                })?;
            thread::Builder::new()
                .name("browser-events".into())
                .spawn(move || {
                    let mut input = BufReader::new(input);
                    let mut line = Vec::new();
                    while let Ok(n) = input
                        .by_ref()
                        .take(68 * 1024 * 1024)
                        .read_until(b'\n', &mut line)
                    {
                        if n == 0 || line.last() != Some(&b'\n') {
                            break;
                        }
                        let Some(host) = app.upgrade() else { break };
                        if let Ok(value) = serde_json::from_slice(&line) {
                            host.preview.desktop_event(value)
                        }
                        line.clear();
                    }
                    if let Some(host) = app.upgrade() {
                        let mut state =
                            host.preview.state.lock().unwrap_or_else(|e| e.into_inner());
                        state.browsers.clear();
                        state.native.clear();
                    }
                })?;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn login_disconnects_only_the_matching_guest_and_requires_a_fresh_connection() {
        let registry = Registry::new(None);
        let (tx, _) = mpsc::channel(4);
        let mut connection = {
            let mut state = registry.state.lock().unwrap();
            state.tabs.push(json!({"threadId":"a","tabId":"tab"}));
            state
                .native
                .entry("tab".to_owned())
                .or_default()
                .connect(tx.clone(), "a", "tab")
        };
        let login = |thread: &str, active| {
            registry.desktop_event(
                json!({"threadId":thread,"tabId":"tab","type":"loginMode","active":active}),
            )
        };
        login("b", true);
        assert!(!connection.events.is_closed());
        login("a", true);
        assert!(connection.events.is_closed());
        login("b", false);
        assert_eq!(registry.state.lock().unwrap().tabs[0]["loginMode"], true);
        login("a", false);
        assert_eq!(registry.state.lock().unwrap().tabs[0]["loginMode"], false);
        assert!(connection.events.try_recv().is_err());
    }
}
