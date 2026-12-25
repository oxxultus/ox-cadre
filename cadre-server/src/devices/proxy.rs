//! Only device media routes cross this boundary. Never forward Cadre headers, tickets or redirects.
use crate::{App, auth::MediaLease};
use axum::{
    body::{Body, to_bytes},
    extract::{
        FromRequestParts, Request, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::{SinkExt, StreamExt, stream};
use tokio::time::{Duration, timeout};
use tokio_tungstenite::tungstenite::Message as Frame;

fn permission(path: &str, method: &Method, upgrade: bool) -> Option<bool> {
    if upgrade {
        return match path {
            "/api/devices/ws" => Some(false),
            "/vendor/serve-sim/helper/ws" | "/vendor/serve-emu/ws" => Some(true),
            _ => None,
        };
    }
    let read = method == Method::GET || method == Method::HEAD;
    if !read && method != Method::POST {
        return None;
    }
    match path {
        "/api/devices"
        | "/vendor/serve-sim/api"
        | "/vendor/serve-sim/api/event-log"
        | "/vendor/serve-sim/api/event-log/events"
        | "/vendor/serve-sim/appstate"
        | "/vendor/serve-emu/api"
        | "/vendor/serve-emu/api/devices"
        | "/vendor/serve-emu/api/accessibility"
        | "/vendor/serve-emu/health" => read.then_some(false),
        "/vendor/serve-emu/api/screenshot" | "/vendor/serve-sim/api/screenshot" => Some(false),
        "/vendor/serve-emu/webrtc/offer" | "/vendor/serve-emu/webrtc/close" => {
            (!read).then_some(false)
        }
        "/vendor/serve-emu/api/stream-mode"
        | "/vendor/serve-emu/api/stream-settings"
        | "/vendor/serve-emu/api/fold" => Some(!read),
        _ => {
            let (id, action) = path
                .strip_prefix("/vendor/serve-sim/helper/")?
                .split_once('/')?;
            if id.is_empty()
                || id.len() > 256
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
            {
                return None;
            }
            match action {
                "stream.mjpeg"
                | "stream.avcc"
                | "config"
                | "health"
                | "ax"
                | "foreground"
                | "panel/1/stream.avcc"
                | "panel/3/stream.avcc" => read.then_some(false),
                "webrtc/offer" | "webrtc/close" => (!read).then_some(false),
                _ => None,
            }
        }
    }
}

async fn bridge(mut socket: WebSocket, url: String, origin: String) -> anyhow::Result<()> {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let mut req = url.into_client_request()?;
    req.headers_mut().insert(header::ORIGIN, origin.parse()?);
    let (mut upstream, _) = timeout(
        Duration::from_secs(8),
        tokio_tungstenite::connect_async(req),
    )
    .await??;
    loop {
        tokio::select! {
            packet=socket.recv()=>match packet.transpose()?{
                Some(Message::Text(s))=>upstream.send(Frame::Text(s.to_string().into())).await?,
                Some(Message::Binary(b))=>upstream.send(Frame::Binary(b)).await?,
                Some(Message::Close(_))|None=>break,
                _=>(),
            },
            packet=upstream.next()=>match packet.transpose()?{
                Some(Frame::Text(s))=>socket.send(Message::Text(s.to_string().into())).await?,
                Some(Frame::Binary(b))=>socket.send(Message::Binary(b)).await?,
                Some(Frame::Close(_))|None=>break,
                _=>(),
            }
        }
    }
    Ok(())
}

pub(crate) async fn handle(
    State(app): State<App>,
    request: Request,
) -> Result<Response, StatusCode> {
    let (mut parts, body) = request.into_parts();
    let uri = &parts.uri;
    let path = uri
        .path()
        .strip_prefix("/api/device-hub")
        .ok_or(StatusCode::NOT_FOUND)?;
    let upgrade = parts.headers.contains_key(header::UPGRADE);
    let operate = permission(path, &parts.method, upgrade).ok_or(StatusCode::NOT_FOUND)?;
    let raw = uri.query().unwrap_or_default();
    if raw.len() > 8192 {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut ticket = None;
    let mut params = Vec::new();
    for (name, value) in url::form_urlencoded::parse(raw.as_bytes()) {
        match name.as_ref() {
            "wsTicket" if ticket.is_none() => ticket = Some(value),
            "hostId" if value == "local" => (),
            "hostId" | "wsTicket" => return Err(StatusCode::BAD_REQUEST),
            _ => params.push((name, value)),
        }
    }
    let (access, expires, revoked) = app
        .auth
        .media(&parts.headers, ticket.as_deref())
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if operate && !access.editable {
        return Err(StatusCode::FORBIDDEN);
    }
    let devices = &app.devices;
    let enabled = devices.enabled.subscribe();
    let origin = devices
        .origin
        .as_ref()
        .filter(|_| *enabled.borrow())
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let slot = devices
        .media_slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let mut lease = MediaLease::new(slot, expires, revoked, enabled);
    let mut url =
        url::Url::parse(&format!("{origin}{path}")).map_err(|_| StatusCode::BAD_REQUEST)?;
    if !params.is_empty() {
        url.query_pairs_mut().extend_pairs(params);
    }
    if upgrade {
        url.set_scheme("ws").map_err(|_| StatusCode::BAD_REQUEST)?;
        let origin = origin.clone();
        let ws = WebSocketUpgrade::from_request_parts(&mut parts, &())
            .await
            .map_err(|_| StatusCode::BAD_REQUEST)?;
        return Ok(ws.max_message_size(1024*1024).on_upgrade(move|socket|async move{
            tokio::select!{biased; _=lease.end()=>(),_=bridge(socket,url.to_string(),origin)=>()}
        }));
    }
    let mut req = devices
        .client
        .request(parts.method.clone(), url)
        .header(header::ORIGIN, origin);
    if parts.method == Method::POST {
        let bytes = to_bytes(body, 1024 * 1024)
            .await
            .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
        req = req
            .header(header::CONTENT_TYPE, "application/json")
            .body(bytes);
    }
    let response = tokio::select! {biased;
        _=lease.end()=>return Err(StatusCode::UNAUTHORIZED),
        r=timeout(Duration::from_secs(15),req.send())=>r.map_err(|_|StatusCode::GATEWAY_TIMEOUT)?.map_err(|_|StatusCode::BAD_GATEWAY)?
    };
    let status = response.status();
    if status.is_redirection() {
        return Err(StatusCode::BAD_GATEWAY);
    }
    let mime = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .filter(|s| {
            matches!(
                s.split(';').next(),
                Some(
                    "application/json"
                        | "application/octet-stream"
                        | "image/png"
                        | "image/jpeg"
                        | "video/h264"
                        | "multipart/x-mixed-replace"
                        | "text/event-stream"
                        | "text/plain"
                )
            )
        })
        .unwrap_or("application/octet-stream")
        .to_owned();
    let data = stream::try_unfold((response, lease), |(mut response, mut lease)| async move {
        tokio::select! {biased;
            _=lease.end()=>Ok::<_,reqwest::Error>(None),
            b=response.chunk()=>Ok(b?.map(|bytes|(bytes,(response,lease))))
        }
    });
    Ok((
        status,
        [
            (header::CONTENT_TYPE, mime.as_str()),
            (header::CACHE_CONTROL, "no-store, no-transform"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; sandbox",
            ),
        ],
        Body::from_stream(data),
    )
        .into_response())
}
