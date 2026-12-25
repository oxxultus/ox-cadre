mod cleanup;
pub(crate) use cleanup::after_delete;
mod history;
mod rates;
mod sample;
mod servers;
mod storage;
pub mod traces;
mod triage;
pub(crate) mod usage;
use crate::{
    App,
    auth::{self, Permissions},
    rpc::ServiceReply,
};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use sysinfo::{Disks, System};
use tokio::sync::broadcast;

const INTERVAL_MS: u64 = 2000;
fn none() -> Value {
    json!({"_tag":"None"})
}

type Feed = broadcast::Sender<Arc<Value>>;
struct Activity {
    viewer: std::sync::Weak<()>,
    foreground: bool,
    expires: Instant,
}

pub struct Diagnostics {
    activity: Mutex<Vec<Activity>>,
    traces: Mutex<traces::Traces>,
    rates: rates::Cache,
    home: PathBuf,
    host: Mutex<(System, Option<(Instant, Value)>)>,
    sampler: Mutex<sample::Sampler>,
    readings: Feed,
    servers: servers::Discovery,
    cleanup: cleanup::Cleanup,
    storage_feed: Feed,
    last_storage: Mutex<Option<Value>>,
}

impl Diagnostics {
    pub fn new(home: PathBuf) -> Self {
        Self {
            rates: rates::Cache::open(&home),
            home,
            host: Default::default(),
            activity: Default::default(),
            traces: Default::default(),
            sampler: Default::default(),
            readings: broadcast::channel(8).0,
            servers: Default::default(),
            cleanup: Default::default(),
            storage_feed: broadcast::channel(8).0,
            last_storage: Default::default(),
        }
    }

    pub fn activity(&self, viewer: &Arc<()>, input: &Value) {
        let now = Instant::now();
        let mut leases = self.activity.lock().unwrap_or_else(|e| e.into_inner());
        let viewer = Arc::downgrade(viewer);
        leases.retain(|l| {
            l.viewer.strong_count() > 0 && l.expires > now && !l.viewer.ptr_eq(&viewer)
        });
        let ttl = input["ttlMs"].as_u64().unwrap_or(30000).min(120000);
        if ttl > 0 {
            leases.push(Activity {
                viewer,
                expires: now + Duration::from_millis(ttl),
                foreground: input["visible"] == true || input["focused"] == true,
            });
        }
    }

    fn background(&self) -> bool {
        let now = Instant::now();
        let mut leases = self.activity.lock().unwrap_or_else(|e| e.into_inner());
        leases.retain(|l| l.viewer.strong_count() > 0 && l.expires > now);
        !leases.is_empty() && leases.iter().all(|l| !l.foreground)
    }

    fn resources(&self) -> Value {
        let mut state = self.host.lock().unwrap_or_else(|e| e.into_inner());
        let (system, last) = &mut *state;
        if let Some((time, value)) = last
            && time.elapsed() < Duration::from_secs(1)
        {
            return value.clone();
        }
        system.refresh_cpu_usage();
        system.refresh_memory();
        let disks = Disks::new_with_refreshed_list();
        let mount = disks
            .list()
            .iter()
            .filter(|d| self.home.starts_with(d.mount_point()))
            .max_by_key(|d| d.mount_point().components().count());
        let rows=disks.list().iter().filter(|d|!d.mount_point().as_os_str().is_empty()).map(|d|{
            json!({"mount":d.mount_point().to_string_lossy(),"freeBytes":d.available_space(),"totalBytes":d.total_space(),
                "isT3Storage":mount.is_some_and(|m|m.mount_point()==d.mount_point())})
        }).collect::<Vec<_>>();
        let value = json!({"sampledAt":chrono::Utc::now().timestamp_millis(),
            "cpuUtilization":last.as_ref().map(|_|(system.global_cpu_usage()/100.).clamp(0.,1.)),
            "cpuCount":system.cpus().len(),"availableMemoryBytes":system.available_memory(),"totalMemoryBytes":system.total_memory(),
            "diskFreeBytes":mount.map(|d|d.available_space()),"diskTotalBytes":mount.map(|d|d.total_space()),"disks":rows});
        *last = Some((Instant::now(), value.clone()));
        value
    }

    fn read(&self, app: &App, tag: &str, input: &Value) -> Result<ServiceReply, Value> {
        if matches!(
            tag,
            "server.reportClientError" | "server.getTraceDiagnostics"
        ) {
            let mut traces = self.traces.lock().unwrap_or_else(|e| e.into_inner());
            return Ok((
                if tag == "server.reportClientError" {
                    json!(app.settings.client_reports() && traces.report(input))
                } else {
                    traces.summary()
                },
                None,
            ));
        }
        if tag == "server.getUsageSummary" {
            return usage::summary(app, input, &self.home).map(|value| (value, None));
        }
        if tag == "server.getHostResources" {
            return Ok((self.resources(), None));
        }
        if matches!(
            tag,
            "server.getDatabaseStorage" | "server.reclaimDatabaseSpace"
        ) {
            let reclaim = tag == "server.reclaimDatabaseSpace";
            return match self.storage(app, reclaim) {
                Ok(reply) => Ok(reply),
                Err(_) if !reclaim => Ok((Value::Null, Some(self.storage_feed.subscribe()))),
                Err(_) => Err(
                    json!({"_tag":"DatabaseReclaimError","reason":"Could not compact the preview database."}),
                ),
            };
        }
        if tag == "subscribeDiscoveredLocalServers" {
            return Ok(self.discover(app, true));
        }
        if tag == "preview.stopLocalServer" {
            return self.stop_server(app, input);
        }
        let mut sampler = self.sampler.lock().unwrap_or_else(|e| e.into_inner());
        if tag == "server.signalProcess" {
            let pid = input["pid"]
                .as_u64()
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(0);
            let start = input["startTimeMs"].as_u64().unwrap_or(0);
            let signal = match input["signal"].as_str() {
                Some("SIGINT") => sysinfo::Signal::Interrupt,
                Some("SIGKILL") => sysinfo::Signal::Kill,
                _ => return Err(json!({"_tag":"Die","defect":"Invalid process signal"})),
            };
            let sent = sampler.signal(pid, start, signal);
            let message = if sent {
                none()
            } else {
                json!({"_tag":"Some","value":"The selected server child could not be verified or signaled."})
            };
            return Ok((
                json!({"pid":pid,"signal":input["signal"],"signaled":sent,"message":message}),
                None,
            ));
        }
        let retry = tag == "server.retryResourceTelemetry";
        let sample = sampler.refresh(retry);
        let value = match tag {
            "subscribeResourceTelemetry" => {
                return Ok((sample.snapshot(), Some(self.readings.subscribe())));
            }
            "server.getProcessDiagnostics" => sample.diagnostics(),
            "server.retryResourceTelemetry" => {
                let snapshot = sample.snapshot();
                let _ = self.readings.send(Arc::new(snapshot.clone()));
                json!({"accepted":true,"snapshot":snapshot})
            }
            _ => sampler.history(input, tag == "server.getProcessResourceHistory"),
        };
        Ok((value, None))
    }
}

