use super::{INTERVAL_MS, none};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    process,
    sync::Arc,
    time::Instant,
};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

#[derive(Clone)]
pub struct Entry {
    pub pid: u32,
    pub start: u64,
    pub ppid: u32,
    pub depth: usize,
    children: Vec<u32>,
    pub name: Arc<str>,
    status: String,
    pub cpu: f64,
    pub cpu_ms: u64,
    pub memory: u64,
    pub peak: u64,
    virtual_bytes: u64,
    runtime: u64,
    pub first: DateTime<Utc>,
    read: u64,
    written: u64,
    pub read_delta: u64,
    pub written_delta: u64,
}
impl Entry {
    pub fn key(&self) -> (u32, u64) {
        (self.pid, self.start)
    }
    pub fn category(&self) -> &'static str {
        if self.depth == 0 {
            "server"
        } else {
            "server-child"
        }
    }
    fn diagnostics(&self) -> Value {
        let secs = self.runtime;
        json!({"pid":self.pid,"ppid":self.ppid,"startTimeMs":self.start,"pgid":none(),
            "status":self.status,"cpuPercent":self.cpu,"rssBytes":self.memory,
            "elapsed":format!("{:02}:{:02}:{:02}",secs/3600,secs/60%60,secs%60),
            "command":&*self.name,"name":&*self.name,"depth":self.depth,"childPids":self.children})
    }
    fn telemetry(&self, end: DateTime<Utc>, seconds: f64) -> Value {
        json!({"identity":{"pid":self.pid,"startTimeMs":self.start},"ppid":self.ppid,
            "childPids":self.children,"depth":self.depth,"name":&*self.name,"command":&*self.name,
            "status":self.status,"category":self.category(),"cpuPercent":self.cpu,"cpuTimeMs":self.cpu_ms,
            "residentBytes":self.memory,"peakResidentBytes":self.peak,"virtualBytes":self.virtual_bytes,
            "ioReadBytes":self.read,"ioWriteBytes":self.written,"ioSemantics":"storage",
            "ioReadBytesPerSecond":self.read_delta as f64/seconds,"ioWriteBytesPerSecond":self.written_delta as f64/seconds,
            "runTimeMs":self.runtime*1000,"firstSeenAt":self.first,"lastSeenAt":end})
    }
}

pub struct Sample {
    pub at: DateTime<Utc>,
    pub entries: Vec<Entry>,
    pub cpu: f64,
    pub rss: u64,
    pub health: Value,
    elapsed: f64,
    starts: usize,
    exits: usize,
}

#[derive(Default)]
pub struct Sampler {
    system: System,
    pub recent: VecDeque<Sample>,
    retained: usize,
    last: Option<Instant>,
}

impl Sampler {
    pub(super) fn signal(&mut self, pid: u32, start: u64, signal: sysinfo::Signal) -> bool {
        if pid <= 1
            || pid == process::id()
            || start == 0
            || !self
                .refresh(true)
                .entries
                .iter()
                .any(|entry| entry.depth > 0 && entry.key() == (pid, start))
        {
            return false;
        }
        self.system
            .process(Pid::from_u32(pid))
            .and_then(|p| p.kill_with(signal))
            == Some(true)
    }

