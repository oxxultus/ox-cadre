use super::*;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Query, Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::net::Ipv4Addr;
use tower_http::cors::CorsLayer;
#[derive(Deserialize)]
struct Challenge {
    challenge: Option<String>,
}

async fn readiness(State(app): State<App>, Query(input): Query<Challenge>) -> Response {
    let Some(secret) = &app.readiness_secret else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(challenge) = input
        .challenge
        .filter(|s| !s.is_empty() && s.encode_utf16().count() <= 128)
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key length");
    mac.update(b"t3-desktop-readiness:");
    mac.update(challenge.as_bytes());
    format!("{:x}", mac.finalize().into_bytes()).into_response()
}

pub(super) fn routes(
    app: App,
    port: u16,
    public: Option<String>,
    private: Option<Ipv4Addr>,
) -> Router {
    use tower_http::compression::{CompressionLayer, CompressionLevel};
    let compression = CompressionLayer::new().quality(CompressionLevel::Fastest);
    let proxied = public.is_some();
    let (authority, mut origins) = if let Some(origin) = public {
        (
            origin["https://".len()..].to_owned(),
            vec![origin.parse().expect("validated origin")],
        )
    } else if let Some(ip) = private {
        (
            format!("{ip}:{port}"),
            vec![
                format!("http://{ip}:{port}")
                    .parse()
                    .expect("private origin"),
            ],
        )
    } else {
        (
            format!("127.0.0.1:{port}"),
            vec![
                format!("http://127.0.0.1:{port}")
                    .parse()
                    .expect("loopback origin"),
                header::HeaderValue::from_static("cadre://app"),
                header::HeaderValue::from_static("cadre-dev://app"),
            ],
        )
    };
    let dev = app
        .dev_origin
        .clone()
        .filter(|_| !proxied && private.is_none());
    if let Some(url) = &dev {
        origins.push(url.parse().expect("validated origin"));
    }
    let forwarded = Arc::downgrade(&app);
    let cors = CorsLayer::new()
        .allow_origin(origins.clone())
        .allow_credentials(true)
        .max_age(std::time::Duration::from_secs(600))
        .expose_headers([
            header::WWW_AUTHENTICATE,
            header::ETAG,
            header::CONTENT_RANGE,
            header::CONTENT_ENCODING,
        ])
        .allow_methods([axum::http::Method::GET, axum::http::Method::POST])
        .allow_headers([
            header::AUTHORIZATION,
            header::CONTENT_TYPE,
            header::CONTENT_ENCODING,
            header::IF_NONE_MATCH,
            header::IF_MODIFIED_SINCE,
            header::RANGE,
            header::HeaderName::from_static("dpop"),
            header::HeaderName::from_static("x-t3-orchestration-protocol"),
            header::HeaderName::from_static("traceparent"),
            header::HeaderName::from_static("b3"),
        ]);
    let router = Router::new();
    let router = if !proxied && private.is_none() {
        router
            .route("/.well-known/cadre/cli", post(auth::local_command))
            .route(
                "/api/agent-mail/messages",
                get(workflows::mailbox::receive)
                    .post(workflows::mailbox::reply)
                    .layer(DefaultBodyLimit::max(65536)),
            )
            .route(
                "/api/agent-mail/mcp",
                post(workflows::mailbox::mcp).layer(DefaultBodyLimit::max(65536)),
            )
    } else {
        router
    };
    router
        .route("/api/attachments/upload/{token}", post(assets::upload))
        .route("/api/assets/{token}/{*name}", get(assets::download))
        .route(
            "/.well-known/t3/environment",
            get(|State(app): State<App>| async move { Json(app.environment()) }),
        )
        .route("/.well-known/t3/desktop-readiness", get(readiness))
        .route("/oauth/token", post(auth::exchange))
        .route(
            "/.well-known/oauth-protected-resource",
            get(auth::oauth::resource),
        )
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(auth::oauth::resource),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(auth::oauth::metadata),
        )
        .route("/oauth/mcp/authorize", get(auth::oauth::authorize))
        .route("/oauth/mcp/approval", post(auth::oauth::approval))
        .route("/oauth/mcp/register", post(auth::oauth::register))
        .route("/oauth/mcp/decision", post(auth::oauth::decide))
        .route("/oauth/mcp/token", post(auth::peer::token))
        .route("/oauth/mcp/revoke", post(auth::peer::revoke))
        .route(
            "/api/peer-link/client-pairing",
            post(auth::peer::client_pairing),
        )
        .route("/api/links/thread/stream", get(peers::thread::stream))
        .route("/api/links/thread/history", get(peers::thread::history))
        .route(
            "/api/orchestration/threads/{thread_id}/history",
            get(rpc::history).layer(compression.clone()),
        )
        .route("/api/links/thread/item", get(peers::thread::item))
        .route("/api/links/handoff/projects", get(peers::handoff::projects))
        .route("/mcp", post(peers::handoff::mcp::handle))
        .route("/api/links/handoff/import", post(peers::handoff::import))
        .route("/api/auth/pairing-token", post(auth::access::pair))
        .route(
            "/api/guest/redeem",
            post(guest::redeem).layer(axum::extract::DefaultBodyLimit::max(8192)),
        )
        .route("/api/guest/session", get(guest::check))
        .route("/api/guest/stream", get(guest::stream))
        .route("/api/guest/item", get(guest::load))
        .route("/api/guest/history", get(guest::load))
        .route("/api/guest/attachment", get(guest::load))
        .route("/api/guest/command-output", get(guest::output))
        .route("/api/guest/media", get(guest::load))
        .route("/api/guest/render", get(guest::load))
        .route(
            "/api/guest/messages",
            post(guest::submit).layer(axum::extract::DefaultBodyLimit::max(
                10 * 1024 * 1024 + 65536,
            )),
        )
        .route(
            "/api/auth/pairing-links/revoke",
            post(auth::access::revoke_pair),
        )
        .route(
            "/api/auth/clients/revoke",
            post(auth::access::revoke_client),
        )
        .route(
            "/api/auth/clients/revoke-others",
            post(auth::access::revoke_others),
        )
        .route("/api/auth/browser-session", post(auth::browser_session))
        .route("/api/auth/session", get(auth::session))
        .merge(auth::connect::routes())
        .merge(speech::routes())
        .route("/api/auth/websocket-ticket", post(auth::ticket))
        .route("/api/auth/websocket-ticket/rpc", post(auth::ticket))
        .route("/api/preview/open", post(preview::stream::open))
        .route("/api/preview-stream/ws", get(preview::stream::socket))
        .route(
            "/api/preview-stream/upload",
            post(preview::stream::upload).layer(DefaultBodyLimit::max(64 * 1024 * 1024)),
        )
        .route(
            "/api/preview-stream/download",
            get(preview::stream::download),
        )
        .route("/api/preview/tunnel", get(preview::tunnel::handle))
        .route("/api/auth/websocket-ticket/media", post(auth::media_ticket))
        .route(
            "/api/device-hub/{*path}",
            axum::routing::any(devices::proxy::handle),
        )
        .route(
            "/api/hooks/{id}/{token}",
            post(scheduled::webhook::handle)
                .put(scheduled::webhook::handle)
                .patch(scheduled::webhook::handle)
                .get(scheduled::webhook::handle)
                .layer(DefaultBodyLimit::max(1024 * 1024)),
        )
        .route("/api/projects", get(rpc::projects))
        .route("/api/pull-requests/diff", post(git::pull_request_diff))
        .route("/api/projects/mutate", post(rpc::mutate_project))
        .route(
            "/api/orchestration/shell",
            get(rpc::shell).layer(compression.clone()),
        )
        .route("/api/orchestration/threads/{thread_id}", get(rpc::thread))
        .route(
            "/api/orchestration/threads/{thread_id}/bounded",
            get(rpc::bounded).layer(compression.clone()),
        )
        .route(
            "/api/orchestration/threads/{thread_id}/transcript",
            get(rpc::transcript),
        )
        .route("/ws", get(rpc::upgrade))
        .fallback(get(web::serve))
        .layer(DefaultBodyLimit::max(16 * 1024))
        .route(
            "/api/observability/v1/traces",
            post(diagnostics::traces::upload).layer(DefaultBodyLimit::max(2 * 1024 * 1024)),
        )
        .layer(middleware::from_fn_with_state(
            app.clone(),
            auth::dpop::guard,
        ))
        .layer(cors)
        .layer(middleware::from_fn(
            move |mut request: Request, next: Next| {
                let originless = !request.headers().contains_key(header::ORIGIN);
                // Sandboxed HTML has an opaque origin. The asset handler accepts it only
                // for related resources under a live project page grant.
                let page_asset = request.method() == axum::http::Method::GET
                    && request.uri().path().starts_with("/api/assets/")
                    && request
                        .headers()
                        .get_all(header::ORIGIN)
                        .iter()
                        .map(|v| v.as_bytes())
                        .eq([b"null".as_slice()]);
                let media_viewer = preview::stream::mobile_upgrade(&request);
                let headers = request.headers();
                let host = headers.get_all(header::HOST).iter();
                let origin = headers.get_all(header::ORIGIN).iter();
                let protocol = headers.get_all("x-forwarded-proto").iter();
                let forwarded_host = headers.get(header::HOST).and_then(|h| h.to_str().ok());
                let tunnel = !proxied
                    && private.is_none()
                    && headers.contains_key("x-forwarded-proto")
                    && forwarded_host.is_some_and(|name| {
                        headers.get_all(header::HOST).iter().count() == 1
                            && headers
                                .get_all("x-forwarded-proto")
                                .iter()
                                .map(|v| v.as_bytes())
                                .eq([b"https".as_slice()])
                            && forwarded.upgrade().is_some_and(|app| {
                                app.direct.serves(name)
                                    || app.cloud.as_ref().and_then(|h| h.hostname()).as_deref()
                                        == Some(name)
                            })
                            && (originless
                                || media_viewer
                                || page_asset
                                || headers
                                    .get_all(header::ORIGIN)
                                    .iter()
                                    .map(|v| v.as_bytes())
                                    .eq([format!("https://{name}").as_bytes()]))
                    });
                let from_dev = dev.as_deref().is_some_and(|url| {
                    let Some((_, authority)) = url.split_once("://") else {
                        return false;
                    };
                    headers
                        .get_all(header::HOST)
                        .iter()
                        .map(|h| h.as_bytes())
                        .eq([authority.as_bytes()])
                        && (originless
                            || media_viewer
                            || page_asset
                            || headers
                                .get_all(header::ORIGIN)
                                .iter()
                                .map(|v| v.as_bytes())
                                .eq([url.as_bytes()]))
                        && headers.get("x-forwarded-proto").is_none()
                        && request.uri().path() != "/.well-known/cadre/cli"
                });
                let allowed = tunnel
                    || from_dev
                    || host.map(|v| v.as_bytes()).eq([authority.as_bytes()])
                        && (originless
                            || media_viewer
                            || page_asset
                            || origin.count() == 1
                                && headers
                                    .get(header::ORIGIN)
                                    .is_some_and(|v| origins.contains(v)))
                        && private.is_none_or(|ip| {
                            forwarded
                                .upgrade()
                                .is_some_and(|app| app.direct.accepts(ip))
                        })
                        && if proxied {
                            protocol.map(|v| v.as_bytes()).eq([b"https".as_slice()])
                        } else {
                            protocol.count() == 0
                        };
                let remote = private.is_some() || tunnel || proxied || from_dev;
                async move {
                    if !allowed
                        || (remote && request.uri().path() == "/.well-known/t3/desktop-readiness")
                    {
                        return StatusCode::FORBIDDEN.into_response();
                    }
                    // Mark a direct socket only after rejecting client-supplied forwarding headers.
                    if private.is_some() {
                        request.headers_mut().insert(
                            "x-forwarded-proto",
                            header::HeaderValue::from_static("http"),
                        );
                    }
                    let mut reply = next.run(request).await;
                    // Packaged Electron strips the renderer origin even on preflight requests.
                    if originless && !remote {
                        reply
                            .headers_mut()
                            .remove(header::ACCESS_CONTROL_ALLOW_CREDENTIALS);
                        reply.headers_mut().insert(
                            header::ACCESS_CONTROL_ALLOW_ORIGIN,
                            header::HeaderValue::from_static("*"),
                        );
                    }
                    reply.headers_mut().insert(
                        header::CACHE_CONTROL,
                        header::HeaderValue::from_static("no-store"),
                    );
                    reply
                }
            },
        ))
        .with_state(app)
}
