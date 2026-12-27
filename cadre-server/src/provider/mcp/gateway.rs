//! Credentials are bound to the configured resource, issuer and caller.
mod credentials;
mod discovery;
mod proxy;
use super::*;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use tokio::sync::watch;
use url::Url;
use uuid::Uuid;

#[derive(Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct OAuth {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    client_secret: Option<String>,
    #[serde(skip)]
    vault: Arc<Mutex<credentials::Vault>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    authorization_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    issuer: Option<String>,
    #[serde(default)]
    scopes: Vec<String>,
    #[serde(skip)]
    state: Mutex<State>,
    #[serde(skip)]
    pub(super) signed_in: tokio::sync::Notify,
}

#[derive(Default)]
struct State {
    attempt: Option<Attempt>,
    exchanging: Option<Uuid>,
    grant: Option<Grant>,
}

struct Attempt {
    registration: discovery::Registration,
    owner: Uuid,
    origin: String,
    redirect: String,
    state: String,
    verifier: String,
    expires: Instant,
}

struct Grant {
    credentials: Arc<credentials::Credentials>,
    expires: Option<Instant>,
    id: Uuid,
    revoked: watch::Sender<()>,
}

fn nonce() -> String {
    URL_SAFE_NO_PAD.encode([*Uuid::new_v4().as_bytes(), *Uuid::new_v4().as_bytes()].concat())
}

fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(Duration::from_secs(10))
        .build()?)
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

impl OAuth {
    pub(super) fn validate(&self) -> Result<()> {
        if let Some(token) = &self.token_endpoint {
            validate_url(token)?;
        }
        if let Some(secret) = &self.client_secret {
            ensure!(
                self.client_id.is_some()
                    && !secret.is_empty()
                    && secret.len() <= 8192
                    && !secret.chars().any(char::is_control),
                "Invalid client credentials"
            );
        }
        if self.authorization_endpoint.is_some() {
            ensure!(
                self.issuer.is_none() && self.client_id.is_some(),
                "Specify client and both endpoints together"
            );
            validate_url(
                self.authorization_endpoint
                    .as_deref()
                    .context("Missing authorization endpoint")?,
            )?;
            validate_url(
                self.token_endpoint
                    .as_deref()
                    .context("Missing token endpoint")?,
            )?;
        }
        if let Some(issuer) = &self.issuer {
            validate_url(issuer)?;
        }
        ensure!(
            self.client_id
                .as_ref()
                .is_none_or(|id| !id.trim().is_empty() && id.len() <= 10240)
                && discovery::valid_scopes(&self.scopes),
            "Invalid MCP public client"
        );
        Ok(())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if state
            .grant
            .as_ref()
            .is_some_and(|v| !v.credentials.valid() || v.expires.is_some_and(|at| at <= now))
        {
            state.grant = None;
        }
        if state.attempt.as_ref().is_some_and(|v| v.expires <= now) {
            state.attempt = None;
        }
        state
    }

    pub(super) fn grant_id(&self) -> Option<Uuid> {
        self.lock().grant.as_ref().map(|g| g.id)
    }