    pub fn refresh(&mut self, force: bool) -> &Sample {
        if !force && self.last.is_some_and(|t| t.elapsed().as_millis() < 500) {
            return self.recent.back().unwrap();
        }
        let start = Instant::now();
        let now = Utc::now();
        let period = self
            .last
            .replace(start)
            .map(|t| t.elapsed().as_secs_f64())
            .unwrap_or(1.)
            .max(0.001);
        self.system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing()
                .with_cpu()
                .with_memory()
                .with_disk_usage(),
        );
        let processes = self.system.processes();
        let mut family: HashMap<u32, Vec<u32>> = HashMap::new();
        for (id, p) in processes {
            if let Some(parent) = p.parent() {
                family.entry(parent.as_u32()).or_default().push(id.as_u32());
            }
        }
        let mut previous: HashMap<_, _> = self
            .recent
            .back()
            .into_iter()
            .flat_map(|s| &s.entries)
            .map(|e| (e.key(), e))
            .collect();
        let mut queue = VecDeque::from([(process::id(), 0)]);
        let mut entries = vec![];
        let mut starts = 0;
        while let Some((pid, depth)) = queue.pop_front() {
            let Some(p) = processes.get(&Pid::from_u32(pid)) else {
                continue;
            };
            let mut children = family.remove(&pid).unwrap_or_default();
            children.sort_unstable();
            queue.extend(children.iter().map(|c| (*c, depth + 1)));
            let start = p.start_time() * 1000;
            let old = previous.remove(&(pid, start));
            let io = p.disk_usage();
            let read = io.total_read_bytes;
            let written = io.total_written_bytes;
            if old.is_none() {
                starts += 1;
            }
            // Never expose credentials or prompts in child process arguments.
            let name = p.name().to_string_lossy();
            let name = match name.trim() {
                "" => "unknown",
                value => value,
            };
            entries.push(Entry {
                pid,
                ppid: p.parent().map_or(0, Pid::as_u32),
                depth,
                start,
                children,
                name: old
                    .filter(|e| &*e.name == name)
                    .map_or_else(|| Arc::from(name), |e| e.name.clone()),
                status: p.status().to_string(),
                cpu: p.cpu_usage() as f64,
                cpu_ms: p.accumulated_cpu_time(),
                memory: p.memory(),
                peak: p.memory().max(old.map_or(0, |e| e.peak)),
                virtual_bytes: p.virtual_memory(),
                runtime: p.run_time(),
                first: old.map_or(now, |e| e.first),
                read,
                written,
                read_delta: old.map_or(0, |e| read.saturating_sub(e.read)),
                written_delta: old.map_or(0, |e| written.saturating_sub(e.written)),
            });
        }
        let health = json!({
            "native":{"status":if entries.is_empty(){"unavailable"}else{"healthy"},"lastSampleAt":{"_tag":"Some","value":now},"lastError":none()},
            "desktop":{"status":"unavailable","lastSampleAt":none(),"lastError":none()},
            "sidecarVersion":none(),"sidecarPid":none(),"restartCount":0,
            "collectionDurationMicros":start.elapsed().as_micros() as u64,
            "scannedProcessCount":processes.len(),"retainedProcessCount":entries.len(),"inaccessibleProcessCount":usize::from(entries.is_empty())});
        self.retained += entries.len();
        self.recent.push_back(Sample {
            at: now,
            cpu: entries.iter().map(|e| e.cpu).sum(),
            rss: entries.iter().map(|e| e.memory).sum(),
            entries,
            health,
            elapsed: period,
            starts,
            exits: previous.len(),
        });
        while self.recent.len() > 1
            && (self.recent.len() > 1800
                || self.retained > 32000
                || self.recent[0].at < now - chrono::TimeDelta::hours(1))
        {
            self.retained -= self.recent.pop_front().unwrap().entries.len();
        }
        self.recent.back().unwrap()
    }
}

impl Sample {
    pub fn diagnostics(&self) -> Value {
        let error = if self.entries.is_empty() {
            json!({"_tag":"Some","value":{"message":"Server process information is unavailable."}})
        } else {
            none()
        };
        json!({"serverPid":process::id(),"readAt":self.at,"processCount":self.entries.len(),"totalRssBytes":self.rss,
            "totalCpuPercent":self.cpu,"processes":self.entries.iter().map(Entry::diagnostics).collect::<Vec<_>>(),"error":error})
    }
    pub fn snapshot(&self) -> Value {
        let aggregate = |entries: &[Entry], starts: usize, exits: usize| {
            json!({
            "processCount":entries.len(),"currentCpuPercent":entries.iter().map(|e|e.cpu).sum::<f64>(),
            "cpuTimeMs":entries.iter().map(|e|e.cpu_ms).sum::<u64>(),
            "currentRssBytes":entries.iter().map(|e|e.memory).sum::<u64>(),"peakRssBytes":entries.iter().map(|e|e.peak).sum::<u64>(),
            "ioReadBytes":entries.iter().map(|e|e.read).sum::<u64>(),"ioWriteBytes":entries.iter().map(|e|e.written).sum::<u64>(),
            "ioReadBytesPerSecond":entries.iter().map(|e|e.read_delta).sum::<u64>() as f64/self.elapsed,
            "ioWriteBytesPerSecond":entries.iter().map(|e|e.written_delta).sum::<u64>() as f64/self.elapsed,
            "processStarts":starts,"processExits":exits})
        };
        let backend = aggregate(&self.entries, self.starts, self.exits);
        let empty = aggregate(&[], 0, 0);
        json!({"readAt":self.at,"sampleIntervalMs":INTERVAL_MS,
            "processes":self.entries.iter().map(|e|e.telemetry(self.at,self.elapsed)).collect::<Vec<_>>(),
            "groups":{"backend":backend,"electron":empty,"monitor":empty,"allT3":backend},
            "power":{"source":"unknown","idle":"unknown","idleSeconds":null,"locked":"unknown","suspended":false,
                "onBattery":"unknown","lowPowerMode":"unknown","thermalState":"unknown","stale":true,"updatedAt":self.at},
            "speedLimitPercent":none(),"attribution":{"readAt":self.at,"entries":[]},"health":self.health})
    }
}
