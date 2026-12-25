//! Desktop keeps the page's original origin. Each authenticated socket carries one loopback TCP stream.
use crate::{App, auth::MediaLease};
use axum::{
    extract::{
        Query, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use std::{
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::Semaphore,
    time::timeout,
};

pub struct Tunnel {
    server: u16,
    hub: Option<u16>,
    slots: Arc<Semaphore>,
}
impl Tunnel {
    pub fn new(server: u16, hub: Option<u16>) -> Self {
        Self {
            server,
            hub,
            slots: Arc::new(Semaphore::new(64)),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    port: std::num::NonZeroU16,
    #[serde(rename = "wsTicket")]
    ticket: Option<String>,
}

async fn bridge(ws: WebSocket, tcp: TcpStream) -> anyhow::Result<()> {
    let (mut out, mut incoming) = ws.split();
    let (mut reader, mut writer) = tcp.into_split();
    let upstream = async {
        while let Some(frame) = incoming.next().await {
            match frame? {
                Message::Binary(bytes) => writer.write_all(&bytes).await?,
                Message::Ping(_) | Message::Pong(_) => (),
                _ => break,
            }
        }
        Ok(())
    };
    let downstream = async {
        let mut buf = vec![0; 64 * 1024];
        loop {
            let n = reader.read(&mut buf).await?;
            if n == 0 {
                return Ok(());
            }
            out.send(Message::Binary(buf[..n].to_vec().into())).await?;
        }
    };
    tokio::select! { r=upstream=>r, r=downstream=>r }
}

pub async fn handle(
    State(app): State<App>,
    headers: HeaderMap,
    Query(target): Query<Target>,
    ws: WebSocketUpgrade,
) -> Result<Response, StatusCode> {
    let (access, expires, revoked) = app
        .auth
        .media(&headers, target.ticket.as_deref())
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if !access.terminal_operate {
        return Err(StatusCode::FORBIDDEN);
    }
    let Some(enabled) = app
        .settings
        .preview_tunnel
        .as_ref()
        .map(|tx| tx.subscribe())
        .filter(|rx| *rx.borrow())
    else {
        return Ok((StatusCode::FORBIDDEN, [("x-t3-tunnel-disabled", "1")]).into_response());
    };
    let port = target.port.get();
    let tunnel = &app.tunnel;
    let refused = [("x-t3-tunnel-port-refused", "1")];
    // A nested connection would bypass the host boundary or the device media allowlist.
    if tunnel.server == port || tunnel.hub == Some(port) {
        return Ok((StatusCode::FORBIDDEN, refused).into_response());
    }
    let slot = tunnel
        .slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let mut lease = MediaLease::new(slot, expires, revoked, enabled);
    let addresses = [
        SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        SocketAddr::from((Ipv6Addr::LOCALHOST, port)),
    ];
    let dial = timeout(Duration::from_secs(5), TcpStream::connect(&addresses[..]));
    let tcp = tokio::select! {
        _=lease.end()=>return Err(StatusCode::FORBIDDEN),
        result=dial=>match result {
            Ok(Ok(tcp)) => tcp,
            _ => return Ok((StatusCode::NOT_FOUND,refused).into_response()),
        }
    };
    Ok(ws
        .max_message_size(1024 * 1024)
        .max_frame_size(1024 * 1024)
        .on_upgrade(move |ws| async move {
            tokio::select! { _=lease.end()=>(), _=bridge(ws,tcp)=>() }
        }))
}
