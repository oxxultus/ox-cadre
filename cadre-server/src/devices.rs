//! Use a configured Expo hub for live streams, or CoreSimulator directly for local device actions.
mod controls;
mod probes;
pub(crate) mod proxy;

use crate::{App, auth, command::required, net, rpc::ServiceReply, settings};
use anyhow::{Context, Result, ensure};
use chrono::Utc;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{Mutex, Semaphore, broadcast, watch};

pub struct Devices {
    origin: Option<String>,
    client: reqwest::Client,
    path: PathBuf,
    ssh: Option<PathBuf>,
    expo_state: Option<PathBuf>,
    adb: Option<PathBuf>,
    xcrun: Option<PathBuf>,
    agent_cli: Option<PathBuf>,
    enabled: watch::Sender<bool>,
    media_slots: Arc<Semaphore>,
    state: Mutex<State>,
    events: broadcast::Sender<Arc<Value>>,
}

struct State {
    status: &'static str,
    devices: Vec<Value>,
    sessions: Vec<Value>,
    onboarded: bool,
    agent: bool,
    revision: u64,
}

pub fn handles(tag: &str) -> bool {
    matches!(
        tag,
        "device.configure"
            | "device.testHost"
            | "device.easAccount"
            | "device.simlockIdentity"
            | "device.list"
            | "device.open"
            | "device.close"
            | "device.shutdown"
            | "device.detail"
            | "device.action"
            | "subscribeDeviceState"
    )
}

fn operation(op: &str, reason: &str) -> Value {
    json!({"_tag":"DeviceOperationError","operation":op,"reason":reason,"cause":"Device operation failed."})
}
fn unavailable(host: &str) -> Value {
    json!({"_tag":"DeviceHostUnavailableError","hostId":host,"reason":"Configure a trusted local Expo Device Hub with --device-hub-port."})
}
fn tool(path: Option<PathBuf>) -> Result<Option<PathBuf>> {
    path.map(|p| {
        ensure!(p.is_absolute() && p.is_file(), "Invalid device tool path");
        Ok(p.canonicalize()?)
    })
    .transpose()
}

pub(crate) struct DeviceTools {
    pub adb: Option<PathBuf>,
    pub xcrun: Option<PathBuf>,
    pub agent_cli: Option<PathBuf>,
}

