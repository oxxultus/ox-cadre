//! Access tokens stay behind the loopback proxy. All routes for one grant share refresh rotation.
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(serde::Serialize, Deserialize)]
struct Tokens {
    access: String,
    refresh: Option<String>,
    expires: i64,
    registration: discovery::Registration,
}

pub(in crate::provider::mcp) struct Credentials {
    tokens: tokio::sync::Mutex<Tokens>,
    valid: AtomicBool,
    vault: Arc<Mutex<Vault>>,
    id: Uuid,
}
#[derive(Default)]
pub(super) struct Vault {
    path: Option<PathBuf>,
    current: Option<Uuid>,
}
impl Vault {
    fn write(&mut self, id: Uuid, tokens: &Tokens) -> Result<()> {
        if let Some(path) = &self.path {
            crate::provider::mcp::vault::save(path, &serde_json::to_value(tokens)?)?;
        }
        self.current = Some(id);
        Ok(())
    }
    fn clear(&mut self) -> Result<()> {
        self.current = None;
        if let Some(path) = &self.path
            && let Err(e) = std::fs::remove_file(path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(e.into());
        }
        Ok(())
    }
}

fn credential(s: &str) -> Result<String> {
    ensure!(
        !s.is_empty() && s.len() <= 16384 && s.bytes().all(|c| c.is_ascii_graphic()),
        "Invalid credential"
    );
    Ok(s.into())
}
fn form_request<'a>(
    endpoint: &str,
    reg: &'a discovery::Registration,
    mut fields: Vec<(&'a str, &'a str)>,
) -> Result<reqwest::RequestBuilder> {
    fields.retain(|(key, value)| *key != "resource" || !chat::gmail(value));
    let mut request = client()?.post(endpoint).timeout(Duration::from_secs(15));
    if let Some(secret) = reg.secret.as_deref()
        && reg.basic
    {
        let encode =
            |s: &str| url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>();
        request = request.basic_auth(encode(&reg.id), Some(encode(secret)));
        Ok(request.form(&fields))
    } else {
        fields.push(("client_id", &reg.id));
        if let Some(s) = &reg.secret {
            fields.push(("client_secret", s));
        }
        Ok(request.form(&fields))
    }
}
impl Tokens {
    fn parse(
        registration: discovery::Registration,
        v: &Value,
        prior: Option<&str>,
    ) -> Result<Self> {
        ensure!(
            required(v, "token_type")?.eq_ignore_ascii_case("bearer"),
            "Expected bearer token"
        );
        let ttl = v
            .get("expires_in")
            .map_or(Some(3600), Value::as_u64)
            .filter(|s| *s > 0)
            .context("Invalid token lifetime")?
            .min(86400);
        Ok(Self {
            access: credential(required(v, "access_token")?)?,
            refresh: if v.get("refresh_token").is_some() {
                Some(credential(required(v, "refresh_token")?)?)
            } else {
                prior.map(String::from)
            },
            expires: chrono::Utc::now().timestamp_millis() + ttl as i64 * 1000,
            registration,
        })
    }
    fn ttl(&self) -> i64 {
        self.expires
            .saturating_sub(chrono::Utc::now().timestamp_millis())
    }
    fn grant(self, vault: Arc<Mutex<Vault>>, id: Uuid) -> Grant {
        let expires = self
            .refresh
            .is_none()
            .then(|| Instant::now() + Duration::from_millis(self.ttl().max(0) as u64));
        Grant {
            id,
            expires,
            revoked: watch::channel(()).0,
            credentials: Arc::new(Credentials {
                tokens: tokio::sync::Mutex::new(self),
                valid: AtomicBool::new(true),
                vault,
                id,
            }),
        }
    }
}
impl Credentials {
    pub(super) fn valid(&self) -> bool {
        self.valid.load(Ordering::Acquire)
    }
    pub(super) async fn access(&self, resource: &str) -> Result<String> {
        let mut tokens = self.tokens.lock().await;
        ensure!(self.valid(), "Signed out");
        if tokens.ttl() <= 0 {
            let refresh = tokens.refresh.as_deref().context("Grant expired")?;
            let reg = &tokens.registration;
            let req = form_request(
                &reg.token,
                reg,
                vec![
                    ("grant_type", "refresh_token"),
                    ("refresh_token", refresh),
                    ("resource", resource),
                ],
            )?;
            let response = req.send().await?;
            if matches!(response.status().as_u16(), 400 | 401 | 403) {
                self.invalidate()?;
                anyhow::bail!("Renew sign-in");
            }
            ensure!(response.status().is_success(), "Refresh unavailable");
            let reply: Value = crate::net::read(response, 64 * 1024).await?;
            let next = Tokens::parse(reg.clone(), &reply, Some(refresh))?;
            let mut vault = self.vault.lock().unwrap_or_else(|e| e.into_inner());
            ensure!(vault.current == Some(self.id), "Grant replaced");
            vault.write(self.id, &next)?;
            *tokens = next;
        }
        Ok(tokens.access.clone())
    }
    fn invalidate(&self) -> Result<()> {
        self.valid.store(false, Ordering::Release);
        let mut vault = self.vault.lock().unwrap_or_else(|e| e.into_inner());
        if vault.current == Some(self.id) {
            vault.clear()?;
        }
        Ok(())
    }
    pub(super) async fn rejected(&self, access: &str) {
        let mut t = self.tokens.lock().await;
        if t.access != access {
            return;
        }
        if t.refresh.is_some() {
            t.expires = 0;
        } else {
            let _ = self.invalidate();
        }
    }
    pub(super) async fn revoke(&self) {
        let t = self.tokens.lock().await;
        let reg = &t.registration;
        if let Some(url) = &reg.revoke {
            for (token, hint) in [
                (t.refresh.as_deref(), "refresh_token"),
                (Some(t.access.as_str()), "access_token"),
            ] {
                if let Some(token) = token
                    && let Ok(req) =
                        form_request(url, reg, vec![("token", token), ("token_type_hint", hint)])
                {
                    let _ = req.timeout(Duration::from_secs(5)).send().await;
                }
            }
        }
    }
}
impl OAuth {
    pub(in crate::provider::mcp) fn managed(value: &Value, path: PathBuf) -> Result<Self> {
        let mut oauth: Self = serde_json::from_value(value.clone())?;
        oauth.validate()?;
        let vault = Arc::new(Mutex::new(Vault {
            path: Some(path.clone()),
            current: None,
        }));
        // A damaged token cache signs out only this server, never the entire workspace.
        if let Ok(saved) = crate::provider::mcp::vault::read(&path, Value::Null)
            && let Ok(t) = serde_json::from_value::<Tokens>(saved)
            && (t.refresh.is_some() || t.ttl() > 0)
        {
            let id = Uuid::new_v4();
            vault.lock().unwrap().current = Some(id);
            oauth.state.get_mut().unwrap().grant = Some(t.grant(vault.clone(), id));
        }
        oauth.vault = vault;
        Ok(oauth)
    }
    pub(in crate::provider::mcp) fn disconnect(&self) -> Result<Option<Arc<Credentials>>> {
        let mut state = self.lock();
        let old = std::mem::take(&mut *state).grant.map(|g| g.credentials);
        self.signed_in.notify_waiters();
        self.vault
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear()?;
        Ok(old)
    }
    pub(super) async fn exchange(
        &self,
        attempt: Attempt,
        code: String,
        resource: &str,
    ) -> Result<Grant> {
        let reg = attempt.registration;
        let request = form_request(
            &reg.token,
            &reg,
            vec![
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("redirect_uri", &attempt.redirect),
                ("code_verifier", &attempt.verifier),
                ("resource", resource),
            ],
        )?;
        let v = crate::net::json(request, 64 * 1024).await?;
        let t = Tokens::parse(reg, &v, None)?;
        Ok(t.grant(self.vault.clone(), Uuid::new_v4()))
    }
    pub(super) fn persist(&self, grant: &Grant) -> Result<()> {
        let t = grant
            .credentials
            .tokens
            .try_lock()
            .context("Grant in use")?;
        self.vault
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .write(grant.id, &t)
    }
}