    async fn start(&self, app: &App, viewer: Uuid, resource: &str, origin: &str) -> Result<Value> {
        let id = Uuid::new_v4();
        {
            let mut state = self.lock();
            ensure!(
                state.exchanging.is_none()
                    && state.attempt.as_ref().is_none_or(|a| a.owner == viewer),
                "Sign-in busy"
            );
            state.attempt = None;
            state.exchanging = Some(id);
        }
        let _exchange = Exchange { owner: self, id };
        let port = 20_000 + Uuid::new_v4().as_u128() % 40_000;
        let redirect = format!("http://127.0.0.1:{port}/callback");
        let registration = self.discover(resource, &redirect).await?;
        let mut url = registration.authorize.clone();
        let attempt = Attempt {
            registration,
            owner: viewer,
            origin: origin.to_owned(),
            redirect,
            state: nonce(),
            verifier: nonce(),
            expires: Instant::now() + Duration::from_secs(600),
        };
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(attempt.verifier.as_bytes()));
        url.query_pairs_mut().extend_pairs([
            ("client_id", attempt.registration.id.as_str()),
            ("response_type", "code"),
            ("redirect_uri", &attempt.redirect),
            ("state", &attempt.state),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ]);
        if chat::gmail(resource) {
            url.query_pairs_mut()
                .extend_pairs([("access_type", "offline"), ("prompt", "consent")]);
        } else {
            url.query_pairs_mut().append_pair("resource", resource);
        }
        if !attempt.registration.scopes.is_empty() {
            url.query_pairs_mut()
                .append_pair("scope", &attempt.registration.scopes.join(" "));
        }
        ensure!(url.as_str().len() <= 16384, "Authorization URL too long");
        let mut state = self.lock();
        ensure!(
            state.exchanging == Some(id) && app.auth.active(viewer),
            "Sign-in busy"
        );
        state.attempt = Some(attempt);
        Ok(json!({"authorizationUrl":url.as_str()}))
    }

    fn claim(
        &self,
        viewer: Uuid,
        pasted: &str,
        exchange: Uuid,
        origin: &str,
    ) -> Result<(Attempt, String)> {
        ensure!(pasted.len() <= 16384, "Invalid callback");
        let pasted = pasted.trim();
        let mut url = if pasted.starts_with("127.0.0.1:") {
            Url::parse(&format!("http://{pasted}"))?
        } else {
            Url::parse(pasted)?
        };
        ensure!(url.fragment().is_none(), "Invalid callback");
        let mut code = None;
        let mut returned = None;
        let mut issuer = None;
        for (key, value) in url.query_pairs() {
            match &*key {
                "state" if returned.is_none() => returned = Some(value.into_owned()),
                "code" if code.is_none() && !value.is_empty() => code = Some(value.into_owned()),
                "iss" if issuer.is_none() => issuer = Some(Url::parse(&value)?),
                "code" | "state" | "iss" | "error" => anyhow::bail!("Invalid callback"),
                _ => {}
            }
        }
        let code = code.context("Missing code")?;
        url.set_query(None);
        let mut state = self.lock();
        let pending = state.attempt.as_ref().context("Expired sign-in")?;
        ensure!(
            (!pending.registration.require_iss || issuer.is_some())
                && (pending.registration.issuer.is_none()
                    || issuer.is_none()
                    || issuer == pending.registration.issuer)
                && pending.owner == viewer
                && pending.origin == origin
                && pending.redirect == url.as_str()
                && returned.as_ref() == Some(&pending.state),
            "Mismatched sign-in"
        );
        state.exchanging = Some(exchange);
        Ok((state.attempt.take().context("Expired sign-in")?, code))
    }

    async fn complete(
        &self,
        app: &App,
        viewer: Uuid,
        resource: &str,
        origin: &str,
        callback: &str,
    ) -> Result<Value> {
        let id = Uuid::new_v4();
        let (attempt, code) = self.claim(viewer, callback, id, origin)?;
        let _exchange = Exchange { owner: self, id };
        let grant = self.exchange(attempt, code, resource).await?;
        let mut state = self.lock();
        ensure!(state.exchanging == Some(id), "Sign-in cancelled");
        ensure!(app.auth.active(viewer), "Session ended");
        let result = json!({"signedInAt":now()});
        self.persist(&grant)?;
        state.grant = Some(grant);
        self.signed_in.notify_waiters();
        Ok(result)
    }
}

// Interrupting an RPC drops its future, even while the token endpoint is still responding.
struct Exchange<'a> {
    owner: &'a OAuth,
    id: Uuid,
}
impl Drop for Exchange<'_> {
    fn drop(&mut self) {
        let mut state = self.owner.lock();
        if state.exchanging == Some(self.id) {
            state.exchanging = None;
        }
    }
}

pub(crate) async fn call(
    app: &App,
    viewer: Uuid,
    tag: &str,
    input: &Value,
) -> Result<Value, Value> {
    let server = input["server"]
        .as_str()
        .filter(|s| valid_name(s))
        .unwrap_or_default();
    let error = || json!({"_tag":"ProviderMcpSignInError","server":server,"detail":"Check the MCP server configuration and restart sign-in."});
    if matches!(
        tag,
        "provider.mcpSignIn.start" | "provider.mcpSignIn.complete"
    ) {
        return from_notice(app, viewer, tag, input)
            .await
            .map_err(|_| error());
    }
    let project = input
        .get("projectId")
        .map(|_| required(input, "projectId"))
        .transpose()
        .map_err(|_| error())?;
    if !app.auth.active(viewer) {
        return Err(error());
    }
    let configured = {
        let state = managed::state(app);
        let entries = match project {
            Some(id) => &state.raw["projects"][id],
            None => &state.raw["environment"],
        };
        let managed = state.scoped(project, server);
        if managed.is_none() && entries.get(server).is_some() {
            return Err(error());
        }
        managed
    };
    let providers = app.providers.iter().collect::<Vec<_>>();
    let (url, oauth, enabled): (&str, &OAuth, bool) =
        if let Some((url, oauth, enabled)) = &configured {
            (url, oauth, *enabled)
        } else {
            let mut choices = providers
                .iter()
                .filter_map(|p| p.mcp.entries(project)?.get(server))
                .filter(|e| e.transport.is_some());
            let Some(Entry {
                transport:
                    Some(Transport::Http {
                        url,
                        oauth: Some(oauth),
                        ..
                    }),
                enabled,
                ..
            }) = choices.next()
            else {
                return Err(error());
            };
            if choices.next().is_some() {
                return Err(error());
            }
            (url, oauth, *enabled != Some(false))
        };
    if tag == "mcpGateway.signOut" {
        if let Some(grant) = oauth.disconnect().map_err(|_| error())? {
            grant.revoke().await;
        }
        return Ok(Value::Null);
    }
    if !enabled {
        return Err(error());
    }
    match tag {
        "mcpGateway.signIn.start" => oauth.start(app, viewer, url, "").await,
        "mcpGateway.signIn.complete" => {
            oauth
                .complete(
                    app,
                    viewer,
                    url,
                    "",
                    required(input, "callbackUrl").map_err(|_| error())?,
                )
                .await
        }
        _ => return Err(error()),
    }
    .map_err(|_| error())
}