pub fn start(server: &App) {
    let weak = Arc::downgrade(server);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(INTERVAL_MS));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut ticks = 0_u64;
        loop {
            ticks += 1;
            interval.tick().await;
            let Some(app) = weak.upgrade() else { break };
            let diag = &app.diagnostics;
            if diag.readings.receiver_count() == 0
                && diag.storage_feed.receiver_count() == 0
                && diag.servers.feed.receiver_count() == 0
            {
                continue;
            }
            if !ticks.is_multiple_of(5) && diag.background() {
                continue;
            }
            let _ = tokio::task::spawn_blocking(move || {
                let diag = &app.diagnostics;
                if diag.servers.feed.receiver_count() > 0 {
                    diag.discover(&app, false);
                }
                if diag.readings.receiver_count() > 0 {
                    let mut sampler = diag.sampler.lock().unwrap_or_else(|e| e.into_inner());
                    let _ = diag
                        .readings
                        .send(Arc::new(sampler.refresh(false).snapshot()));
                }
                if diag.storage_feed.receiver_count() > 0 {
                    let _ = diag.storage(&app, false);
                }
            })
            .await;
        }
    });
}

pub fn handles(tag: &str) -> bool {
    matches!(
        tag,
        "server.getHostResources"
            | "server.prepareTriage"
            | "subscribeDiscoveredLocalServers"
            | "preview.stopLocalServer"
            | "server.signalProcess"
            | "server.getStorageCleanupReport"
            | "server.runStorageCleanup"
            | "server.getUsageSummary"
            | "server.refreshUsageRates"
            | "server.reportClientError"
            | "server.getTraceDiagnostics"
            | "server.getProcessDiagnostics"
            | "server.getDatabaseStorage"
            | "server.reclaimDatabaseSpace"
            | "server.getProcessResourceHistory"
            | "server.getResourceTelemetryHistory"
            | "subscribeResourceTelemetry"
            | "server.retryResourceTelemetry"
    )
}

pub async fn call(
    app: App,
    access: Permissions,
    tag: String,
    input: Value,
) -> Result<ServiceReply, Value> {
    let denied = |scope: &str| json!({"_tag":"EnvironmentAuthorizationError","requiredScope":scope,"message":"This session lacks the required permission."});
    if tag == "server.prepareTriage" {
        if !access.editable {
            return Err(denied("orchestration:operate"));
        }
        let fail = || json!({"_tag":"ServerPrepareTriageError"});
        return tokio::task::spawn_blocking(move || triage::prepare(&app, &input))
            .await
            .map_err(|_| fail())?
            .map(|v| (v, None))
            .map_err(|_| fail());
    }
    if tag == "server.getStorageCleanupReport" {
        return Ok(app.diagnostics.cleanup.subscribe());
    }
    if tag == "server.runStorageCleanup" {
        if !access.settings_write {
            return Err(denied(auth::SETTINGS_WRITE));
        }
        return app
            .diagnostics
            .cleanup
            .run(&app, access, None)
            .await
            .map(|v| (v, None));
    }
    if tag == "preview.stopLocalServer" && !access.terminal_operate {
        return Err(denied(auth::TERMINAL_OPERATE));
    }
    if matches!(
        tag.as_str(),
        "server.reclaimDatabaseSpace" | "server.retryResourceTelemetry" | "server.signalProcess"
    ) && !access.maintain
    {
        return Err(denied(auth::MAINTAIN));
    }
    if !matches!(
        tag.as_str(),
        "server.reportClientError"
            | "server.signalProcess"
            | "subscribeDiscoveredLocalServers"
            | "preview.stopLocalServer"
            | "server.getHostResources"
            | "server.getDatabaseStorage"
            | "server.reclaimDatabaseSpace"
    ) && !access.diagnostics
    {
        return Err(denied(auth::DIAGNOSTICS));
    }
    if tag == "server.refreshUsageRates" {
        return Ok((
            app.diagnostics.rates.refresh(&app.diagnostics.home).await,
            None,
        ));
    }
    let _permit = app
        .readers
        .clone()
        .acquire_owned()
        .await
        .expect("reader semaphore");
    tokio::task::spawn_blocking(move || {
        let _permit = _permit;
        app.diagnostics.read(&app, &tag, &input)
    })
    .await
    .expect("diagnostics worker")
}
