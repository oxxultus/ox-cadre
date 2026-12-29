use super::{
    pipe::Browser,
    stream::{Action, Subscriber},
    *,
};
use crate::Server;
use axum::{body::Bytes, extract::ws::Message};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{collections::HashMap, sync::Weak, time::Duration};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

mod recording;
const DOWNLOAD_LIMIT: u64 = 64 * 1024 * 1024;
const STILL_QUALITY: u32 = 82;
const MAX_RETINA_AREA: u32 = 1920 * 1080;
const FRAME_INTERVAL: Duration = Duration::from_millis(42);
const SETTLE: Duration = Duration::from_millis(200);
const BURST: Duration = Duration::from_millis(300);

#[derive(Default)]
struct Motion {
    last_three: [Option<Instant>; 3],
    settle: Option<Instant>,
}
impl Motion {
    fn frame(&mut self, now: Instant) -> bool {
        if self.settle.is_some() {
            self.settle = Some(now + SETTLE);
            return false;
        }
        if self.last_three[0].is_some_and(|first| now.duration_since(first) <= BURST) {
            self.last_three = [None; 3];
            self.settle = Some(now + SETTLE);
            return true;
        }
        self.last_three.rotate_left(1);
        self.last_three[2] = Some(now);
        false
    }
}
struct Tab {
    app: Weak<Server>,
    id: String,
    browser: Browser,
    viewers: HashMap<Uuid, Subscriber>,
    owner: Option<Uuid>,
    generation: u64,
    viewport: Value,
    width: u32,
    height: u32,
    cap: Option<(u32, u32, u32)>,
    motion: Motion,
    refresh: Option<Instant>,
    still: Option<u64>,
    pending_acks: std::collections::VecDeque<u64>,
    next_ack: Instant,
    dialog: Value,
    chooser: Option<(String, i64, bool)>,
    downloads: HashMap<String, (String, u64)>,
    current: Option<Bytes>,
    recording: Option<recording::Recording>,
    metrics: Option<u64>,
    history: u64,
    moved: i64,
    probe: Option<(u64, Uuid, Value)>,
    select: Option<(String, i64)>,
}
fn packet(data: &Value) -> Message {
    Message::Text(data.to_string().into())
}
impl Subscriber {
    fn post(&self, data: &Value) {
        let _ = self.channel.try_send(packet(data));
    }
    fn frame(&mut self, bytes: &Bytes) {
        if self.paused {
            return;
        }
        if self.busy {
            self.pending = true;
            return;
        }
        if self
            .channel
            .try_send(Message::Binary(bytes.clone()))
            .is_ok()
        {
            self.pending = false;
            self.busy = true
        }
    }
}
pub(super) async fn run(
    app: Weak<Server>,
    source: super::pipe::Source,
    tab: Value,
    mut rx: mpsc::Receiver<Action>,
    closed: tokio::sync::oneshot::Receiver<()>,
) {
    tokio::pin!(closed);
    let opened = tokio::select! {
        _=&mut closed=>return,
        res=tokio::time::timeout(Duration::from_secs(15),Browser::connect(source))=>res,
    };
    let Ok(Ok(browser)) = opened else {
        rx.close();
        while let Some(action) = rx.recv().await {
            if let Action::Join(viewer) = action {
                viewer.post(
                    &json!({"type":"unavailable","reason":"Cannot connect to the browser tab."}),
                )
            }
        }
        return;
    };
    let mut state = Tab {
        app,
        id: tab["tabId"].as_str().unwrap_or_default().to_string(),
        browser,
        viewers: HashMap::new(),
        owner: None,
        generation: 0,
        viewport: tab["viewport"].clone(),
        width: 1280,
        height: 800,
        cap: None,
        motion: Motion::default(),
        refresh: None,
        still: None,
        pending_acks: Default::default(),
        next_ack: Instant::now(),
        dialog: Value::Null,
        chooser: None,
        downloads: HashMap::new(),
        current: None,
        recording: None,
        metrics: None,
        history: 0,
        moved: 0,
        probe: None,
        select: None,
    };
    let result = tokio::select! {
        biased;
        _=closed => Ok(()),
        res=state.serve(&mut rx, tab["navStatus"]["url"].as_str())=>res,
    };
    if result.is_err() {
        state.broadcast(&json!({"type":"unavailable","reason":"The browser connection ended."}));
    }
    state.viewers.clear();
    rx.close();
    state.browser.close().await;
}
impl Tab {
    async fn serve(
        &mut self,
        rx: &mut mpsc::Receiver<Action>,
        initial: Option<&str>,
    ) -> Result<()> {
        // The webview already navigated. A second navigation would discard form state.
        if self.browser.desktop().is_none() {
            self.resize(1280, 800).await?;
            if let Some(url) = initial {
                self.navigate(url).await?
            }
        } else {
            let metrics = self
                .browser
                .request("Page.getLayoutMetrics", json!({}))
                .await?;
            self.set_layout(&metrics);
            self.history = self
                .browser
                .send("Page.getNavigationHistory", json!({}))
                .await?;
        }
        let mut idle = Instant::now();
        loop {
            let deadline = self.motion.settle;
            let refresh = self.refresh;
            tokio::select! {
                _=tokio::time::sleep_until(refresh.unwrap_or(idle)), if refresh.is_some() => {
                    self.refresh=None;
                    if self.hidpi() && self.dialog.is_null() {
                        self.still=Some(self.browser.send("Page.captureScreenshot",json!({"format":"jpeg","quality":STILL_QUALITY,"captureBeyondViewport":false})).await?);
                    }
                }
                _=tokio::time::sleep_until(self.next_ack), if !self.pending_acks.is_empty() => {
                    if let Some(id)=self.pending_acks.pop_front() {
                        self.ack(id).await?;
                    }
                }
                _=tokio::time::sleep_until(deadline.unwrap_or(idle)), if deadline.is_some() => {
                    self.motion=Motion::default();
                    self.cast().await?;
                }
                _=tokio::time::sleep_until(idle+Duration::from_secs(120)),if self.viewers.is_empty()=>return Ok(()),
                item=rx.recv()=>{
                    let Some(item)=item else{return Ok(())};
                    if let Action::Agent{name,args,reply}=item {
                        if !reply.is_closed(){
                            let result=tokio::time::timeout(Duration::from_secs(35), self.automate(&name,&args,rx)).await.map_err(anyhow::Error::from).and_then(|r|r);
                            let _=reply.send(result);
                        }
                    } else { self.receive(item).await?; }
                    if self.viewers.is_empty(){idle=Instant::now()}
                }
                event=self.browser.next()=>self.handle(event?).await?
            }
        }
    }
    fn broadcast(&self, v: &Value) {
        for viewer in self.viewers.values() {
            viewer.post(v)
        }
    }
    fn status(&self) {
        for v in self.viewers.values() {
            let controller = match self.owner {
                None => "unclaimed",
                Some(id) if id == v.id => "you",
                _ => "another-viewer",
            };
            v.post(&json!({"type":"control","canOperate":v.operate,"controller":controller,"generation":self.generation,"dialog":self.dialog}));
        }
    }
    fn close_menu(&mut self) {
        if let Some((id, _)) = self.select.take() {
            self.broadcast(&json!({"type":"selectMenuClosed","id":id}));
        }
    }
    fn assign(&mut self, owner: Option<Uuid>) {
        if self.owner != owner {
            self.generation += 1;
            self.owner = owner;
            self.probe = None;
            self.close_menu();
            if let Some((key, _, _)) = self.chooser.take() {
                self.broadcast(&json!({"type":"fileChooserClosed","id":key}))
            }
        }
        self.status()
    }
    fn scale(&self) -> u32 {
        if self.width.saturating_mul(self.height) <= MAX_RETINA_AREA {
            2
        } else {
            1
        }
    }
    fn hidpi(&self) -> bool {
        self.cap
            .is_some_and(|(w, h, _)| w >= 2 * self.width && h >= 2 * self.height)
    }
    // Restarting a screencast on a static page need not produce a frame.
    // A newer frame, resize or pause invalidates the outstanding still.
    fn arm_refresh(&mut self) {
        self.still = None;
        self.refresh = self.hidpi().then(|| Instant::now() + SETTLE);
    }
    fn publish(&mut self, frame: Bytes) {
        for viewer in self.viewers.values_mut() {
            viewer.frame(&frame)
        }
        self.current = Some(frame);
    }
    async fn ack(&mut self, id: u64) -> Result<()> {
        self.browser
            .send("Page.screencastFrameAck", json!({"sessionId":id}))
            .await?;
        self.next_ack = Instant::now() + FRAME_INTERVAL;
        Ok(())
    }
    async fn cast(&mut self) -> Result<()> {
        let cap = self
            .viewers
            .values()
            .filter(|v| !v.paused)
            .map(|v| (v.width, v.height))
            .chain(
                self.recording
                    .as_ref()
                    .map(|_| (self.width.min(1920), self.height.min(1080))),
            )
            .reduce(|a, b| (a.0.max(b.0), a.1.max(b.1)));
        if cap.is_none() || self.recording.is_some() {
            self.motion = Motion::default();
        }
        let cap = cap.map(|(w, h)| {
            let moving = self.motion.settle.is_some();
            let scale = if moving { 1 } else { self.scale() };
            let quality = if moving { 50 } else { STILL_QUALITY };
            (
                w.min(self.width * scale),
                h.min(self.height * scale),
                quality,
            )
        });
        if cap == self.cap {
            return Ok(());
        }
        if self.cap.is_some() {
            self.browser.send("Page.stopScreencast", json!({})).await?;
            self.pending_acks.clear();
        }
        self.cap = cap;
        self.arm_refresh();
        if let Some((width, height, quality)) = cap {
            self.browser.send("Page.startScreencast",json!({"format":"jpeg","quality":quality,"maxWidth":width,"maxHeight":height,"everyNthFrame":1})).await?;
        }
        Ok(())
    }
    async fn resize(&mut self, w: u32, h: u32) -> Result<()> {
        let fixed = self.viewport["_tag"] != "fill";
        self.width = if fixed {
            self.viewport["width"].as_u64().unwrap_or(1280) as u32
        } else {
            w.clamp(240, 3840)
        };
        self.height = if fixed {
            self.viewport["height"].as_u64().unwrap_or(800) as u32
        } else {
            h.clamp(240, 2160)
        };
        if let Some(link) = self.browser.desktop() {
            link.size(self.width, self.height);
            self.read_layout().await?;
        } else {
            self.browser.send("Emulation.setDeviceMetricsOverride",json!({"width":self.width,"height":self.height,"deviceScaleFactor":self.scale(),"mobile":self.viewport["_tag"]=="preset"})).await?;
        }
        self.broadcast(&json!({"type":"viewport","width":self.width,"height":self.height}));
        self.motion = Motion::default();
        self.cast().await?;
        self.arm_refresh();
        Ok(())
    }
    async fn receive(&mut self, event: Action) -> Result<()> {
        match event {
            Action::Agent { reply, .. } => {
                let _ = reply.send(Err(anyhow::anyhow!("Browser already waiting for a page")));
            }
            Action::Join(mut v) => {
                let id = v.id;
                let control = v.operate && self.owner.is_none();
                v.post(&json!({"type":"frameCapSupported"}));
                v.post(&json!({"type":"viewport","width":self.width,"height":self.height}));
                if let Some(image) = &self.current {
                    v.frame(image)
                }
                self.viewers.insert(id, v);
                if control {
                    self.assign(Some(id))
                } else {
                    self.status()
                }
                self.cast().await?;
            }
            Action::Leave(id) => {
                self.viewers.remove(&id);
                if self.owner == Some(id) {
                    self.assign(None)
                }
                self.cast().await?;
            }
            Action::Input(id, v) => {
                let Some(viewer) = self.viewers.get_mut(&id) else {
                    return Ok(());
                };
                match v["type"].as_str() {
                    Some("ack") => {
                        viewer.busy = false;
                        if viewer.pending
                            && let Some(frame) = &self.current
                        {
                            viewer.frame(frame)
                        }
                    }
                    Some("pause" | "resume") => {
                        viewer.paused = v["type"] == "pause";
                        if let Some(frame) = &self.current {
                            viewer.frame(frame)
                        }
                        self.cast().await?;
                    }
                    Some("frameCap") => {
                        viewer.width = v["maxWidth"].as_u64().unwrap_or(1280).clamp(1, 7680) as u32;
                        viewer.height =
                            v["maxHeight"].as_u64().unwrap_or(800).clamp(1, 4320) as u32;
                        self.cast().await?;
                    }
                    _ if !viewer.operate || viewer.alive.has_changed().unwrap_or(true) => {}
                    Some("takeControl") => self.assign(Some(id)),
                    _ if self.owner != Some(id) => {}
                    Some("releaseControl") => self.assign(None),
                    Some(kind) => self.control(id, kind, &v).await?,
                    _ => {}
                }
            }
            Action::Resize(v) => {
                self.viewport = v;
                self.resize(self.width, self.height).await?;
            }
            Action::Upload {
                chooser,
                owner,
                files,
                reply,
            } => {
                let result = self.upload(&chooser, owner, files).await;
                let _ = reply.send(result.is_ok());
            }
            Action::Download { id, reply } => {
                let result = if let Some((name, size)) = self.downloads.get(&id)
                    && *size > 0
                    && *size <= DOWNLOAD_LIMIT
                {
                    let path = self.browser.downloads().join(&id);
                    tokio::fs::read(path)
                        .await
                        .ok()
                        .filter(|data| data.len() as u64 == *size)
                        .map(|v| (name.clone(), Bytes::from(v)))
                } else {
                    None
                };
                let _ = reply.send(result);
            }
        }
        Ok(())
    }
    async fn upload(
        &mut self,
        id: &str,
        owner: watch::Receiver<()>,
        files: Vec<(String, Bytes)>,
    ) -> Result<()> {
        let (key, node, multiple) = self.chooser.as_ref().context("No picker")?;
        let viewer = self
            .owner
            .and_then(|v| self.viewers.get(&v))
            .context("No owner")?;
        ensure!(
            viewer.alive.same_channel(&owner)
                && !owner.has_changed()?
                && id == key
                && (*multiple || files.len() <= 1),
            "No picker"
        );
        if files.is_empty() {
            self.chooser = None;
            self.broadcast(&json!({"type":"fileChooserClosed","id":id}));
            return Ok(());
        }
        let mut paths = vec![];
        for (i, (name, bytes)) in files.iter().enumerate() {
            let parent = self.browser.folder.path().join(format!("file-{key}-{i}"));
            tokio::fs::create_dir(&parent).await?;
            let path = parent.join(name);
            tokio::fs::write(&path, bytes).await?;
            paths.push(path)
        }
        ensure!(!owner.has_changed()?, "Session expired");
        self.browser
            .send(
                "DOM.setFileInputFiles",
                json!({"files":paths,"backendNodeId":node}),
            )
            .await?;
        self.chooser = None;
        self.broadcast(&json!({"type":"fileChooserClosed","id":id}));
        Ok(())
    }
    async fn navigate(&mut self, address: &str) -> Result<()> {
        if let Ok(url) = super::url(address)
            && url.len() <= 2048
            && url::Url::parse(&url)
                .is_ok_and(|u| u.has_host() && u.username().is_empty() && u.password().is_none())
        {
            self.browser
                .send("Page.navigate", json!({"url":url}))
                .await?;
        }
        Ok(())
    }
    async fn control(&mut self, id: Uuid, kind: &str, v: &Value) -> Result<()> {
        let point = || {
            Some((
                v["x"].as_f64()?.clamp(0., self.width as f64),
                v["y"].as_f64()?.clamp(0., self.height as f64),
            ))
        };
        let modifiers = v["modifiers"].as_u64().unwrap_or(0) & 15;
        let (method, data) = match kind {
            "mouse" | "wheel" => {
                let Some((x, y)) = point() else { return Ok(()) };
                let action = match v["action"].as_str() {
                    _ if kind == "wheel" => "mouseWheel",
                    Some("up") => "mouseReleased",
                    Some("down") => "mousePressed",
                    _ => "mouseMoved",
                };
                if action == "mousePressed" {
                    self.close_menu();
                }
                let mut data = json!({"type":action,"x":x,"y":y,"modifiers":modifiers});
                if kind == "wheel" {
                    if self.cap.is_some() && self.recording.is_none() {
                        let moving = self.motion.settle.is_some();
                        self.motion.settle = Some(Instant::now() + SETTLE);
                        if !moving {
                            self.cast().await?;
                        }
                    }
                    data["deltaX"] = v["deltaX"].clone();
                    data["deltaY"] = v["deltaY"].clone();
                } else {
                    for key in ["button", "buttons", "clickCount"] {
                        data[key] = v[key].clone()
                    }
                }
                ("Input.dispatchMouseEvent", data)
            }
            "key" => {
                let down = v["action"] == "down";
                let text = v["text"].as_str().filter(|_| down);
                (
                    "Input.dispatchKeyEvent",
                    json!({"type":if !down{"keyUp"}else if text.is_some(){"keyDown"}else{"rawKeyDown"},
                    "key":v["key"],"code":v["code"],"modifiers":modifiers,"windowsVirtualKeyCode":v["keyCode"].as_u64().unwrap_or_default(),"text":text.unwrap_or("")}),
                )
            }
            "text" => ("Input.insertText", json!({"text":v["text"]})),
            "navigate" => return self.navigate(v["url"].as_str().unwrap_or_default()).await,
            "reload" => ("Page.reload", json!({"ignoreCache":v["ignoreCache"]==true})),
            "stopLoading" => ("Page.stopLoading", json!({})),
            "history" => {
                self.moved = v["delta"].as_i64().unwrap_or(0).clamp(-1, 1);
                self.history = self
                    .browser
                    .send("Page.getNavigationHistory", json!({}))
                    .await?;
                return Ok(());
            }
            "resize" => {
                return self
                    .resize(
                        v["width"].as_u64().unwrap_or(1280).min(3840) as u32,
                        v["height"].as_u64().unwrap_or(800).min(2160) as u32,
                    )
                    .await;
            }
            "viewport" => {
                if let Ok(choice) = viewport(&v["setting"]) {
                    self.viewport = choice;
                    self.resize(self.width, self.height).await?;
                    self.update(None);
                }
                return Ok(());
            }
            "dialog" => (
                "Page.handleJavaScriptDialog",
                json!({"accept":v["accept"]==true,"promptText":v["promptText"].as_str().unwrap_or_default()}),
            ),
            "selectMenu" => {
                if let Some((offered, context)) = &self.select
                    && v["id"] == *offered
                {
                    let context = *context;
                    self.close_menu();
                    if let Some(index) = v["index"].as_u64().filter(|i| *i < 2000) {
                        self.browser.send("Runtime.evaluate",json!({"contextId":context,"expression":format!("chooseIndex({index})")})).await?;
                    }
                }
                return Ok(());
            }
            "probe" => {
                let Some((x, y)) = point() else { return Ok(()) };
                let expression = format!(
                    "(()=>{{const e=document.elementFromPoint({x},{y});return !!(e&&(e.isContentEditable||e.matches('input,textarea')));}})()"
                );
                let seq = self
                    .browser
                    .send(
                        "Runtime.evaluate",
                        json!({"expression":expression,"returnByValue":true}),
                    )
                    .await?;
                self.probe = Some((seq, id, json!({"type":"probe","x":x,"y":y})));
                return Ok(());
            }
            _ => return Ok(()),
        };
        self.browser.send(method, data).await?;
        Ok(())
    }
    fn update(&self, nav: Option<(Value, bool, bool)>) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let mut state = app.preview.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(tab) = state.tabs.iter_mut().find(|t| t["tabId"] == self.id) else {
            return;
        };
        if tab["loginMode"] == true {
            return;
        }
        let event = if let Some((status, back, next)) = nav {
            if tab["navStatus"] == status && tab["canGoBack"] == back && tab["canGoForward"] == next
            {
                return;
            }
            tab["navStatus"] = status;
            tab["canGoBack"] = json!(back);
            tab["canGoForward"] = json!(next);
            "navigated"
        } else {
            tab["viewport"] = self.viewport.clone();
            "resized"
        };
        tab["updatedAt"] = json!(Utc::now());
        let copy = tab.clone();
        app.preview.emit(&mut state, &copy, json!({"type":event}));
    }
    fn set_layout(&mut self, result: &Value) {
        let size = &result["cssLayoutViewport"];
        if let (Some(w), Some(h)) = (size["clientWidth"].as_u64(), size["clientHeight"].as_u64())
            && (1..=32768).contains(&w)
            && (1..=32768).contains(&h)
        {
            (self.width, self.height) = (w as u32, h as u32);
            self.broadcast(&json!({"type":"viewport","width":w,"height":h}));
        }
    }
    async fn read_layout(&mut self) -> Result<()> {
        if self.browser.desktop().is_some() && self.metrics.is_none() {
            self.metrics = Some(
                self.browser
                    .send("Page.getLayoutMetrics", json!({}))
                    .await?,
            );
        }
        Ok(())
    }
    async fn handle(&mut self, event: Value) -> Result<()> {
        if self.metrics.is_some_and(|id| event["id"] == id) {
            self.metrics = None;
            self.set_layout(&event["result"]);
            self.cast().await?;
            return Ok(());
        }
        self.capture(&event).await?;
        let p = &event["params"];
        match event["method"].as_str() {
            Some("Page.frameResized") => self.read_layout().await?,
            Some("Runtime.bindingCalled") if p["name"] == "reportSelect" => {
                if let Some(owner) = self.owner
                    && let Some(context) = p["executionContextId"].as_i64()
                    && let Some(payload) = p["payload"].as_str().filter(|s| s.len() <= 1024 * 1024)
                    && let Ok(Value::Object(mut menu)) = serde_json::from_str(payload)
                {
                    self.close_menu();
                    if let Some(viewer) = self.viewers.get(&owner) {
                        let key = Uuid::new_v4().to_string();
                        menu.insert("type".into(), json!("selectMenu"));
                        menu.insert("id".into(), json!(key));
                        viewer.post(&Value::Object(menu));
                        self.select = Some((key, context));
                    }
                }
            }
            Some("Runtime.executionContextsCleared") => {
                self.close_menu();
                if let Some((id, _, _)) = self.chooser.take() {
                    self.broadcast(&json!({"type":"fileChooserClosed","id":id}))
                }
            }
            Some("Page.screencastFrame") => {
                let Some(id) = p["sessionId"].as_u64() else {
                    return Ok(());
                };
                // Delay Chromium's next frame, never the input loop. Chromium has at most three frames in flight.
                if self.motion.settle.is_some()
                    && Instant::now() < self.next_ack
                    && self.pending_acks.len() < 3
                {
                    self.pending_acks.push_back(id);
                } else {
                    self.ack(id).await?;
                }
                if self.cap.is_none() {
                    return Ok(());
                }
                if let Some(data) = p["data"].as_str()
                    && let Ok(frame) = STANDARD.decode(data)
                {
                    let frame = Bytes::from(frame);
                    if self.current.as_ref() == Some(&frame) {
                        return Ok(());
                    }
                    self.still = None;
                    self.refresh = None;
                    self.publish(frame);
                    if self.cap.is_some()
                        && self.recording.is_none()
                        && self.motion.frame(Instant::now())
                    {
                        self.cast().await?;
                    }
                }
            }
            Some(
                "Page.loadEventFired" | "Page.navigatedWithinDocument" | "Page.frameNavigated",
            ) => {
                if event["method"] == "Page.loadEventFired" {
                    self.read_layout().await?;
                    self.arm_refresh();
                }
                if self.moved == 0 {
                    self.history = self
                        .browser
                        .send("Page.getNavigationHistory", json!({}))
                        .await?;
                }
            }
            Some("Page.javascriptDialogOpening") => {
                self.dialog = json!({"type":p["type"],"message":p["message"],"defaultValue":p["defaultPrompt"].as_str().unwrap_or_default()});
                self.status()
            }
            Some("Page.javascriptDialogClosed") => {
                self.dialog = Value::Null;
                self.status()
            }
            Some("Page.fileChooserOpened") => {
                if let Some(node) = p["backendNodeId"].as_i64()
                    && let Some(viewer) = self.owner.and_then(|id| self.viewers.get(&id))
                {
                    let key = Uuid::new_v4().to_string();
                    let multiple = p["mode"] == "selectMultiple";
                    viewer.post(
                        &json!({"type":"fileChooser","id":key,"multiple":multiple,"accept":""}),
                    );
                    self.chooser = Some((key, node, multiple))
                }
            }
            Some("Browser.downloadWillBegin") => {
                if let (Some(guid), Some(name)) =
                    (p["guid"].as_str(), p["suggestedFilename"].as_str())
                    && Uuid::parse_str(guid).is_ok()
                {
                    if self.downloads.len() < 32 {
                        self.downloads.insert(guid.into(), (name.to_owned(), 0));
                    } else {
                        self.browser
                            .send("Browser.cancelDownload", json!({"guid":guid}))
                            .await?;
                    }
                }
            }
            Some("Browser.downloadProgress") => {
                if let Some(guid) = p["guid"].as_str()
                    && let Some((name, size)) = self.downloads.get_mut(guid)
                {
                    let received = p["receivedBytes"].as_f64().unwrap_or_default() as u64;
                    if received > DOWNLOAD_LIMIT
                        || p["totalBytes"].as_f64().unwrap_or_default() > DOWNLOAD_LIMIT as f64
                    {
                        self.browser
                            .send("Browser.cancelDownload", json!({"guid":guid}))
                            .await?;
                        self.downloads.remove(guid);
                        let _ = tokio::fs::remove_file(self.browser.downloads().join(guid)).await;
                    } else if p["state"] == "completed" {
                        *size = received;
                        let frame = json!({"type":"download","id":guid,"fileName":name,"sizeBytes":received});
                        self.broadcast(&frame)
                    }
                }
            }
            _ if self.still.is_some_and(|id| event["id"] == id) => {
                self.still = None;
                if let Some(data) = event["result"]["data"].as_str()
                    && let Ok(frame) = STANDARD.decode(data)
                    && self.current.as_deref() != Some(frame.as_slice())
                {
                    self.publish(Bytes::from(frame));
                }
            }
            _ if event["id"] == self.history => {
                let res = &event["result"];
                let at = res["currentIndex"].as_i64().unwrap_or(-1);
                let delta = std::mem::take(&mut self.moved);
                if let Some(entries) = res["entries"].as_array()
                    && at >= 0
                    && let Some(page) = entries.get((at + delta) as usize)
                {
                    if delta != 0 {
                        self.browser
                            .send("Page.navigateToHistoryEntry", json!({"entryId":page["id"]}))
                            .await?;
                    } else if let Ok(status) = navigation(
                        &json!({"_tag":"Success","url":page["url"],"title":page["title"]}),
                    ) {
                        self.update(Some((status, at > 0, at + 1 < entries.len() as i64)))
                    }
                }
            }
            _ if self
                .probe
                .as_ref()
                .is_some_and(|(key, _, _)| event["id"] == *key) =>
            {
                if let Some((_, id, mut data)) = self.probe.take()
                    && let Some(v) = self.viewers.get(&id)
                {
                    data["editable"] = json!(event["result"]["result"]["value"] == true);
                    v.post(&data)
                }
            }
            _ => {}
        }
        Ok(())
    }
}

