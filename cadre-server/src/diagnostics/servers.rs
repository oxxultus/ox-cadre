//! List only TCP listeners descended from a live Cadre terminal. Never probe client URLs.
use super::{Diagnostics, Feed};
use crate::{App, rpc::ServiceReply};
use chrono::Utc;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::Path,
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    time::Instant,
};
use sysinfo::Signal;
use tokio::sync::broadcast;

struct Owner {
    shell: u32,
    start: u64,
    name: Arc<str>,
}

pub(super) struct Discovery {
    pub feed: Feed,
    cache: Mutex<Option<(Instant, Value)>>,
}

impl Default for Discovery {
    fn default() -> Self {
        Self {
            feed: broadcast::channel(8).0,
            cache: Mutex::default(),
        }
    }
}

fn listeners(owners: &BTreeMap<u32, Owner>) -> Vec<(u32, u16)> {
    let mut result = Vec::new();
    if owners.is_empty() {
        return result;
    }
    let Some(tool) = ["/usr/sbin/lsof", "/usr/bin/lsof", "/bin/lsof"]
        .into_iter()
        .find(|p| Path::new(p).is_file())
    else {
        return result;
    };
    let list = owners
        .keys()
        .take(512)
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let Ok(out) = Command::new(tool)
        .env_clear()
        .args([
            "-nP",
            "-w",
            "-a",
            "-p",
            &list,
            "-iTCP",
            "-sTCP:LISTEN",
            "-Fn",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return result;
    };
    let mut pid = None;
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if let Some(value) = line.strip_prefix('p') {
            pid = value.parse::<u32>().ok().filter(|p| owners.contains_key(p));
        } else if let Some(pid) = pid
            && let Some((host, port)) = line.strip_prefix('n').and_then(|s| s.rsplit_once(':'))
            && matches!(host, "*" | "0.0.0.0" | "[::]" | "127.0.0.1" | "[::1]")
            && let Ok(port @ 1..) = port.parse::<u16>()
        {
            result.push((pid, port));
            if result.len() == 512 {
                break;
            }
        }
    }
    result.sort_unstable_by_key(|&(pid, port)| (port, pid));
    result.dedup();
    result
}

impl Diagnostics {
    fn owners(&self, roots: &BTreeMap<u32, (String, String)>) -> BTreeMap<u32, Owner> {
        let mut owners = BTreeMap::<u32, Owner>::new();
        if !roots.is_empty() {
            let mut sampler = self.sampler.lock().unwrap_or_else(|e| e.into_inner());
            // The sampler visits parents first, so grandchildren inherit the original shell.
            for entry in &sampler.refresh(true).entries {
                let shell = if roots.contains_key(&entry.ppid) {
                    entry.ppid
                } else if let Some(parent) = owners.get(&entry.ppid) {
                    parent.shell
                } else {
                    continue;
                };
                owners.insert(
                    entry.pid,
                    Owner {
                        shell,
                        start: entry.start,
                        name: entry.name.clone(),
                    },
                );
            }
        }
        owners
    }

    pub(super) fn discover(&self, app: &App, subscribe: bool) -> ServiceReply {
        // Subscribe while holding the snapshot lock. The feed only publishes changes.
        let snapshot = |value: Value| (value, subscribe.then(|| self.servers.feed.subscribe()));
        let mut cache = self.servers.cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, value)) = cache.as_ref()
            && at.elapsed().as_millis() < 500
        {
            return snapshot(value.clone());
        }
        let roots = app
            .terminals
            .as_ref()
            .map(|t| t.shells())
            .unwrap_or_default();
        let owners = self.owners(&roots);
        let servers = listeners(&owners).into_iter().map(|(pid,port)| {
            let owner = &owners[&pid];
            let (thread, terminal) = &roots[&owner.shell];
            json!({"pid":pid, "processName":&*owner.name, "host":"localhost","port":port,"url":format!("http://localhost:{port}"),
                "terminal":{"threadId":thread,"terminalId":terminal}})
        }).collect::<Vec<_>>();
        let value = json!({"servers":servers,"scannedAt":Utc::now()});
        if cache
            .as_ref()
            .is_none_or(|(_, v)| v["servers"] != value["servers"])
        {
            let _ = self.servers.feed.send(Arc::new(value.clone()));
        }
        *cache = Some((Instant::now(), value.clone()));
        snapshot(value)
    }

    pub(super) fn stop_server(&self, app: &App, input: &Value) -> Result<ServiceReply, Value> {
        let error = |reason: &str| json!({"_tag":"PreviewStopLocalServerError","reason":reason});
        let missing = || error("not-found");
        let pid = input["pid"]
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(missing)?;
        let port = input["port"]
            .as_u64()
            .and_then(|v| u16::try_from(v).ok())
            .ok_or_else(missing)?;
        let terminal = app.terminals.as_ref().ok_or_else(missing)?;
        let owners = self.owners(&terminal.shells());
        let owner = owners.get(&pid).ok_or_else(missing)?;
        if !listeners(&owners).contains(&(pid, port)) {
            return Err(missing());
        }
        if !terminal.foreground(owner.shell, pid) {
            return Err(error("shared-group"));
        }
        let mut sampler = self.sampler.lock().unwrap_or_else(|e| e.into_inner());
        if !sampler.signal(pid, owner.start, Signal::Term) {
            return Err(error("signal-failed"));
        }
        drop(sampler);
        self.servers
            .cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        Ok((Value::Null, None))
    }
}