impl Devices {
    pub fn new(
        dir: &Path,
        settings: &settings::Settings,
        port: Option<u16>,
        tools: DeviceTools,
        ssh: Option<PathBuf>,
        expo_state: Option<PathBuf>,
    ) -> Result<Self> {
        let DeviceTools {
            adb,
            xcrun,
            agent_cli,
        } = tools;
        let path = dir.join("devices.json");
        let prefs = settings::read(&path, json!({}))?;
        let enabled = (port.is_some() || xcrun.is_some())
            && prefs["enabled"].as_bool().unwrap_or(port.is_some());
        let onboarded = prefs["onboardingCompleted"] == true;
        let agent = prefs["agentAccessEnabled"] == true;
        settings.devices(enabled, onboarded, agent);
        Ok(Self {
            origin: port.map(|p| format!("http://127.0.0.1:{p}")),
            client: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(4))
                .build()?,
            path,
            adb: tool(adb)?,
            ssh: tool(ssh)?,
            expo_state: tool(expo_state)?,
            xcrun: tool(xcrun)?,
            agent_cli: tool(agent_cli)?,
            enabled: watch::channel(enabled).0,
            media_slots: Arc::new(Semaphore::new(32)),
            state: Mutex::new(State {
                status: if enabled { "idle" } else { "disabled" },
                devices: vec![],
                sessions: vec![],
                onboarded,
                agent,
                revision: 0,
            }),
            events: broadcast::channel(16).0,
        })
    }

    pub(crate) async fn forget(&self, thread: &str) {
        let mut s = self.state.lock().await;
        let before = s.sessions.len();
        s.sessions.retain(|v| v["threadId"] != thread);
        if s.sessions.len() != before {
            self.publish(&mut s)
        }
    }

    fn snapshot(&self, s: &State) -> Value {
        let platforms = ["ios", "android"]
            .map(|p| json!({"platform":p,"available":s.devices.iter().any(|d|d["platform"]==p)}));
        json!({"supportsHostRetry":true,"supportsToolUpdate":false,"supportsToolInspection":false,
            "supportsEasHosts":false,"supportsSimlockHosts":false,
            "hostStatus":s.status,"hostStatuses":{"local":{"status":s.status}},
            "hosts":[{"kind":"local","id":"local","label":"Local","platforms":platforms,
                "hubInstalled":self.origin.is_some(),"agentDeviceInstalled":self.agent_cli.is_some()}],
            "devices":s.devices,"sessions":s.sessions,"onboardingCompleted":s.onboarded,
            "agentAccessEnabled":s.agent,"hubBasePath":"/api/device-hub","revision":s.revision})
    }

    fn publish(&self, s: &mut State) {
        s.revision += 1;
        let _ = self.events.send(Arc::new(self.snapshot(s)));
    }

    fn backend(&self) -> Option<&str> {
        self.origin
            .as_deref()
            .or_else(|| self.xcrun.as_ref().map(|_| "core-simulator"))
    }

    async fn simctl(&self, args: &[&str]) -> Result<Vec<u8>> {
        let mut cmd = tokio::process::Command::new(
            self.xcrun
                .as_deref()
                .context("Simulator controls unavailable")?,
        );
        let output = tokio::time::timeout(
            Duration::from_secs(30),
            cmd.arg("simctl")
                .args(args)
                .stdin(std::process::Stdio::null())
                .kill_on_drop(true)
                .output(),
        )
        .await??;
        ensure!(
            output.status.success() && output.stdout.len() <= 4 * 1024 * 1024,
            "Simulator operation failed"
        );
        Ok(output.stdout)
    }

    async fn discover(&self, origin: &str) -> Result<Vec<Value>> {
        if self.origin.is_none() {
            let list: Value = serde_json::from_slice(
                &self
                    .simctl(&["list", "devices", "available", "--json"])
                    .await?,
            )?;
            let mut devices = Vec::new();
            for (runtime, rows) in list["devices"]
                .as_object()
                .context("Missing simulator list")?
            {
                let Some((_, version)) = runtime.rsplit_once(".iOS-") else {
                    continue;
                };
                for item in rows
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|r| r["isAvailable"] != false)
                {
                    let id = required(item, "udid")?;
                    uuid::Uuid::parse_str(id)?;
                    devices.push(json!({"hostId":"local","id":id,"platform":"ios","name":required(item,"name")?,
                        "version":version.replace('-', "."),"physical":false,"booted":item["state"]=="Booted"}));
                }
            }
            return Ok(devices);
        }
        let body = net::json(
            self.client
                .get(format!("{origin}/api/devices"))
                .timeout(Duration::from_secs(10)),
            1024 * 1024,
        )
        .await?;
        let mut devices = Vec::new();
        for (group, platform) in [("simulators", "ios"), ("emulators", "android")] {
            for item in body[group].as_array().context("Invalid hub device list")? {
                let id = required(item, "id")?;
                ensure!(
                    id.len() <= 256
                        && !id.chars().any(char::is_control)
                        && item["platform"] == platform
                        && devices.len() < 256
                        && !devices.iter().any(|v: &Value| v["id"] == id),
                    "Invalid device identifier"
                );
                devices.push(json!({"hostId":"local","id":id,"platform":platform,"name":required(item,"name")?,
                    "version":item["version"].as_str().unwrap_or(""),"booted":item["booted"].as_bool().context("No boot status")?,
                    "physical":item["physical"].as_bool().context("Missing device type")?}));
            }
        }
        Ok(devices)
    }

    async fn refresh(&self, s: &mut State, origin: &str) -> Result<(), Value> {
        let Ok(devices) = self.discover(origin).await else {
            if s.status != "failed" {
                s.status = "failed";
                self.publish(s)
            }
            return Err(operation("list", "request_failed"));
        };
        if s.devices != devices || s.status != "ready" {
            s.status = "ready";
            s.devices = devices;
            self.publish(s);
        }
        Ok(())
    }

    async fn post(&self, origin: &str, path: &str, data: Value, op: &str) -> Result<Value, Value> {
        let v = net::json(
            self.client
                .post(format!("{origin}{path}"))
                .json(&data)
                .timeout(Duration::from_secs(210)),
            256 * 1024,
        )
        .await
        .map_err(|_| operation(op, "request_failed"))?;
        if v["ok"] != true {
            return Err(operation(op, "hub_rejected"));
        }
        Ok(v)
    }

    async fn shutdown(&self, s: &mut State, origin: &str, device: &Value) -> Result<(), Value> {
        let id = &device["id"];
        if device["physical"] == true {
            return Err(operation("shutdown", "invalid_payload"));
        }
        if device["booted"] == true {
            if self.origin.is_none() {
                self.simctl(&[
                    "shutdown",
                    id.as_str()
                        .ok_or_else(|| operation("shutdown", "invalid_payload"))?,
                ])
                .await
                .map_err(|_| operation("shutdown", "request_failed"))?;
            } else if device["platform"] == "ios" {
                self.post(
                    origin,
                    "/vendor/serve-sim/grid/api/shutdown",
                    json!({"udid":id}),
                    "shutdown",
                )
                .await?;
            } else {
                self.post(
                    origin,
                    "/api/devices/shutdown",
                    json!({"platform":"android","id":id}),
                    "shutdown",
                )
                .await?;
            }
        }
        s.sessions.retain(|v| v["deviceId"] != *id);
        if let Some(d) = s.devices.iter_mut().find(|d| d["id"] == *id) {
            d["booted"] = json!(false)
        }
        self.publish(s);
        Ok(())
    }

    async fn open(
        &self,
        app: &App,
        s: &mut State,
        origin: &str,
        input: &Value,
        device: &Value,
    ) -> Result<Value, Value> {
        let thread = input["threadId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| operation("open", "invalid_payload"))?;
        app.store
            .connection()
            .and_then(|db| crate::detail::thread(&db, thread))
            .map_err(|_| operation("open", "invalid_payload"))?;
        let requested = device["id"].as_str().unwrap();
        if let Some(current) = s.sessions.iter().find(|v| {
            v["threadId"] == thread && v["deviceId"] == requested && device["booted"] == true
        }) {
            return Ok(current.clone());
        }
        if s.sessions.len() >= 128 {
            return Err(operation("open", "hub_rejected"));
        }
        let mut id = requested.to_owned();
        if device["booted"] != true {
            if input["boot"] == false || device["physical"] == true {
                return Err(operation("boot", "hub_rejected"));
            }
            let reply = if self.origin.is_none() {
                self.simctl(&["boot", requested])
                    .await
                    .map_err(|_| operation("boot", "request_failed"))?;
                Value::Null
            } else {
                self.post(
                    origin,
                    "/api/devices/boot",
                    json!({"platform":device["platform"],"id":id,"name":device["name"]}),
                    "boot",
                )
                .await?
            };
            if let Some(serial) = reply["serial"].as_str().or_else(|| reply["id"].as_str()) {
                if serial.trim() != serial || serial.is_empty() || serial.len() > 256 {
                    return Err(operation("boot", "hub_rejected"));
                }
                id = serial.to_owned()
            }
        }
        if self.origin.is_some() && device["platform"] == "ios" && device["physical"] == false {
            self.post(
                origin,
                "/vendor/serve-sim/grid/api/start",
                json!({"udid":id}),
                "open",
            )
            .await?;
        }
        let mut session = json!({"threadId":thread,"deviceId":id,"hostId":"local","platform":device["platform"],"openedAt":Utc::now()});
        if requested != id {
            session["openedAs"] = json!(requested)
        }
        s.sessions.retain(|v| {
            v["threadId"] != thread || (v["deviceId"] != id && v["openedAs"] != requested)
        });
        s.sessions.push(session.clone());
        if let Some(d) = s.devices.iter_mut().find(|v| v["id"] == requested) {
            d["id"] = json!(id);
            d["booted"] = json!(true)
        }
        self.publish(s);
        Ok(session)
    }

    async fn execute(
        &self,
        app: &App,
        tag: &str,
        input: &Value,
        s: &mut State,
    ) -> Result<Value, Value> {
        let host = input
            .get("hostId")
            .or_else(|| input.get("retryHostId"))
            .and_then(Value::as_str)
            .unwrap_or("local");
        if host != "local" {
            return Err(unavailable(host));
        }
        if tag == "device.configure" {
            if ["enabled", "onboardingCompleted", "agentAccessEnabled"]
                .iter()
                .any(|&k| input.get(k).is_some_and(|v| !v.is_boolean()))
            {
                return Err(operation("configure", "invalid_payload"));
            }
            let enabled = input["enabled"].as_bool().unwrap_or(*self.enabled.borrow());
            if enabled && self.origin.is_none() && self.xcrun.is_none() {
                return Err(unavailable(host));
            }
            let onboarded = input["onboardingCompleted"]
                .as_bool()
                .unwrap_or(s.onboarded);
            let agent = input["agentAccessEnabled"].as_bool().unwrap_or(s.agent);
            settings::save(
                &self.path,
                &json!({"enabled":enabled,"onboardingCompleted":onboarded,"agentAccessEnabled":agent}),
            )
            .map_err(|_| operation("configure", "settings_failed"))?;
            s.onboarded = onboarded;
            if enabled != *self.enabled.borrow() {
                self.enabled.send_replace(enabled);
                s.status = if enabled { "idle" } else { "disabled" };
                s.sessions.clear();
                s.devices.clear();
            }
            s.agent = agent;
            app.settings.devices(enabled, onboarded, agent);
            self.publish(s);
            return Ok(self.snapshot(s));
        }
        if tag == "device.list" && (s.status == "disabled" || input["inspectOnly"] == true) {
            return Ok(self.snapshot(s));
        }
        if tag == "device.close" && input["shutdown"] != true {
            let thread =
                required(input, "threadId").map_err(|_| operation("close", "invalid_payload"))?;
            s.sessions.retain(|v| {
                v["threadId"] != thread
                    || input
                        .get("deviceId")
                        .is_some_and(|id| id != &v["deviceId"] && id != &v["openedAs"])
            });
            self.publish(s);
            return Ok(Value::Null);
        }
        let origin = self
            .backend()
            .filter(|_| *self.enabled.borrow())
            .ok_or_else(|| unavailable(host))?;
        if input.get("updateTool").is_some() {
            return Err(operation("update", "invalid_payload"));
        }
        self.refresh(s, origin).await?;
        if tag == "device.list" {
            return Ok(self.snapshot(s));
        }
        if tag == "device.close" {
            let thread =
                required(input, "threadId").map_err(|_| operation("close", "invalid_payload"))?;
            let closed = |v: &Value| {
                v["threadId"] == thread
                    && input
                        .get("deviceId")
                        .is_none_or(|id| id == &v["deviceId"] || id == &v["openedAs"])
            };
            for session in s.sessions.clone().iter().filter(|v| closed(v)) {
                if !s
                    .sessions
                    .iter()
                    .any(|v| v["deviceId"] == session["deviceId"] && !closed(v))
                    && let Some(device) = s
                        .devices
                        .iter()
                        .find(|v| v["id"] == session["deviceId"])
                        .cloned()
                {
                    self.shutdown(s, origin, &device).await?;
                }
            }
            s.sessions.retain(|v| !closed(v));
            self.publish(s);
            return Ok(Value::Null);
        }
        let device=s.devices.iter().find(|v|v["id"]==input["deviceId"] && input.get("platform").is_none_or(|p|p==&v["platform"])).cloned()
            .ok_or_else(||json!({"_tag":"DeviceNotFoundError","hostId":"local","deviceId":input["deviceId"]}))?;
        match tag {
            "device.open" => self.open(app, s, origin, input, &device).await,
            "device.shutdown" => {
                self.shutdown(s, origin, &device).await?;
                Ok(Value::Null)
            }
            _ => self.controls(tag, input, &device).await,
        }
    }

    pub(crate) async fn agent(&self, app: &App, tag: &str, args: &Value) -> Result<Value> {
        let mut s = self.state.lock().await;
        ensure!(
            s.agent && *self.enabled.borrow(),
            "Enable agent device access"
        );
        let mut input = args.clone();
        let tid = required(args, "threadId")?;
        ensure!(
            input.get("hostId").is_none_or(|v| v == "local"),
            "Unknown host"
        );
        if tag == "device.open" && input.get("deviceId").is_none() {
            let origin = self.backend().context("No hub")?;
            self.refresh(&mut s, origin)
                .await
                .map_err(|_| anyhow::anyhow!("Hub unavailable"))?;
            let device = s
                .devices
                .iter()
                .filter(|d| {
                    d["physical"] != true
                        && input.get("platform").is_none_or(|p| p == &d["platform"])
                })
                .max_by_key(|d| d["booted"] == true)
                .context("No virtual device")?;
            input["deviceId"] = device["id"].clone();
        }
        if tag == "device.screenshot" {
            let session = s
                .sessions
                .iter()
                .rev()
                .find(|v| {
                    v["threadId"] == tid
                        && args.get("deviceId").is_none_or(|id| id == &v["deviceId"])
                })
                .context("Open a device in this thread first")?;
            input["deviceId"] = session["deviceId"].clone();
        }
        let mut result = self
            .execute(app, tag, &input, &mut s)
            .await
            .map_err(|_| anyhow::anyhow!("Device request failed"))?;
        if tag == "device.open" {
            use sha2::{Digest, Sha256};
            let device = s
                .devices
                .iter()
                .find(|d| d["id"] == result["deviceId"])
                .context("Missing device")?;
            result["device"] = device.clone();
            if let Some(cli) = &self.agent_cli {
                let id = required(device, "id")?;
                let session = format!(
                    "cadre-{:x}",
                    Sha256::digest(serde_json::to_vec(&(tid, id))?)
                );
                let selector = if device["platform"] == "ios" {
                    "--udid"
                } else {
                    "--serial"
                };
                result["agentDevice"] =
                    json!({"command":cli,"targetArgs":["--session",session,selector,id]});
            }
        }
        if tag == "device.list"
            && let Some(sessions) = result["sessions"].as_array_mut()
        {
            sessions.retain(|v| v["threadId"] == tid);
        }
        Ok(result)
    }
    pub async fn call(
        &self,
        app: &App,
        access: auth::Permissions,
        tag: &str,
        input: &Value,
    ) -> Result<ServiceReply, Value> {
        let scope = match tag {
            "device.configure"
            | "device.testHost"
            | "device.easAccount"
            | "device.simlockIdentity"
                if !access.settings_write =>
            {
                Some(auth::SETTINGS_WRITE)
            }
            "device.open" | "device.close" | "device.shutdown" | "device.action"
                if !access.editable =>
            {
                Some("orchestration:operate")
            }
            _ => None,
        };
        if let Some(scope) = scope {
            return Err(
                json!({"_tag":"EnvironmentAuthorizationError","requiredScope":scope,"message":"Missing device permission."}),
            );
        }
        if matches!(
            tag,
            "device.testHost" | "device.easAccount" | "device.simlockIdentity"
        ) {
            return self
                .probe(app, tag, input, access.providers_manage)
                .await
                .map(|v| (v, None));
        }
        let mut s = self.state.lock().await;
        if tag == "subscribeDeviceState" {
            return Ok((self.snapshot(&s), Some(self.events.subscribe())));
        }
        self.execute(app, tag, input, &mut s)
            .await
            .map(|v| (v, None))
    }
}
