use super::*;
use crate::App;
use axum::{
    Json,
    body::Bytes,
    extract::{
        Multipart, Query, State as Extract,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use std::{path::PathBuf, time::Duration};
use tokio::sync::{mpsc, oneshot, watch};

pub(super) struct Host {
    pub(super) binary: Option<PathBuf>,
    preferences: Option<PathBuf>,
    pub(super) slots: Arc<tokio::sync::Semaphore>,
}
impl Host {
    pub(super) fn detect(preferences: Option<PathBuf>) -> Self {
        let binary = if cfg!(any(unix, windows)) {
            std::env::var_os("CADRE_BROWSER_BIN")
                .map(PathBuf::from)
                .into_iter()
                .chain(
                    [
                        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
                        "/Applications/Chromium.app/Contents/MacOS/Chromium",
                        "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
                        "/usr/bin/chromium",
                        "/usr/bin/google-chrome",
                        "/usr/bin/chromium-browser",
                    ]
                    .map(PathBuf::from),
                )
                .chain(
                    ["PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"]
                        .into_iter()
                        .filter(|_| cfg!(windows))
                        .filter_map(std::env::var_os)
                        .flat_map(|base| {
                            let base = PathBuf::from(base);
                            [
                                r"Google\Chrome\Application\chrome.exe",
                                r"Microsoft\Edge\Application\msedge.exe",
                                r"BraveSoftware\Brave-Browser\Application\brave.exe",
                                r"Chromium\Application\chrome.exe",
                            ]
                            .map(move |exe| base.join(exe))
                        }),
                )
                .find(|p| p.is_absolute() && p.is_file())
        } else {
            None
        };
        Self {
            binary,
            preferences,
            slots: Arc::new(tokio::sync::Semaphore::new(8)),
        }
    }
    fn system_links(&self) -> bool {
        self.preferences.as_ref().is_some_and(|p| {
            crate::settings::read(p, json!({}))
                .ok()
                .is_none_or(|s| s["browserLinkTarget"] != "app")
        })
    }
}

pub(crate) async fn open(
    Extract(app): Extract<App>,
    headers: HeaderMap,
    Json(input): Json<Value>,
) -> Response {
    let Some((access, _, _)) = app.auth.media(&headers, None) else {
        return auth::invalid();
    };
    if !access.preview {
        return auth::scope_required(auth::PREVIEW);
    }
    let Some(url) = input["url"].as_str().filter(|s| {
        s.encode_utf16().count() <= 2048
            && url::Url::parse(s).is_ok_and(|u| {
                matches!(u.scheme(), "http" | "https")
                    && u.has_host()
                    && u.username().is_empty()
                    && u.password().is_none()
            })
    }) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some(thread) = input["threadId"].as_str().filter(|t| !t.trim().is_empty()) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let preview = &app.preview;
    if preview.host.system_links() {
        return Json(json!({"target":"system"})).into_response();
    }
    let runtime = if preview.available() {
        "server"
    } else {
        "desktop"
    };
    match preview.call(&preview.viewer(),&Value::Null,access,"preview.open",json!({"threadId":thread,"url":url,"runtime":runtime,"reveal":true})){
        Ok(_)=>Json(json!({"target":"app"})).into_response(),
        Err(_)=>(StatusCode::INTERNAL_SERVER_ERROR,Json(json!({"_tag":"EnvironmentInternalError","code":"internal_error","reason":"preview_open_failed","traceId":Uuid::new_v4().to_string(),"detail":"Cannot open a browser tab."}))).into_response(),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Target {
    thread_id: String,
    tab_id: String,
    ws_ticket: Option<String>,
    max_width: Option<u32>,
    max_height: Option<u32>,
    interactive: Option<bool>,
    paused: Option<bool>,
    chooser: Option<String>,
    id: Option<String>,
}
pub(super) struct Subscriber {
    pub id: Uuid,
    pub channel: mpsc::Sender<Message>,
    pub alive: watch::Receiver<()>,
    pub operate: bool,
    pub paused: bool,
    pub width: u32,
    pub height: u32,
    pub busy: bool,
    pub pending: bool,
}
pub(super) enum Action {
    #[cfg(any(unix, windows))]
    Agent {
        name: String,
        args: Value,
        reply: oneshot::Sender<anyhow::Result<Value>>,
    },
    Join(Subscriber),
    Leave(Uuid),
    Input(Uuid, Value),
    Resize(Value),
    Upload {
        chooser: String,
        owner: watch::Receiver<()>,
        files: Vec<(String, Bytes)>,
        reply: oneshot::Sender<bool>,
    },
    Download {
        id: String,
        reply: oneshot::Sender<Option<(String, Bytes)>>,
    },
}
type Sender = mpsc::Sender<Action>;
pub(super) struct Handle {
    pub tx: Sender,
    _close: oneshot::Sender<()>,
}

pub(super) fn actor(app: &App, target: &Target, create: bool) -> Result<Sender, StatusCode> {
    let mut state = app
        .preview
        .state
        .lock()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let tab = state
        .tabs
        .iter()
        .find(|t| {
            t["threadId"] == target.thread_id
                && t["tabId"] == target.tab_id
                && t["runtime"] == "server"
        })
        .ok_or(StatusCode::NOT_FOUND)?;
    if tab["loginMode"] == true {
        return Err(StatusCode::FORBIDDEN);
    }
    if let Some(actor) = state
        .browsers
        .get(&target.tab_id)
        .filter(|a| !a.tx.is_closed())
    {
        return Ok(actor.tx.clone());
    }
    if !create {
        return Err(StatusCode::NOT_FOUND);
    }
    #[cfg(any(unix, windows))]
    {
        let slot = app
            .preview
            .host
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
        let (tx, rx) = mpsc::channel(128);
        let (close, closed) = oneshot::channel();
        let owner = Arc::downgrade(app);
        let tab = tab.clone();
        let source = if let Some(desktop) = &app.preview.desktop {
            let page = state
                .native
                .get_mut(&target.tab_id)
                .ok_or(StatusCode::NOT_FOUND)?;
            super::pipe::Source::Desktop(page.connect(
                desktop.clone(),
                &target.thread_id,
                &target.tab_id,
            ))
        } else {
            super::pipe::Source::Chrome(
                app.preview
                    .host
                    .binary
                    .clone()
                    .ok_or(StatusCode::SERVICE_UNAVAILABLE)?,
            )
        };
        tokio::spawn(async move {
            let _slot = slot;
            super::session::run(owner, source, tab, rx, closed).await;
        });
        state.browsers.insert(
            target.tab_id.clone(),
            Handle {
                tx: tx.clone(),
                _close: close,
            },
        );
        Ok(tx)
    }
    #[cfg(not(any(unix, windows)))]
    Err(StatusCode::SERVICE_UNAVAILABLE)
}

// The bundled mobile WebView has a file/opaque origin on iOS and localhost on Android.
// Parse exactly as socket() does so this exception can never fall back to cookie auth.
pub(crate) fn mobile_upgrade(request: &axum::extract::Request) -> bool {
    let headers = request.headers();
    request.uri().path() == "/api/preview-stream/ws"
        && request.method() == axum::http::Method::GET
        && headers
            .get(header::UPGRADE)
            .is_some_and(|h| h.as_bytes().eq_ignore_ascii_case(b"websocket"))
        && headers.get_all(header::ORIGIN).iter().count() == 1
        && matches!(
            headers.get(header::ORIGIN).map(|v| v.as_bytes()),
            Some(b"null" | b"file://" | b"https://localhost")
        )
        && Query::<Target>::try_from_uri(request.uri()).is_ok_and(|q| {
            q.ws_ticket
                .as_deref()
                .is_some_and(|ticket| !ticket.is_empty())
        })
}

pub(crate) async fn socket(
    Extract(app): Extract<App>,
    headers: HeaderMap,
    Query(target): Query<Target>,
    ws: WebSocketUpgrade,
) -> Result<Response, StatusCode> {
    let (access, expires, mut revoked) = app
        .auth
        .media(&headers, target.ws_ticket.as_deref())
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let actor = actor(&app, &target, true)?;
    let id = Uuid::new_v4();
    let (channel, rx) = mpsc::channel(16);
    let viewer = Subscriber {
        id,
        channel,
        alive: revoked.clone(),
        operate: access.preview && target.interactive != Some(false),
        paused: target.paused.unwrap_or(false),
        width: target.max_width.unwrap_or(1280).clamp(1, 7680),
        height: target.max_height.unwrap_or(800).clamp(1, 4320),
        busy: false,
        pending: false,
    };
    Ok(ws
        .max_message_size(256 * 1024)
        .on_upgrade(move |ws| async move {
            let life = (expires - Utc::now()).to_std().unwrap_or_default();
            tokio::select! {biased;
                _=revoked.changed()=>{},
                _=tokio::time::sleep(life)=>{},
                _=bridge(ws,&actor,viewer,rx)=>{}
            }
            let _ = actor.send(Action::Leave(id)).await;
        }))
}
async fn bridge(
    mut ws: WebSocket,
    actor: &Sender,
    viewer: Subscriber,
    mut rx: mpsc::Receiver<Message>,
) {
    let id = viewer.id;
    if actor.send(Action::Join(viewer)).await.is_err() {
        return;
    }
    loop {
        tokio::select! {
            outgoing=rx.recv()=>{
                let Some(msg)=outgoing else{break};
                if !matches!(tokio::time::timeout(Duration::from_secs(10),ws.send(msg)).await,Ok(Ok(()))){break}
            }
            incoming=ws.recv()=>match incoming{
                Some(Ok(Message::Text(text)))=>{
                    if let Ok(input)=serde_json::from_str(&text) && actor.send(Action::Input(id,input)).await.is_err(){break}
                }
                Some(Ok(Message::Ping(_)|Message::Pong(_)))=>{},
                _=>break,
            }
        }
    }
}
pub(crate) async fn upload(
    Extract(app): Extract<App>,
    headers: HeaderMap,
    Query(q): Query<Target>,
    mut form: Multipart,
) -> Result<StatusCode, StatusCode> {
    let (permissions, expires, mut revoked) = app
        .auth
        .media(&headers, q.ws_ticket.as_deref())
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if !permissions.preview {
        return Err(StatusCode::FORBIDDEN);
    }
    let actor = actor(&app, &q, false)?;
    let chooser = q.chooser.ok_or(StatusCode::BAD_REQUEST)?;
    let _slot = app
        .readers
        .clone()
        .try_acquire_owned()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let mut files = Vec::new();
    while let Some(part) = form
        .next_field()
        .await
        .map_err(|_| StatusCode::BAD_REQUEST)?
    {
        let name = part
            .file_name()
            .filter(|n| {
                !n.is_empty()
                    && *n != "."
                    && *n != ".."
                    && n.len() <= 240
                    && !n.contains(['/', '\\', '\0'])
                    && !n.contains(char::is_control)
            })
            .ok_or(StatusCode::BAD_REQUEST)?
            .to_owned();
        if part.name() != Some("file") || files.len() >= 32 {
            return Err(StatusCode::BAD_REQUEST);
        }
        files.push((
            name,
            part.bytes()
                .await
                .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?,
        ))
    }
    if expires <= Utc::now() || revoked.has_changed().unwrap_or(true) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let (reply, rx) = oneshot::channel();
    actor
        .try_send(Action::Upload {
            chooser,
            owner: revoked.clone(),
            files,
            reply,
        })
        .map_err(|_| StatusCode::CONFLICT)?;
    tokio::select! {
        _=revoked.changed()=>Err(StatusCode::UNAUTHORIZED),
        result=rx=>if result==Ok(true){Ok(StatusCode::NO_CONTENT)}else{Err(StatusCode::CONFLICT)}
    }
}
pub(crate) async fn download(
    Extract(app): Extract<App>,
    headers: HeaderMap,
    Query(q): Query<Target>,
) -> Result<Response, StatusCode> {
    let (_, expires, mut revoked) = app
        .auth
        .media(&headers, q.ws_ticket.as_deref())
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let actor = actor(&app, &q, false)?;
    let (reply, rx) = oneshot::channel();
    actor
        .try_send(Action::Download {
            id: q.id.ok_or(StatusCode::BAD_REQUEST)?,
            reply,
        })
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let (name, bytes) = tokio::select! {
        _=revoked.changed()=>return Err(StatusCode::UNAUTHORIZED),
        result=rx=>result.ok().flatten().ok_or(StatusCode::NOT_FOUND)?
    };
    if expires <= Utc::now() {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let encoded: String = url::form_urlencoded::byte_serialize(name.as_bytes()).collect();
    Ok((
        [
            (
                header::CONTENT_DISPOSITION,
                format!(
                    "attachment; filename*=UTF-8''{}",
                    encoded.replace('+', "%20")
                ),
            ),
            (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; sandbox".to_owned(),
            ),
            (header::CACHE_CONTROL, "private, no-store".to_owned()),
        ],
        bytes,
    )
        .into_response())
}

#[cfg(test)]
#[test]
fn mobile_origin_exception_requires_an_unambiguous_media_ticket() {
    let upgrade = |path: &str, origin: &str, query: &str| {
        let request = axum::http::Request::builder()
            .uri(format!("{path}?threadId=t&tabId=b{query}"))
            .header(header::ORIGIN, origin)
            .header(header::UPGRADE, "websocket")
            .body(axum::body::Body::empty())
            .unwrap();
        mobile_upgrade(&request)
    };
    let path = "/api/preview-stream/ws";
    for origin in ["null", "file://", "https://localhost"] {
        assert!(upgrade(path, origin, "&wsTicket=ticket"));
        assert!(!upgrade(path, origin, ""));
        assert!(!upgrade(path, origin, "&wsTicket="));
        assert!(!upgrade(path, origin, "&wsTicket=a&wsTicket=b"));
    }
    assert!(!upgrade("/ws", "null", "&wsTicket=ticket"));
    assert!(!upgrade(path, "https://example.org", "&wsTicket=ticket"));
}
