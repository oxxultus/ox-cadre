use super::{Key, State};
use anyhow::{Context, Result, ensure};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    path::Path,
    sync::{Mutex, Weak},
};
use tokio::sync::mpsc;
use uuid::Uuid;

pub(super) struct Process {
    pub id: Uuid,
    pub pid: u32,
    pub master: Box<dyn MasterPty + Send>,
    pub input: mpsc::Sender<Vec<u8>>,
    #[cfg(unix)]
    tasks: Vec<tokio::task::AbortHandle>,
    child: Option<Box<dyn Child + Send + Sync>>,
}

impl Process {
    pub fn start(
        shell: &Path,
        cwd: &Path,
        size: PtySize,
        env: &BTreeMap<String, String>,
        unset: &std::collections::BTreeSet<String>,
        state: Weak<Mutex<State>>,
        key: Key,
    ) -> Result<Self> {
        let pair = native_pty_system().openpty(size)?;
        let mut command = CommandBuilder::new(shell);
        command.cwd(cwd);
        command.env_clear();
        for name in [
            "PATH",
            "HOME",
            "USER",
            "LANG",
            "LC_ALL",
            "TMPDIR",
            "USERPROFILE",
            "SystemRoot",
            "TEMP",
        ] {
            if !unset.contains(name)
                && let Some(value) = std::env::var_os(name)
            {
                command.env(name, value);
            }
        }
        if !unset.contains("TERM") {
            command.env("TERM", "xterm-256color");
        }
        if !unset.contains("COLORTERM") {
            command.env("COLORTERM", "truecolor");
        }
        if !unset.contains("SHELL") {
            command.env("SHELL", shell);
        }
        ensure!(env.len() <= 258, "Too many environment variables");
        for (name, value) in env {
            ensure!(
                crate::provider::environment::valid(name, value),
                "Invalid terminal environment"
            );
            command.env(name, value);
        }

        #[cfg(unix)]
        let (mut reader, mut writer) = {
            use filedescriptor::FileDescriptor;
            use tokio::io::unix::AsyncFd;
            let fd = pair
                .master
                .as_raw_fd()
                .context("Missing master descriptor")?;
            let mut tty = FileDescriptor::dup(&fd)?;
            tty.set_non_blocking(true)?;
            // SAFETY: Each FileDescriptor exclusively owns its duplicate. The I/O
            // callbacks only read/write and never close or replace either descriptor.
            unsafe {
                (
                    AsyncFd::register(tty.try_clone()?)?,
                    AsyncFd::register(tty)?,
                )
            }
        };
        #[cfg(not(unix))]
        let (mut reader, mut writer) =
            (pair.master.try_clone_reader()?, pair.master.take_writer()?);
        let (input, mut rx) = mpsc::channel::<Vec<u8>>(8);
        let child = pair.slave.spawn_command(command)?;
        drop(pair.slave);
        let id = Uuid::new_v4();
        let process = Self {
            id,
            pid: child.process_id().context("Missing shell PID")?,
            master: pair.master,
            input,
            child: Some(child),
            #[cfg(unix)]
            tasks: Vec::new(),
        };
        let events = state.clone();
        let target = key.clone();
        let mut decoder = Decoder {
            state,
            key,
            id,
            pending: Vec::new(),
        };
        #[cfg(unix)]
        {
            use tokio::io::Interest;
            let mut process = process;
            // Both directions must be cancellable: a foreground job can hold the
            // slave open indefinitely while neither reading nor writing.
            process.tasks.push(
                tokio::spawn(async move {
                    while let Some(bytes) = rx.recv().await {
                        let mut remaining = bytes.as_slice();
                        while !remaining.is_empty() {
                            match writer
                                .async_io_mut(Interest::WRITABLE, |fd| fd.write(remaining))
                                .await
                            {
                                Ok(n) if n > 0 => remaining = &remaining[n..],
                                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                                _ => {
                                    super::write_failed(&events, &target, id);
                                    return;
                                }
                            }
                        }
                    }
                })
                .abort_handle(),
            );
            process.tasks.push(
                tokio::spawn(async move {
                    let mut buf = [0; 8192];
                    loop {
                        match reader
                            .async_io_mut(Interest::READABLE, |fd| fd.read(&mut buf))
                            .await
                        {
                            Ok(0) => break,
                            Ok(n) => {
                                if !decoder.push(&buf[..n]) {
                                    return;
                                }
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                            Err(_) => break,
                        }
                    }
                    tokio::task::spawn_blocking(move || decoder.finish());
                })
                .abort_handle(),
            );
            Ok(process)
        }
        #[cfg(not(unix))]
        {
            std::thread::Builder::new()
                .name("cadre-pty-write".into())
                .spawn(move || {
                    while let Some(bytes) = rx.blocking_recv() {
                        if writer
                            .write_all(&bytes)
                            .and_then(|_| writer.flush())
                            .is_err()
                        {
                            super::write_failed(&events, &target, id);
                            break;
                        }
                    }
                })?;
            std::thread::Builder::new()
                .name("cadre-pty-read".into())
                .spawn(move || {
                    let mut buf = [0; 8192];
                    loop {
                        match reader.read(&mut buf) {
                            Ok(0) => break,
                            Ok(n) => {
                                if !decoder.push(&buf[..n]) {
                                    return;
                                }
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                            Err(_) => break,
                        }
                    }
                    decoder.finish();
                })?;
            Ok(process)
        }
    }

    // A process can close every slave descriptor without exiting. On EOF or explicit
    // close, reap the captured child without waiting indefinitely for a detached shell.
    pub fn reap(&mut self) -> Option<u32> {
        let mut child = self.child.take()?;
        let status = match child.try_wait().ok()? {
            Some(status) => status,
            None => {
                let _ = child.kill();
                #[cfg(unix)]
                {
                    // A macOS shell may still be exiting after portable-pty's grace period.
                    // Release the master before waiting on that child, even during shutdown.
                    let Some(status) = child.try_wait().ok()? else {
                        let _ = std::thread::Builder::new()
                            .name("cadre-pty-reap".into())
                            .spawn(move || {
                                let _ = child.wait();
                            });
                        return None;
                    };
                    status
                }
                #[cfg(not(unix))]
                child.wait().ok()?
            }
        };
        status.signal().is_none().then(|| status.exit_code())
    }

    #[cfg(unix)]
    pub fn busy(&self) -> bool {
        self.master
            .process_group_leader()
            .is_some_and(|p| p > 0 && p as u32 != self.pid)
    }

    #[cfg(not(unix))]
    pub fn busy(&self) -> bool {
        false
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        #[cfg(unix)]
        for task in &self.tasks {
            task.abort();
        }
        self.reap();
    }
}

struct Decoder {
    state: Weak<Mutex<State>>,
    key: Key,
    id: Uuid,
    pending: Vec<u8>,
}

impl Decoder {
    fn push(&mut self, data: &[u8]) -> bool {
        self.pending.extend_from_slice(data);
        let n = complete_prefix(&self.pending);
        if n == 0 {
            return true;
        }
        let text = String::from_utf8_lossy(&self.pending[..n]).into_owned();
        self.pending.drain(..n);
        super::output(&self.state, &self.key, self.id, text)
    }

    fn finish(self) {
        if !self.pending.is_empty() {
            super::output(
                &self.state,
                &self.key,
                self.id,
                String::from_utf8_lossy(&self.pending).into_owned(),
            );
        }
        super::exited(&self.state, &self.key, self.id);
    }
}

// Lossy decoding is appropriate for invalid bytes, but an incomplete trailing
// scalar belongs to the next PTY read.
fn complete_prefix(bytes: &[u8]) -> usize {
    let start = bytes.len().saturating_sub(3);
    if let Some(offset) = bytes[start..].iter().rposition(|c| *c >= 0xc2) {
        let index = start + offset;
        if std::str::from_utf8(&bytes[index..]).is_err_and(|e| e.error_len().is_none()) {
            return index;
        }
    }
    bytes.len()
}
