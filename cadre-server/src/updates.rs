//! Electron owns update policy, downloads and installation. A foreground server never self-updates.
use crate::{
    App,
    auth::{self, Permissions},
    net,
};
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, Read, Write},
    time::Duration,
};
use tokio::sync::{Mutex, broadcast, mpsc};
use tokio_stream::wrappers::ReceiverStream;
use uuid::Uuid;

type Reply = Result<Value, Value>;
pub struct Desktop {
    reports: broadcast::Sender<Value>,
    prepared: Mutex<Option<(Uuid, String)>>,
}

fn error(reason: &str) -> Value {
    json!({"_tag":"ServerSelfUpdateError","reason":reason})
}
fn send(message: Value) -> Result<(), Value> {
    writeln!(io::stdout().lock(), "cadre-control {message}")
        .map_err(|_| error("Desktop control channel closed."))
}
struct Cancel(Option<String>);
impl Drop for Cancel {
    fn drop(&mut self) {
        if let Some(id) = self.0.take() {
            let _ = send(json!({"version":1,"type":"cancelDesktopUpdate","requestId":id}));
        }
    }
}

impl Desktop {
    pub fn new() -> Self {
        Self {
            reports: broadcast::channel(64).0,
            prepared: Mutex::new(None),
        }
    }
    pub fn reader(
        updates: Option<&Self>,
        network: Option<tokio::sync::watch::Sender<crate::direct::Routes>>,
    ) -> Option<impl FnOnce() + Send + use<>> {
        let tx = updates.map(|this| this.reports.clone());
        if tx.is_none() && network.is_none() {
            return None;
        }
        Some(move || {
            let mut input = io::stdin().lock();
            let mut line = Vec::new();
            while let Ok(n) = input
                .by_ref()
                .take(4 * 1024 * 1024)
                .read_until(b'\n', &mut line)
            {
                if n == 0 || line.last() != Some(&b'\n') {
                    break;
                }
                if let Ok(value) = serde_json::from_slice::<Value>(&line) {
                    if value["type"] == "desktopNetwork"
                        && let Some(sender) = &network
                    {
                        sender.send_replace(serde_json::from_value(value).unwrap_or_default());
                    } else if value["version"] == 1
                        && value["type"] == "desktopUpdateStatus"
                        && value["requestId"].is_string()
                        && let Some(tx) = &tx
                    {
                        let _ = tx.send(value);
                    }
                }
                line.clear();
            }
        })
    }
}

pub async fn call(
    app: &App,
    access: Permissions,
    session: Uuid,
    tag: &str,
    input: &Value,
    progress: Option<&mpsc::Sender<Reply>>,
) -> Reply {
    if !access.maintain {
        return Err(
            json!({"_tag":"EnvironmentAuthorizationError","requiredScope":auth::MAINTAIN,"message":"Missing environment maintenance permission."}),
        );
    }
    let desktop = app.updates.as_ref().ok_or_else(|| {
        error("Updates require a desktop launcher with a configured update feed.")
    })?;
    let mut prepared = desktop
        .prepared
        .try_lock()
        .map_err(|_| error("An update is already in progress."))?;
    let mut reports = desktop.reports.subscribe();
    let commit = tag == "server.commitDesktopUpdate";
    let mut cancel = Cancel(None);
    let request = if commit {
        let id = input["requestId"]
            .as_str()
            .filter(|v| {
                prepared
                    .as_ref()
                    .is_some_and(|(owner, key)| owner == &session && v == key)
            })
            .ok_or_else(|| error("Unknown or expired desktop update token."))?;
        send(json!({"version":1,"type":"commitDesktopUpdate","requestId":id}))?;
        prepared.take();
        id.to_owned()
    } else {
        if input.get("channel").is_some() {
            return Err(error(
                "Change update tracks from this desktop. The Rust preview cannot verify cross-track database compatibility.",
            ));
        }
        if input["stageOnly"] == true {
            return Err(error("This desktop requires a two-step install."));
        }
        let target = input["targetVersion"]
            .as_str()
            .filter(|v| net::version(v))
            .ok_or_else(|| error("Use an exact release version."))?;
        let id = Uuid::new_v4().to_string();
        send(
            json!({"version":1,"type":"requestDesktopUpdate","requestId":id,"targetVersion":target}),
        )?;
        cancel.0 = Some(id.clone());
        id
    };
    let deadline =
        tokio::time::Instant::now() + Duration::from_secs(if commit { 120 } else { 900 });
    let mut last = None;
    loop {
        let report = tokio::time::timeout_at(deadline, reports.recv())
            .await
            .ok()
            .and_then(Result::ok)
            .ok_or_else(|| error("The desktop stopped reporting this update."))?;
        if report["requestId"] != request {
            continue;
        }
        let state = &report["state"];
        let outcome = report["outcome"].as_str();
        if let Some("failed" | "cancelled" | "up-to-date") = outcome {
            cancel.0 = None;
            let msg = report["reason"]
                .as_str()
                .or_else(|| state["message"].as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(if outcome == Some("up-to-date") {
                    "The desktop is already up to date."
                } else {
                    "The desktop refused this update."
                });
            return Err(error(msg));
        }
        if commit {
            continue;
        }
        let stage = match state["status"].as_str() {
            _ if outcome == Some("ready-to-install") => Some("installing"),
            Some("checking" | "available" | "downloading") => Some("downloading"),
            Some("downloaded") => Some("installing"),
            _ => None,
        };
        if let Some(stage) = stage
            && last != Some(stage)
            && let Some(tx) = progress
        {
            tx.send(Ok(json!({"type":"progress","stage":stage})))
                .await
                .map_err(|_| error("Update cancelled."))?;
            last = Some(stage);
        }
        if outcome == Some("ready-to-install") {
            let version = ["downloadedVersion", "availableVersion"]
                .into_iter()
                .find_map(|k| state[k].as_str())
                .filter(|v| net::version(v))
                .ok_or_else(|| error("Missing downloaded desktop version."))?;
            let token = report["preparedRequestId"]
                .as_str()
                .filter(|t| !t.is_empty())
                .unwrap_or(&request);
            *prepared = Some((session, token.to_owned()));
            cancel.0 = None;
            return Ok(
                json!({"method":"desktop-app","targetVersion":version,"desktopUpdateToken":token}),
            );
        }
    }
}

pub fn subscribe(
    app: App,
    access: Permissions,
    session: Uuid,
    input: Value,
) -> ReceiverStream<Reply> {
    let (tx, rx) = mpsc::channel(4);
    tokio::spawn(async move {
        tokio::select! {
            _=tx.closed()=>{},
            reply=call(&app,access,session,"server.updateServerWithProgress",&input,Some(&tx))=>{
                let _=tx.send(reply.map(|result|json!({"type":"complete","result":result}))).await;
            }
        }
    });
    ReceiverStream::new(rx)
}
