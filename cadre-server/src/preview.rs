//! Shared tab state for desktop webviews and server-hosted browsers.
#[cfg(any(unix, windows))]
mod pipe;
#[cfg(windows)]
pub(crate) use pipe::launch_windows;
#[cfg(any(unix, windows))]
pub(crate) mod automation;
pub(crate) mod desktop;
#[cfg(any(unix, windows))]
mod session;
pub(crate) mod stream;
pub(crate) mod tunnel;
mod viewers;
use crate::{
    auth::{self, Permissions},
    rpc::ServiceReply,
};
use anyhow::{Context, Result, ensure};
use chrono::Utc;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;
use uuid::Uuid;
pub(crate) use viewers::Viewer;

#[derive(Default)]
struct State {
    viewers: viewers::Viewers,
    tabs: Vec<Value>,
    browsers: std::collections::HashMap<String, stream::Handle>,
    revision: u64,
    native: std::collections::HashMap<String, desktop::Page>,
}

pub struct Registry {
    host: stream::Host,
    desktop: Option<desktop::Commands>,
    state: Mutex<State>,
    epoch: Uuid,
    pub events: broadcast::Sender<Arc<Value>>,
    palettes: broadcast::Sender<Arc<Value>>,
}
impl Registry {
    pub fn new(preferences: Option<std::path::PathBuf>) -> Self {
        Self {
            host: stream::Host::detect(preferences),
            desktop: None,
            state: Mutex::default(),
            epoch: Uuid::new_v4(),
            events: broadcast::channel(256).0,
            palettes: broadcast::channel(1).0,
        }
    }
}

pub fn handles(method: &str) -> bool {
    matches!(
        method,
        "preview.open"
            | "preview.reportProfiles"
            | "preview.clearProfile"
            | "subscribeHtmlPreviewTheme"
            | "preview.close"
            | "preview.list"
            | "preview.reportStatus"
            | "preview.resize"
            | "preview.adjust"
    )
}

fn url(raw: &str) -> Result<String, Value> {
    let fail = |reason: &str| json!({"_tag":"PreviewInvalidUrlError","reason":reason,"inputLength":raw.encode_utf16().count(),"cause":"Invalid preview URL"});
    let text = raw.trim();
    if text.is_empty() {
        return Err(fail("empty"));
    }
    let explicit = text.contains("://")
        || text.to_ascii_lowercase().starts_with("http:")
        || text.to_ascii_lowercase().starts_with("https:");
    if !explicit
        && text.split_once(':').is_some_and(|(prefix, suffix)| {
            prefix
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
                && !suffix.split(['/', '?', '#']).next().is_some_and(|port| {
                    !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit())
                })
        })
    {
        return Err(fail("unsupported-protocol"));
    }
    let candidate = if explicit {
        text.to_owned()
    } else {
        format!("https://{text}")
    };
    let mut parsed = url::Url::parse(&candidate).map_err(|_| fail("parse"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(fail("unsupported-protocol"));
    }
    if !explicit
        && matches!(
            parsed.host_str(),
            Some("localhost" | "127.0.0.1" | "0.0.0.0" | "[::1]" | "[::]")
        )
    {
        parsed = url::Url::parse(&format!("http://{text}")).map_err(|_| fail("parse"))?;
    }
    if parsed.as_str().len() > 2048 || !parsed.username().is_empty() || parsed.password().is_some()
    {
        return Err(fail("parse"));
    }
    Ok(parsed.to_string())
}

fn viewport(v: &Value) -> Result<Value> {
    if v["_tag"] == "fill" {
        return Ok(json!({"_tag":"fill"}));
    }
    let width = v["width"].as_u64().context("Width")?;
    let height = v["height"].as_u64().context("Height")?;
    ensure!(
        (240..=3840).contains(&width)
            && (240..=3840).contains(&height)
            && width * height <= 3840 * 2160,
        "Viewport out of range"
    );
    let mut out = json!({"_tag":"freeform","width":width,"height":height});
    if v["_tag"] == "preset" {
        let preset = v["presetId"].as_str().context("Preset")?;
        ensure!(
            matches!(
                preset,
                "iphone-se"
                    | "iphone-xr"
                    | "iphone-12-pro"
                    | "iphone-14-pro-max"
                    | "pixel-7"
                    | "samsung-galaxy-s8-plus"
                    | "samsung-galaxy-s20-ultra"
                    | "ipad-mini"
                    | "ipad-air"
                    | "ipad-pro"
                    | "surface-pro-7"
                    | "surface-duo"
                    | "galaxy-z-fold-5"
                    | "asus-zenbook-fold"
                    | "samsung-galaxy-a51-71"
                    | "nest-hub"
                    | "nest-hub-max"
                    | "desktop-1920x1080"
                    | "desktop-1440x900"
                    | "laptop-1366x768"
                    | "laptop-1280x800"
                    | "ipad-pro-11"
                    | "iphone-15-pro"
                    | "pixel-8"
                    | "galaxy-s24"
            ),
            "Unknown preset"
        );
        out["_tag"] = json!("preset");
        out["presetId"] = json!(preset);
    } else {
        ensure!(v["_tag"] == "freeform", "Unknown viewport");
    }
    Ok(out)
}

