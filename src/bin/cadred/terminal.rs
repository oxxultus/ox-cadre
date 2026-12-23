use anyhow::{Context, Result, ensure};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    io::{Read, Write},
    sync::{Arc, Mutex},
};

const LIMIT: usize = 512 * 1024;
#[derive(Default)]
struct Log {
    bytes: VecDeque<u8>,
    end: usize,
    closed: bool,
}
pub struct Terminal {
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
    writer: Box<dyn Write + Send>,
    log: Arc<Mutex<Log>>,
}
pub fn size(rows: u16, cols: u16) -> PtySize {
    PtySize {
        rows: rows.clamp(2, 400),
        cols: cols.clamp(2, 800),
        pixel_height: 0,
        pixel_width: 0,
    }
}
impl Terminal {
    pub fn open(path: &str, sz: PtySize) -> Result<Self> {
        let mut cmd = CommandBuilder::new(std::env::var("SHELL").unwrap_or("/bin/sh".into()));
        cmd.cwd(path);
        Self::spawn(cmd, sz)
    }
    pub fn spawn(mut cmd: CommandBuilder, sz: PtySize) -> Result<Self> {
        let pair = native_pty_system().openpty(sz)?;
        cmd.env("TERM", "xterm-256color");
        let mut reader = pair.master.try_clone_reader()?;
        let writer = pair.master.take_writer()?;
        let child = pair.slave.spawn_command(cmd)?;
        let log = Arc::new(Mutex::new(Log::default()));
        let data = log.clone();
        std::thread::spawn(move || {
            let mut buf = [0; 8192];
            while let Ok(n @ 1..) = reader.read(&mut buf) {
                let mut l = data.lock().unwrap();
                l.bytes.extend(&buf[..n]);
                l.end += n;
                let excess = l.bytes.len().saturating_sub(LIMIT);
                l.bytes.drain(..excess);
            }
            data.lock().unwrap().closed = true;
        });
        Ok(Self {
            master: pair.master,
            child,
            writer,
            log,
        })
    }
    pub fn read(&mut self, offset: usize) -> Result<Value> {
        let log = self.log.lock().unwrap();
        let start = log.end - log.bytes.len();
        let from = offset.clamp(start, log.end);
        let bytes = log
            .bytes
            .range(from - start..)
            .take(32768)
            .copied()
            .collect::<Vec<_>>();
        let next = from + bytes.len();
        let status = if log.closed {
            self.child.try_wait()?
        } else {
            None
        };
        let done = next == log.end && status.is_some();
        Ok(json!({"bytes":bytes,"next":next,"done":done,"success":status.map(|s|s.success())}))
    }
    pub fn write(&mut self, text: &str) -> Result<()> {
        ensure!(text.len() <= 65536, "터미널 입력이 너무 깁니다.");
        self.writer
            .write_all(text.as_bytes())
            .context("터미널 입력 실패")?;
        Ok(())
    }
    pub fn resize(&self, sz: PtySize) -> Result<()> {
        self.master.resize(sz)
    }
}
impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}