fn notice_target(app: &App, input: &Value) -> Result<(Arc<Provider>, Value)> {
    let id = required(input, "threadId")?;
    let origin = required(input, "providerThreadId")?;
    let server = required(input, "server")?;
    let db = app.store.connection()?;
    let thread = detail::thread(&db, id)?;
    ensure!(
        thread["archivedAt"].is_null() && thread["activeProviderThreadId"] == origin,
        "Inactive thread"
    );
    let provider = super::super::find(app, required(&thread, "providerInstanceId")?)
        .context("Provider removed")?;
    let (binding,root):(String,String)=db.query_row("SELECT s.binding,p.workspace_root FROM cadre_acp_sessions s
        JOIN orchestration_v2_projection_threads t USING(thread_id) JOIN projection_projects p ON p.project_id=t.project_id
        WHERE s.thread_id=?1 AND p.deleted_at IS NULL AND p.archived_at IS NULL
        AND NOT EXISTS (SELECT 1 FROM cadre_acp_resets WHERE thread_id=?1)
        AND EXISTS(SELECT 1 FROM orchestration_v2_projection_turn_items
        WHERE thread_id=?1 AND provider_thread_id=?2 AND type='system_notice'
        AND json_extract(payload_json,'$.mcpSignIn.server')=?3)",[id,origin,server],|r|Ok((r.get(0)?,r.get(1)?)))?;
    let cwd = crate::project::managed::cwd(&db, &thread, root, false)?;
    drop(db);
    let current = provider.workspace_binding(
        required(&thread, "projectId")?,
        required(&thread["modelSelection"], "model")?,
        &cwd,
        &provider.lock()?.setup.epoch,
    )?;
    ensure!(binding == current, "Provider settings changed");
    Ok((provider, thread))
}

async fn from_notice(app: &App, viewer: Uuid, tag: &str, input: &Value) -> Result<Value> {
    let (agent, thread) = {
        let app = app.clone();
        let input = input.clone();
        tokio::task::spawn_blocking(move || notice_target(&app, &input)).await??
    };
    ensure!(app.auth.active(viewer), "Session ended");
    let origin = required(input, "providerThreadId")?;
    let name = required(input, "server")?;
    let project = required(&thread, "projectId")?;
    let config = managed::managed(app, project);
    ensure!(
        config.access[&agent.instance][format!("cadre:{name}")] != false,
        "Server disabled"
    );
    let entry = &config.entries[name];
    let mut switches = thread["toolOverrides"]["mcpServers"].clone();
    if let Some(enabled) = entry.get("enabled")
        && switches.get(name).is_none()
    {
        switches[name] = enabled.clone();
    }
    ensure!(switches[name] != false, "Server disabled");
    let (url, oauth): (&str, &OAuth) =
        if entry.get("url").is_some() || entry.get("command").is_some() {
            (
                required(entry, "url")?,
                config.clients.get(name).context("MCP server removed")?,
            )
        } else {
            let server = agent
                .mcp
                .resolve(project, &switches)
                .into_iter()
                .find(|s| s.enabled && s.name == name)
                .context("MCP server removed")?;
            let Transport::Http {
                url,
                oauth: Some(oauth),
                ..
            } = server.transport
            else {
                anyhow::bail!("No gateway")
            };
            (url, oauth)
        };
    if tag == "provider.mcpSignIn.start" {
        if oauth.grant_id().is_some() {
            return Ok(json!({"authorizationUrl":null,"signedInAt":now()}));
        }
        let mut reply = oauth.start(app, viewer, url, origin).await?;
        reply["signedInAt"] = Value::Null;
        Ok(reply)
    } else {
        oauth
            .complete(app, viewer, url, origin, required(input, "callbackUrl")?)
            .await
    }
}

pub(in crate::provider) struct Routes {
    end: watch::Sender<()>,
    grants: Vec<(String, Uuid)>,
}

impl Routes {
    pub(super) fn new() -> Self {
        Self {
            end: watch::channel(()).0,
            grants: Vec::new(),
        }
    }
    pub(super) async fn add(
        &mut self,
        name: &str,
        url: &str,
        oauth: &OAuth,
    ) -> Result<Option<Value>> {
        let route = {
            let state = oauth.lock();
            let Some(grant) = state.grant.as_ref() else {
                return Ok(None);
            };
            self.grants.push((name.to_owned(), grant.id));
            proxy::Route::new(url, grant, self.end.subscribe())?
        };
        Ok(Some(route.listen(name).await?))
    }

    pub(in crate::provider) fn current(&self, plan: &Plan<'_>) -> bool {
        plan.entries
            .iter()
            .filter_map(|(name, target)| Some((name.as_str(), target.gateway()?.1.grant_id()?)))
            .eq(self.grants.iter().map(|(name, id)| (name.as_str(), *id)))
    }
}