fn appearance(tab: &mut Value, input: &Value) -> Result<()> {
    if let Some(color) = input.get("colorScheme") {
        ensure!(
            matches!(color.as_str(), Some("system" | "light" | "dark")),
            "Theme"
        );
        tab["colorScheme"] = color.clone();
    }
    if let Some(zoom) = input.get("zoomFactor") {
        ensure!(
            [
                0.25, 0.33, 0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2., 2.5, 3., 4.,
                5.
            ]
            .contains(&zoom.as_f64().context("Zoom")?),
            "Invalid zoom"
        );
        tab["zoomFactor"] = zoom.clone();
    }
    Ok(())
}

fn navigation(v: &Value) -> Result<Value> {
    let kind = v["_tag"].as_str().context("Navigation")?;
    if kind == "Idle" {
        return Ok(json!({"_tag":"Idle"}));
    }
    ensure!(
        matches!(kind, "Loading" | "Success" | "LoadFailed"),
        "Status"
    );
    let raw = v["url"].as_str().context("Address")?;
    let title = v["title"].as_str().context("Title")?;
    ensure!(
        title.encode_utf16().count() <= 512
            && raw.len() <= 2048
            && raw.trim() == raw
            && (raw == "about:blank"
                || (raw.starts_with("http://") || raw.starts_with("https://")) && url(raw).is_ok()),
        "Invalid navigation"
    );
    let mut result = json!({"_tag":kind,"url":raw,"title":title});
    if kind == "LoadFailed" {
        result["code"] = json!(v["code"].as_i64().context("Code")?);
        result["description"] = json!(
            v["description"]
                .as_str()
                .filter(|s| s.len() <= 4096)
                .context("Description")?
        );
        if let Some(download) = v.get("download") {
            result["download"] = json!({"id":download["id"].as_str().context("Download")?,"fileName":download["fileName"].as_str().context("Filename")?});
        }
    }
    Ok(result)
}

impl Registry {
    pub fn available(&self) -> bool {
        self.desktop.is_some() || self.host.binary.is_some()
    }
    fn emit(&self, state: &mut State, tab: &Value, mut event: Value) {
        state.revision += 1;
        event["revision"] = json!(state.revision);
        event["serverEpoch"] = json!(self.epoch);
        event["threadId"] = tab["threadId"].clone();
        event["tabId"] = tab["tabId"].clone();
        event["createdAt"] = json!(Utc::now());
        if matches!(
            event["type"].as_str(),
            Some("opened" | "resized" | "navigated")
        ) {
            event["snapshot"] = tab.clone();
        }
        let _ = self.events.send(Arc::new(event));
    }

    fn close_matching(&self, state: &mut State, matches: impl Fn(&Value) -> bool) {
        let mut at = 0;
        while at < state.tabs.len() {
            if matches(&state.tabs[at]) {
                let tab = state.tabs.remove(at);
                if let Some(id) = tab["tabId"].as_str() {
                    state.browsers.remove(id);
                    state.native.remove(id);
                }
                self.emit(state, &tab, json!({"type":"closed"}));
            } else {
                at += 1;
            }
        }
    }