impl Tab {
    async fn rpc(&mut self, method: &str, params: Value) -> Result<Value> {
        let seq = self.browser.send(method, params).await?;
        self.response(seq).await
    }
    async fn response(&mut self, seq: u64) -> Result<Value> {
        loop {
            let mut event = self.browser.next().await?;
            if event["id"] == seq {
                ensure!(event.get("error").is_none(), "Browser command failed");
                return Ok(event["result"].take());
            }
            self.handle(event).await?;
        }
    }
    async fn eval(&mut self, expression: &str, wait: bool) -> Result<Value> {
        let value=self.rpc("Runtime.evaluate",json!({"expression":expression,"returnByValue":true,"awaitPromise":wait,"timeout":10000})).await?;
        ensure!(
            value.get("exceptionDetails").is_none(),
            "Page evaluation failed"
        );
        let result = &value["result"]["value"];
        ensure!(
            result.to_string().len() <= 256 * 1024,
            "Page response too large"
        );
        Ok(result.clone())
    }
    async fn automate(
        &mut self,
        name: &str,
        args: &Value,
        rx: &mut mpsc::Receiver<Action>,
    ) -> Result<Value> {
        use crate::command::required;
        let timeout =
            Duration::from_millis(args["timeoutMs"].as_u64().unwrap_or(10000).clamp(1, 30000));
        let deadline = tokio::time::Instant::now() + timeout;
        let until;
        match name {
            "preview_recording_start" => return self.record().await,
            "preview_recording_stop" => return self.finish_recording(args).await,
            "preview_navigate" => {
                let url = required(args, "url")?;
                let result = self.rpc("Page.navigate", json!({"url":url})).await?;
                ensure!(result.get("errorText").is_none(), "Navigation failed");
                if args["readiness"] == "none" {
                    return Ok(json!({}));
                }
                until = json!({"ready":args["readiness"].as_str().unwrap_or("load")});
            }
            "preview_wait_for" => {
                until = args.clone();
            }
            "preview_dialog" => {
                let mut params =
                    json!({"accept":args["accept"].as_bool().context("Missing dialog decision")?});
                if let Some(text) = args["promptText"].as_str() {
                    params["promptText"] = json!(text);
                }
                return self.rpc("Page.handleJavaScriptDialog", params).await;
            }
            "preview_set_appearance" => {
                let scheme = required(args, "colorScheme")?;
                ensure!(
                    matches!(scheme, "system" | "dark" | "light"),
                    "Unknown color scheme"
                );
                let features = if scheme == "system" {
                    json!([])
                } else {
                    json!([{"name":"prefers-color-scheme","value":scheme}])
                };
                self.rpc("Emulation.setEmulatedMedia", json!({"features":features}))
                    .await?;
                return Ok(json!({"colorScheme":scheme}));
            }
            "preview_evaluate" => {
                return Ok(
                    json!({"value":self.eval(required(args,"expression")?,args["awaitPromise"]!=false).await?}),
                );
            }
            "preview_snapshot" => {
                let mut result = self.eval(include_str!("snapshot.js"), false).await?;
                if args["includeImage"] != false {
                    let screen = self
                        .rpc(
                            "Page.captureScreenshot",
                            json!({"format":"png","captureBeyondViewport":false}),
                        )
                        .await?;
                    result["_cadrePng"] = screen["data"].clone();
                }
                return Ok(result);
            }
            "preview_act" => {
                let kind = required(args, "action")?;
                if kind == "press" {
                    let key = required(args, "key")?;
                    let code = match key {
                        "Enter" => 13,
                        "Tab" => 9,
                        "Backspace" => 8,
                        "Escape" => 27,
                        "ArrowUp" => 38,
                        "ArrowDown" => 40,
                        "ArrowRight" => 39,
                        "ArrowLeft" => 37,
                        "Delete" => 46,
                        _ => 0,
                    };
                    for event in ["keyDown", "keyUp"] {
                        let mut data = json!({"key":key,"type":event,"windowsVirtualKeyCode":code});
                        if event == "keyDown" && (key == "Enter" || key.chars().count() == 1) {
                            data["text"] = json!(if key == "Enter" { "\r" } else { key });
                        }
                        self.rpc("Input.dispatchKeyEvent", data).await?;
                    }
                    return Ok(json!({}));
                }
                let result = self
                    .eval(
                        &format!(
                            "({})({args})",
                            include_str!("locate.js").trim_end().trim_end_matches(';')
                        ),
                        false,
                    )
                    .await?;
                ensure!(result.is_object(), "Control not found");
                if kind == "type" {
                    self.rpc(
                        "Input.insertText",
                        json!({"text":args["text"].as_str().context("Missing text")?}),
                    )
                    .await?;
                } else if matches!(kind, "click" | "hover" | "drag") {
                    let button = args["button"].as_str().unwrap_or("left");
                    let count = args["clickCount"].as_u64().unwrap_or(1).clamp(1, 3);
                    let mut event = json!({"type":"mouseMoved","x":result["x"],"y":result["y"]});
                    self.rpc("Input.dispatchMouseEvent", event.clone()).await?;
                    if kind != "hover" {
                        event["button"] = json!(button);
                        event["clickCount"] = json!(count);
                        event["type"] = json!("mousePressed");
                        self.rpc("Input.dispatchMouseEvent", event.clone()).await?;
                        if kind == "drag" {
                            event["type"] = json!("mouseMoved");
                            event["buttons"] = json!(1);
                            event["x"] = result["end"]["x"].clone();
                            event["y"] = result["end"]["y"].clone();
                            self.rpc("Input.dispatchMouseEvent", event.clone()).await?;
                        }
                        event["type"] = json!("mouseReleased");
                        event["buttons"] = json!(0);
                        self.rpc("Input.dispatchMouseEvent", event).await?;
                    }
                }
                return Ok(result);
            }
            _ => anyhow::bail!("Unknown browser action"),
        }
        let expression = format!(
            "({})({until})",
            include_str!("locate.js").trim_end().trim_end_matches(';')
        );
        loop {
            if let Ok(result) = self.eval(&expression, false).await
                && result.is_object()
            {
                return Ok(result);
            }
            ensure!(tokio::time::Instant::now() < deadline, "Condition not met");
            // A sign-in wait must not hold up the viewer whose input satisfies it.
            let next = Instant::now() + Duration::from_millis(75);
            loop {
                tokio::select! {
                    biased;
                    _=tokio::time::sleep_until(next)=>break,
                    item=rx.recv()=>self.receive(item.context("Tab closed")?).await?,
                    event=self.browser.next()=>self.handle(event?).await?,
                }
            }
        }
    }
}
