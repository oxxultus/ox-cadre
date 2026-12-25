//! Opt-in GitHub App device flow. Secrets live only in the server process and its gh commands.
use super::{Git, github};
use crate::{
    App,
    auth::{Permissions, SETTINGS_WRITE},
    command::required,
    net,
};
use anyhow::{Context, Result, ensure};
use reqwest::Client;
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use tokio::{
    process::Command,
    sync::watch,
    time::{Instant, sleep, timeout_at},
};
use uuid::Uuid;

pub(crate) struct SignIn {
    client_id: String,
    client: Client,
    state: Mutex<State>,
    #[cfg(test)]
    fixture: Option<String>,
}

#[derive(Default)]
struct State {
    pending: Option<Arc<Flow>>,
    session: Option<Session>,
}
struct Session {
    token: String,
    login: String,
    expires: Instant,
}
struct Flow {
    owner: Uuid,
    device: String,
    interval: u64,
    expires: Instant,
    cancelled: watch::Sender<bool>,
    waiter: tokio::sync::Mutex<()>,
}

impl SignIn {
    pub(super) fn new(client_id: String) -> Result<Arc<Self>> {
        ensure!(
            (4..=128).contains(&client_id.len())
                && client_id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-')),
            "Invalid GitHub app client id"
        );
        Ok(Arc::new(Self {
            client_id,
            client: net::client()?,
            state: Mutex::default(),
            #[cfg(test)]
            fixture: None,
        }))
    }
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn endpoint(&self, path: &str) -> String {
        #[cfg(test)]
        if let Some(base) = &self.fixture {
            return format!("{base}{path}");
        }
        if path.starts_with("/login/") {
            format!("https://github.com{path}")
        } else {
            format!("https://api.github.com{path}")
        }
    }
    pub(crate) fn signed_in(&self) -> bool {
        self.lock()
            .session
            .as_ref()
            .is_some_and(|s| s.expires > Instant::now())
    }
    pub(crate) fn logout(&self) {
        let mut state = self.lock();
        if let Some(flow) = state.pending.take() {
            flow.cancelled.send_replace(true);
        }
        state.session = None;
    }
    fn token(&self) -> Option<String> {
        self.lock()
            .session
            .as_ref()
            .filter(|s| s.expires > Instant::now())
            .map(|s| s.token.clone())
    }
    async fn start(&self, owner: Uuid) -> Result<Value> {
        let data = net::json(
            self.client
                .post(self.endpoint("/login/device/code"))
                .json(&json!({"client_id":self.client_id})),
            16384,
        )
        .await?;
        let device = required(&data, "device_code")?.to_owned();
        let code = required(&data, "user_code")?;
        ensure!(
            device.len() <= 512
                && code.len() <= 64
                && data["verification_uri"] == "https://github.com/login/device",
            "Invalid GitHub device response"
        );
        let ttl = data["expires_in"]
            .as_u64()
            .filter(|v| (1..=3600).contains(v))
            .context("Missing code lifetime")?;
        let flow = Flow {
            owner,
            device,
            expires: Instant::now() + Duration::from_secs(ttl),
            interval: data["interval"].as_u64().unwrap_or(5).clamp(1, 60),
            cancelled: watch::channel(false).0,
            waiter: Default::default(),
        };
        let mut state = self.lock();
        ensure!(
            state
                .pending
                .as_ref()
                .is_none_or(|p| p.expires <= Instant::now() || p.owner == owner),
            "Another client is signing in"
        );
        if let Some(previous) = state.pending.replace(Arc::new(flow)) {
            previous.cancelled.send_replace(true);
        }
        Ok(
            json!({"userCode":code,"verificationUri":data["verification_uri"],"expiresAt":chrono::Utc::now().timestamp_millis()+ttl as i64*1000}),
        )
    }
    fn flow(&self, owner: Uuid) -> Option<Arc<Flow>> {
        self.lock()
            .pending
            .as_ref()
            .filter(|p| p.owner == owner)
            .cloned()
    }
    fn cancel(&self, owner: Uuid) {
        let mut state = self.lock();
        if state.pending.as_ref().is_some_and(|p| p.owner == owner)
            && let Some(p) = state.pending.take()
        {
            p.cancelled.send_replace(true);
        }
    }
    async fn poll(&self, flow: &Flow) -> Result<Session, &'static str> {
        let mut interval = flow.interval;
        loop {
            sleep(Duration::from_secs(interval)).await;
            let data=net::json(self.client.post(self.endpoint("/login/oauth/access_token")).json(&json!({"client_id":self.client_id,
                "device_code":flow.device,"grant_type":"urn:ietf:params:oauth:grant-type:device_code"})),16384).await.map_err(|_|"failed")?;
            match data["error"].as_str() {
                Some("authorization_pending") => continue,
                Some("slow_down") => {
                    interval = data["interval"]
                        .as_u64()
                        .unwrap_or(interval + 5)
                        .max(interval + 1)
                        .min(300);
                    continue;
                }
                Some("access_denied") => return Err("denied"),
                Some("expired_token") => return Err("expired"),
                Some(_) => return Err("failed"),
                None => {}
            }
            let token = required(&data, "access_token")
                .map_err(|_| "failed")?
                .to_owned();
            if token.len() > 4096 {
                return Err("failed");
            }
            let expiry = data["expires_in"].as_u64().unwrap_or(8 * 3600).min(86400);
            let expires = Instant::now() + Duration::from_secs(expiry);
            let user = net::json(
                self.client.get(self.endpoint("/user")).bearer_auth(&token),
                128 * 1024,
            )
            .await
            .map_err(|_| "failed")?;
            let login = required(&user, "login").map_err(|_| "failed")?.to_owned();
            if expires <= Instant::now() {
                return Err("expired");
            }
            return Ok(Session {
                token,
                login,
                expires,
            });
        }
    }
    async fn wait(&self, owner: Uuid) -> Result<(String, Instant), &'static str> {
        let flow = self.flow(owner).ok_or("not-started")?;
        let _waiter = flow.waiter.try_lock().map_err(|_| "failed")?;
        let mut cancel = flow.cancelled.subscribe();
        let result = tokio::select! {
            _=cancel.wait_for(|v|*v)=>Err("cancelled"),
            result=timeout_at(flow.expires,self.poll(&flow))=>result.unwrap_or(Err("expired")),
        };
        let mut state = self.lock();
        if !state
            .pending
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &flow))
        {
            return Err("cancelled");
        }
        state.pending = None;
        let session = result?;
        let outcome = (session.login.clone(), session.expires);
        state.session = Some(session);
        Ok(outcome)
    }
    async fn covered(&self, repo: &str, token: &str) -> Result<bool> {
        ensure!(
            repo.len() <= 256 && github::repository(&format!("https://github.com/{repo}"))? == repo,
            "Invalid repository"
        );
        let owner = repo.split_once('/').context("Missing owner")?.0;
        let read = |path: String| {
            net::json(
                self.client.get(self.endpoint(&path)).bearer_auth(token),
                2 * 1024 * 1024,
            )
        };
        for page in 1..=10 {
            let response = read(format!("/user/installations?per_page=100&page={page}")).await?;
            let entries = response["installations"]
                .as_array()
                .context("Missing installations")?;
            if let Some(entry) = entries.iter().find(|e| {
                e["account"]["login"]
                    .as_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case(owner))
            }) {
                if entry["repository_selection"] == "all" {
                    return Ok(true);
                }
                let id = entry["id"].as_u64().context("Missing installation")?;
                for page in 1..=10 {
                    let response = read(format!(
                        "/user/installations/{id}/repositories?per_page=100&page={page}"
                    ))
                    .await?;
                    let list = response["repositories"]
                        .as_array()
                        .context("Missing repositories")?;
                    if list.iter().any(|r| {
                        r["full_name"]
                            .as_str()
                            .is_some_and(|name| name.eq_ignore_ascii_case(repo))
                    }) {
                        return Ok(true);
                    }
                    if list.len() < 100 {
                        return Ok(false);
                    }
                }
                return Ok(true);
            }
            if entries.len() < 100 {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

impl Git {
    pub(super) fn github_auth(&self, cmd: &mut Command) -> Result<()> {
        if let Some(auth) = &self.sign_in {
            cmd.env(
                "GH_TOKEN",
                auth.token().context("GitHub App sign-in required")?,
            );
        }
        Ok(())
    }
}

pub(super) async fn call(
    app: &App,
    access: Permissions,
    owner: Uuid,
    method: &str,
    input: &Value,
) -> Result<Value, Value> {
    let auth = app
        .git
        .as_ref()
        .and_then(|g| g.sign_in.as_ref())
        .filter(|_| input["provider"] == "github" && input["host"] == "github.com");
    if method == "sourceControl.appAccess" {
        let status = if let Some(auth) = auth
            && let Some(token) = auth.token()
        {
            let repo = input["repository"].as_str().unwrap_or_default();
            if auth.covered(repo, &token).await.unwrap_or(true) {
                "covered"
            } else {
                "not-covered"
            }
        } else {
            "signed-out"
        };
        return Ok(json!({"status":status}));
    }
    if !access.settings_write {
        return Err(
            json!({"_tag":"EnvironmentAuthorizationError","message":"Cannot manage GitHub sign-in.","requiredScope":SETTINGS_WRITE}),
        );
    }
    let fail = |reason: &str| {
        json!({"_tag":"SourceControlSignInError","provider":input["provider"],"host":input["host"],"reason":reason,
        "detail":match reason{"unsupported"=>"Configure a GitHub App client ID on this server first.","not-started"=>"No active sign-in for this client.","denied"=>"GitHub access denied.","expired"=>"Code expired.","cancelled"=>"Sign-in cancelled.",_=>"Could not complete GitHub sign-in."}})
    };
    let auth = auth.ok_or_else(|| fail("unsupported"))?;
    match method {
        "sourceControl.signInStart" => auth.start(owner).await.map_err(|_| fail("failed")),
        "sourceControl.signInWait" => {
            let (login, expires) = auth.wait(owner).await.map_err(fail)?;
            app.settings.notify();
            let weak = Arc::downgrade(app);
            tokio::spawn(async move {
                tokio::time::sleep_until(expires).await;
                if let Some(app) = weak.upgrade()
                    && let Some(git) = &app.git
                    && let Some(auth) = &git.sign_in
                {
                    {
                        let mut state = auth.lock();
                        if state.session.as_ref().is_none_or(|s| s.expires != expires) {
                            return;
                        }
                        state.session = None;
                    }
                    app.settings.notify();
                    app.pr_refreshes.invalidate(Some(git)).await;
                }
            });
            app.pr_refreshes.invalidate(app.git.as_ref()).await;
            Ok(json!({"account":login}))
        }
        _ => {
            auth.cancel(owner);
            Ok(Value::Null)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json, Router,
        http::HeaderMap,
        routing::{get, post},
    };

    #[tokio::test]
    async fn device_code_and_session_belong_to_the_originating_client() {
        let server=Router::new()
            .route("/login/device/code",post(||async {Json(json!({"user_code":"TEST-CODE","device_code":"private-device","verification_uri":"https://github.com/login/device","expires_in":300,"interval":1}))}))
            .route("/login/oauth/access_token",post(|Json(body):Json<Value>|async move{
                assert_eq!(body["device_code"],"private-device");
                Json(json!({"access_token":"local-test-token","expires_in":120}))
            }))
            .route("/user",get(|headers:HeaderMap|async move{
                assert_eq!(headers["authorization"],"Bearer local-test-token");
                Json(json!({"login":"fixture"}))
            }))
            .route("/user/installations",get(||async {Json(json!({"installations":[{"id":2,"account":{"login":"org"},"repository_selection":"selected"}]}))}))
            .route("/user/installations/2/repositories",get(||async{Json(json!({"repositories":[{"full_name":"org/project"}]}))}));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut auth = SignIn::new("fixture".into()).unwrap();
        let client = Arc::get_mut(&mut auth).unwrap();
        client.fixture = Some(format!("http://{}", listener.local_addr().unwrap()));
        client.client = Client::builder().no_proxy().build().unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
        let owner = Uuid::new_v4();
        let other = Uuid::new_v4();
        let prompt = auth.start(owner).await.unwrap();
        assert_eq!(prompt["userCode"], "TEST-CODE");
        assert!(!prompt.to_string().contains("private-device"));
        assert!(auth.start(other).await.is_err());
        assert_eq!(auth.wait(other).await.unwrap_err(), "not-started");
        auth.cancel(other);
        assert!(auth.flow(owner).is_some());
        auth.cancel(owner);
        assert!(auth.wait(owner).await.is_err());
        auth.start(owner).await.unwrap();
        assert_eq!(auth.wait(owner).await.unwrap().0, "fixture");
        let token = auth.token().unwrap();
        assert!(auth.covered("Org/project", &token).await.unwrap());
        assert!(!auth.covered("org/other", &token).await.unwrap());
        let root = tempfile::tempdir().unwrap();
        let settings =
            crate::settings::Settings::open(root.path(), Some(auth.clone()), false).unwrap();
        let public = settings.config(&json!({})).to_string();
        assert!(public.contains("REDACTED") && !public.contains(&token));
        assert!(!root.path().join("settings.json").exists());
        auth.logout();
        assert!(auth.token().is_none());
        task.abort();
    }
}