    pub fn call(
        &self,
        viewer: &viewers::Viewer,
        request: &Value,
        access: Permissions,
        method: &str,
        input: Value,
    ) -> Result<ServiceReply, Value> {
        if !matches!(method, "preview.list" | "subscribeHtmlPreviewTheme") && !access.preview {
            return Err(
                json!({"_tag":"EnvironmentAuthorizationError","requiredScope":auth::PREVIEW,"message":"Preview control is disabled."}),
            );
        }
        if method == "preview.reportProfiles" {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !state.report_profiles(viewer, input) {
                return Err(json!({"_tag":"InvalidBrowserProfiles"}));
            }
            return Ok((Value::Null, None));
        }
        if method == "preview.clearProfile" {
            let profile=viewers::profile_id(&input["profileId"]).ok_or_else(||json!({"_tag":"PreviewClearProfileError","profileId":input["profileId"],"cause":"Invalid profile"}))?;
            if profile != "incognito" {
                // Electron clears the partition. Discard this server's matching navigation state.
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                self.close_matching(&mut state, |tab| {
                    tab["profileId"].as_str().unwrap_or("default") == profile
                });
            }
            return Ok((Value::Null, None));
        }
        let thread = input["threadId"].as_str().unwrap_or("");
        let id = input["tabId"].as_str().unwrap_or("");
        let invalid = || json!({"_tag":"PreviewSessionLookupError","threadId":thread,"tabId":id});
        if thread.trim().is_empty()
            || thread.trim() != thread
            || thread.len() > 512
            || input.get("tabId").is_some() && id.is_empty()
        {
            return Err(invalid());
        }
        let mut state = self.state.lock().map_err(|_| invalid())?;
        let response = match method {
            "subscribeHtmlPreviewTheme" => {
                if !state.watch_theme(viewer, request, &input) {
                    return Err(invalid());
                }
                return Ok((json!(true), Some(self.palettes.subscribe())));
            }
            "preview.list" => {
                let mut sessions = state
                    .tabs
                    .iter()
                    .filter(|tab| tab["threadId"] == thread)
                    .collect::<Vec<_>>();
                sessions.sort_by_key(|tab| tab["updatedAt"].as_str());
                json!({"sessions":sessions,"serverEpoch":self.epoch,"revision":state.revision})
            }
            "preview.open" => {
                if matches!(input.get("runtime"),Some(v) if v!="desktop" && (v!="server" || !self.available()))
                    || state.tabs.len() >= 128
                {
                    return Err(json!({"_tag":"PreviewControlRequiredError","tabId":id}));
                }
                let nav = match input.get("url") {
                    None => json!({"_tag":"Idle"}),
                    Some(v) => {
                        json!({"_tag":"Loading","url":url(v.as_str().ok_or_else(invalid)?)?,"title":""})
                    }
                };
                let mut tab = json!({"threadId":thread,"tabId":format!("tab_{}",Uuid::new_v4().simple()),
                    "navStatus":nav,"canGoBack":false,"canGoForward":false,"viewport":{"_tag":"fill"},"updatedAt":Utc::now()});
                if let Some(v) = input.get("viewport") {
                    tab["viewport"] = viewport(v).map_err(|_| invalid())?;
                }
                if let Some(v) = input.get("profileId") {
                    tab["profileId"] = json!(viewers::profile_id(v).ok_or_else(invalid)?);
                } else if let Some(profile) = state.default_profile(viewer) {
                    tab["profileId"] = json!(profile);
                }
                if input["reveal"].is_boolean() {
                    tab["reveal"] = input["reveal"].clone();
                }
                if let Some(runtime) = input.get("runtime") {
                    tab["runtime"] = runtime.clone();
                    if runtime == "server" && self.desktop.is_none() {
                        tab["headless"] = json!(true);
                    }
                }
                appearance(&mut tab, &input).map_err(|_| invalid())?;
                if tab["runtime"] == "server" && self.desktop.is_some() {
                    state.native.insert(
                        tab["tabId"].as_str().unwrap().to_owned(),
                        desktop::Page::default(),
                    );
                }
                state.tabs.push(tab.clone());
                self.emit(&mut state, &tab, json!({"type":"opened"}));
                tab
            }
            "preview.close" => {
                self.close_matching(&mut state, |tab| {
                    tab["threadId"] == thread && (id.is_empty() || tab["tabId"] == id)
                });
                Value::Null
            }
            _ => {
                let slot = state
                    .tabs
                    .iter()
                    .position(|tab| tab["threadId"] == thread && tab["tabId"] == id)
                    .ok_or_else(invalid)?;
                let mut tab = state.tabs[slot].clone();
                let mut event = json!({"type":"resized"});
                match method {
                    "preview.resize" => {
                        tab["viewport"] = viewport(&input["viewport"]).map_err(|_| invalid())?;
                        if let Some(browser) = state.browsers.get(id) {
                            let _ = browser
                                .tx
                                .try_send(stream::Action::Resize(tab["viewport"].clone()));
                        }
                    }
                    "preview.adjust" => {
                        appearance(&mut tab, &input).map_err(|_| invalid())?;
                        if input["hardReload"] == true {
                            event["request"]["hardReload"] = json!(true)
                        }
                        if matches!(input["clear"].as_str(), Some("cookies" | "cache")) {
                            event["request"]["clear"] = input["clear"].clone();
                        }
                    }
                    "preview.reportStatus" => {
                        if tab["headless"] == true {
                            return Err(invalid());
                        }
                        if tab["loginMode"] == true {
                            return Ok((Value::Null, None));
                        }
                        let nav = navigation(&input["navStatus"]).map_err(|_| invalid())?;
                        for key in ["canGoBack", "canGoForward"] {
                            tab[key] = json!(input[key].as_bool().ok_or_else(invalid)?);
                        }
                        if nav["_tag"] == "LoadFailed" {
                            event = nav.clone();
                            event.as_object_mut().unwrap().remove("_tag");
                            event["type"] = json!("failed");
                            event["canGoBack"] = tab["canGoBack"].clone();
                            event["canGoForward"] = tab["canGoForward"].clone();
                        } else {
                            event["type"] = json!("navigated");
                        }
                        tab["navStatus"] = nav;
                    }
                    _ => return Err(invalid()),
                }
                tab["updatedAt"] = json!(Utc::now());
                state.tabs[slot] = tab.clone();
                self.emit(&mut state, &tab, event);
                if method == "preview.reportStatus" {
                    Value::Null
                } else {
                    tab
                }
            }
        };
        Ok((response, None))
    }
}
