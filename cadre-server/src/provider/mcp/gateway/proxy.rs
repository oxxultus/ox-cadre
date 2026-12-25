use super::*;
use axum::{
    Router,
    body::{Body, Bytes},
    extract::State,
    http::{HeaderMap, Method, StatusCode},
    response::Response,
    routing::get,
};
use futures_util::stream;
use tokio::net::TcpListener;

#[derive(Clone)]
struct Lifetime {
    revoked: watch::Receiver<()>,
    closed: watch::Receiver<()>,
}
impl Lifetime {
    async fn ended(&mut self) {
        tokio::select! {
            _=self.revoked.changed()=>{},
            _=self.closed.changed()=>{},
        }
    }
}

pub(super) struct Route {
    lifetime: Lifetime,
    resource: String,
    client: reqwest::Client,
    credentials: Arc<credentials::Credentials>,
    local: String,
    host: String,
    limit: Arc<tokio::sync::Semaphore>,
}

impl Route {
    pub(super) fn new(url: &str, grant: &Grant, closed: watch::Receiver<()>) -> Result<Self> {
        Ok(Self {
            lifetime: Lifetime {
                revoked: grant.revoked.subscribe(),
                closed,
            },
            resource: url.to_owned(),
            client: client()?,
            credentials: grant.credentials.clone(),
            local: format!("Bearer {}", nonce()),
            host: String::new(),
            limit: Arc::new(tokio::sync::Semaphore::new(8)),
        })
    }

    pub(super) async fn listen(mut self, name: &str) -> Result<Value> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        self.host = listener.local_addr()?.to_string();
        let settings = json!({"type":"http","name":name,"url":format!("http://{}/mcp",self.host),
            "headers":[{"name":"Authorization","value":self.local}]});
        let mut lifetime = self.lifetime.clone();
        let router = Router::new()
            .route("/mcp", get(forward).post(forward).delete(forward))
            .with_state(Arc::new(self));
        tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async move { lifetime.ended().await })
                .await;
        });
        Ok(settings)
    }
}

// Only MCP protocol headers cross the boundary. Never relay browser credentials or redirects.
async fn forward(
    State(route): State<Arc<Route>>,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, StatusCode> {
    if headers.get("host").is_none_or(|v| v != route.host.as_str())
        || headers.contains_key("origin")
        || headers
            .get("authorization")
            .is_none_or(|v| v != route.local.as_str())
    {
        return Err(StatusCode::FORBIDDEN);
    }
    if method == Method::HEAD {
        return Err(StatusCode::METHOD_NOT_ALLOWED);
    }
    let permit = route
        .limit
        .clone()
        .try_acquire_owned()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let mut life = route.lifetime.clone();
    let access = tokio::select! {
        biased;
        _=life.ended()=>return Err(StatusCode::UNAUTHORIZED),
        result=route.credentials.access(&route.resource)=>result.map_err(|_|StatusCode::UNAUTHORIZED)?,
    };
    let mut request = route
        .client
        .request(method.clone(), &route.resource)
        .bearer_auth(&access)
        .timeout(Duration::from_secs(600));
    for header in [
        "accept",
        "mcp-session-id",
        "mcp-protocol-version",
        "last-event-id",
    ] {
        if let Some(value) = headers.get(header) {
            request = request.header(header, value);
        }
    }
    if method == Method::POST {
        request = request
            .header("content-type", "application/json")
            .body(body);
    }
    let response = tokio::select! {
        biased;
        _=life.ended()=>return Err(StatusCode::UNAUTHORIZED),
        reply=request.send()=>reply.map_err(|_|StatusCode::BAD_GATEWAY)?,
    };
    if response.status() == StatusCode::UNAUTHORIZED {
        route.credentials.rejected(&access).await;
    }
    if response.status().is_redirection() {
        return Err(StatusCode::BAD_GATEWAY);
    }
    let mut output = Response::builder().status(response.status());
    for header in [
        "content-type",
        "mcp-session-id",
        "mcp-protocol-version",
        "retry-after",
    ] {
        if let Some(value) = response.headers().get(header) {
            output = output.header(header, value);
        }
    }
    let chunks = stream::try_unfold(
        (response, life, permit),
        |(mut response, mut life, permit)| async move {
            tokio::select! {
                biased;
                _=life.ended()=>Ok::<_,std::io::Error>(None),
                chunk=response.chunk()=>Ok(chunk.map_err(|_|std::io::Error::other("MCP stream failed"))?.map(|bytes|(bytes,(response,life,permit)))),
            }
        },
    );
    output
        .body(Body::from_stream(chunks))
        .map_err(|_| StatusCode::BAD_GATEWAY)
}
