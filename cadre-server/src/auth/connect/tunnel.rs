use super::*;
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    task::JoinHandle,
    time::{sleep, timeout},
};

#[derive(Default)]
pub(super) struct Connector {
    task: Mutex<Option<JoinHandle<()>>>,
    status: watch::Sender<Value>,
    route: Mutex<Option<String>>,
    runtime: Mutex<Option<Value>>,
}
impl Connector {
    pub fn stop(&self) {
        if let Some(t) = self.task.lock().unwrap().take() {
            t.abort()
        }
        self.route.lock().unwrap().take();
    }
    pub fn hostname(&self) -> Option<String> {
        self.route.lock().unwrap().clone()
    }
    pub fn start(&self, app: &App, link: &Arc<Link>) {
        let link = link.clone();
        let weak = Arc::downgrade(app);
        *self.task.lock().unwrap() = Some(tokio::spawn(async move {
            let keys = async {
                loop {
                    link.verified.notified().await;
                    let Some(app) = weak.upgrade() else { return };
                    let Some(host) = app.cloud.as_ref().filter(|h| h.matches(&link)) else {
                        return;
                    };
                    let delay = link.follow(host).await;
                    drop(app);
                    sleep(delay).await;
                }
            };
            let tunnel = async {
                if !link.managed() {
                    return std::future::pending::<()>().await;
                }
                let mut delay = 1;
                loop {
                    let Some(app) = weak.upgrade() else { return };
                    let Some(host) = app.cloud.as_ref().filter(|h| h.matches(&link)) else {
                        return;
                    };
                    let result = launch(&app, host, &link).await;
                    drop(app);
                    link.tunnel.route.lock().unwrap().take();
                    let failure = if result.is_ok() {
                        "spawn-failed"
                    } else {
                        "origin-unconfirmed"
                    };
                    if link.tunnel.status.borrow()["status"] != "failed" {
                        link.tunnel.status.send_replace(
                            json!({"status":"failed","providerKind":"cloudflare_tunnel",
                        "failure":failure,"reason":"The managed tunnel is not running."}),
                        );
                    }
                    sleep(Duration::from_secs(delay)).await;
                    delay = (delay * 2).min(60);
                }
            };
            tokio::select! {
                _=keys=>{}, _=tunnel=>{}, _=super::activity::run(&weak,&link)=>{},
                _=link.rejected.notified()=>{
                    let Some(app)=weak.upgrade() else{return};
                    let Some(host)=&app.cloud else{return};
                    let _guard=host.gate.lock().await;
                    if host.reject(&app,&link).is_err(){eprintln!("Could not persist Connect revocation.");}
                }
            }
        }));
    }
    pub async fn confirmed(&self) -> Response {
        let mut status = self.status.subscribe();
        let result = timeout(Duration::from_secs(25), async {
            loop {
                let snapshot = status.borrow_and_update().clone();
                if !snapshot.is_null() {
                    return snapshot;
                }
                if status.changed().await.is_err() {
                    return Value::Null;
                }
            }
        })
        .await
        .unwrap_or_else(|_| json!({"status":"disabled"}));
        if result["status"] == "running" {
            private(json!({"ok":true,"endpointRuntimeStatus":result}))
        } else {
            (StatusCode::SERVICE_UNAVAILABLE,Json(json!({"_tag":"EnvironmentCloudEndpointUnavailableError",
            "message":"The environment is linked but the managed endpoint is unavailable.","endpointRuntimeStatus":result}))).into_response()
        }
    }
}

async fn register(host: &Host, link: &Link) -> Result<Value> {
    let runtime = link.runtime();
    let proof = |action: &str, id: Option<&str>| {
        let mut v = host.claims(link.issuer(), Utc::now().timestamp(), 60);
        v["action"] = json!(action);
        v["origin"] = host.origin();
        v["cloudUserId"] = json!(link.user());
        if let Some(id) = id {
            v["tunnelId"] = json!(id)
        }
        host.identity.sign("t3-env-managed-tunnel-recovery+jwt", v)
    };
    if let Some(id) = runtime["tunnelId"].as_str() {
        let res = link
            .post(
                host,
                "tunnel/recovery",
                json!({"cloudUserId":link.user(),"tunnelId":id,
            "origin":host.origin(),"proof":proof("register",Some(id))}),
            )
            .await?;
        if res["status"] == "ready" {
            return Ok(runtime);
        }
        ensure!(res["status"] == "recovery_required", "Invalid registration");
    }
    let res = link
        .post(
            host,
            "tunnel",
            json!({"cloudUserId":link.user(),"origin":host.origin(),"proof":proof("recover",None)}),
        )
        .await?;
    let fresh = res["endpointRuntime"].clone();
    ensure!(
        fresh["providerKind"] == "cloudflare_tunnel",
        "Invalid provider"
    );
    field(&fresh, "connectorToken")?;
    field(&fresh, "tunnelId")?;
    let active = host.link.lock().unwrap();
    ensure!(
        active
            .as_ref()
            .is_some_and(|a| std::ptr::eq(a.as_ref(), link)),
        "Link superseded"
    );
    let mut config = link.snapshot();
    config["endpointRuntime"] = fresh.clone();
    host.save(&config, &link.keys.lock().unwrap())?;
    link.tunnel.runtime.lock().unwrap().replace(fresh.clone());
    Ok(fresh)
}
impl Link {
    pub(super) fn runtime(&self) -> Value {
        self.tunnel
            .runtime
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| self.config["endpointRuntime"].clone())
    }
    pub(super) fn snapshot(&self) -> Value {
        let mut v = self.config.clone();
        v["endpointRuntime"] = self.runtime();
        v["holdWebhooksWhileOffline"] = json!(self.hold.load(Ordering::Acquire));
        v
    }
}

async fn launch(app: &App, host: &Host, link: &Link) -> Result<()> {
    let runtime = register(host, link).await?;
    host.sync_hooks(app);
    let status = app
        .relay
        .as_ref()
        .context("No tunnel client")?
        .local_status()
        .await;
    let Some(exe) = status["executablePath"].as_str() else {
        link.tunnel.status.send_replace(json!({"status":"failed","providerKind":"cloudflare_tunnel","failure":"not-installed","reason":"Install the relay client first."}));
        bail!("Client missing")
    };
    ensure!(host.matches(link), "Link superseded");
    let mut child = tokio::process::Command::new(exe)
        .args([
            "tunnel",
            "--no-autoupdate",
            "--loglevel",
            "info",
            "--output",
            "default",
            "--metrics",
            "127.0.0.1:0",
            "run",
        ])
        .env_clear()
        .env("TUNNEL_POST_QUANTUM", "true")
        .env("TUNNEL_TOKEN", field(&runtime, "connectorToken")?)
        .current_dir(&host.dir)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut out = BufReader::new(child.stdout.take().context("Relay stdout")?).lines();
    let mut err = BufReader::new(child.stderr.take().context("Relay stderr")?).lines();
    let mut metrics = None;
    let mut logged = false;
    let mut ready = false;
    let mut wake = false;
    let mut protocol = None;
    let mut stdout = true;
    let mut stderr = true;
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    let local = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    loop {
        let line = tokio::select! {
            result=child.wait()=>{result?;return Ok(())}
            line=out.next_line(),if stdout=>{let s=line?;stdout=s.is_some();s}
            line=err.next_line(),if stderr=>{let s=line?;stderr=s.is_some();s}
            _=tick.tick(),if metrics.is_some()=>{
                let port=metrics.unwrap();
                let base=format!("http://127.0.0.1:{port}");
                let config=net::json(local.get(format!("{base}/config")),256*1024).await.unwrap_or_default();
                let rule=config["config"]["ingress"].as_array().into_iter().flatten().find(|v|v["hostname"].is_string());
                let route=rule.filter(|v|v["service"]==format!("http://127.0.0.1:{}",host.port)).and_then(|v|v["hostname"].as_str())
                    .filter(|name|name.len()<=253 && !name.is_empty() && name.bytes().all(|b|b.is_ascii_alphanumeric()||b==b'.'||b==b'-'));
                let count=net::json(local.get(format!("{base}/ready")),4096).await.ok().and_then(|v|v["readyConnections"].as_u64()).unwrap_or_default();
                let route=route.filter(|_|count>0);
                *link.tunnel.route.lock().unwrap()=route.map(str::to_owned);
                ready=route.is_some();
                if ready{
                    link.tunnel.status.send_replace(json!({"status":"running","providerKind":"cloudflare_tunnel","pid":child.id(),
                        "tunnelId":runtime["tunnelId"],"readyConnections":count,"protocol":protocol}));
                    if !link.hold.load(Ordering::Acquire){wake=false;}
                    else if !wake {
                        wake=link.post(host,"hooks/wake",json!({})).await.is_ok();
                    }
                }else{
                    wake=false;
                    link.tunnel.status.send_replace(Value::Null);
                }
                continue
            }
        };
        if let Some(line) = line {
            if let Some((_, after)) = line.split_once("Starting metrics server on 127.0.0.1:")
                && let Some((port, _)) = after.split_once("/metrics")
                && let Ok(n) = port.parse::<u16>()
                && n != 0
            {
                metrics = Some(n)
            }
            if line.contains("Registered tunnel connection") {
                logged = true;
                protocol = line
                    .split_whitespace()
                    .find_map(|s| s.strip_prefix("protocol="))
                    .filter(|s| matches!(*s, "quic" | "http2"))
                    .map(str::to_string);
            }
            if logged && !ready {
                tick.reset_immediately();
                logged = false;
            }
        }
    }
}

pub(super) async fn check(connected: Option<(&Host, &Link)>) -> Value {
    let at = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let fail = |cause: &str, reason: &str, fix: &str| json!({"status":"unreachable","checkedAt":at,"cause":cause,"reason":reason,"hint":null,"fix":fix});
    let Some((host, link)) = connected.filter(|(_, l)| l.managed()) else {
        return fail(
            "not_linked",
            "This environment has no managed tunnel.",
            "Connect this environment with a managed tunnel.",
        );
    };
    let facts = link.tunnel.status.borrow().clone();
    if facts["status"] == "failed" {
        return fail(
            "connector_not_running",
            "The connector is not running.",
            "Check the installed relay client and the connection.",
        );
    }
    let Some(name) = link
        .tunnel
        .hostname()
        .filter(|_| facts["status"] == "running")
    else {
        return fail(
            "connector_not_ready",
            "The connector is starting.",
            "Retry once the connector is ready.",
        );
    };
    match edge(&name).await {
        Ok(v) if v["environmentId"] == host.env && host.matches(link) => {
            json!({"status":"reachable","checkedAt":at,"readyConnections":facts["readyConnections"],"protocol":facts["protocol"]})
        }
        _ => fail(
            "edge_unreachable",
            "The environment did not respond through the tunnel.",
            "Check routing to this host.",
        ),
    }
}
async fn edge(name: &str) -> Result<Value> {
    net::json(
        net::client()?.get(format!("https://{name}/.well-known/t3/environment")),
        32768,
    )
    .await
}
