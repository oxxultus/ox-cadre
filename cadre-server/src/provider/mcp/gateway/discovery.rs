//! A configured client secret can only go to the trusted issuer or a pinned token URL.
use super::*;

#[derive(Clone, serde::Serialize, Deserialize)]
pub(super) struct Registration {
    pub id: String,
    pub authorize: Url,
    pub token: String,
    pub issuer: Option<Url>,
    pub require_iss: bool,
    pub scopes: Vec<String>,
    pub secret: Option<String>,
    pub basic: bool,
    pub revoke: Option<String>,
}

async fn document(http: &reqwest::Client, candidates: Vec<String>) -> Result<Option<Value>> {
    for url in candidates {
        let res = http
            .get(url)
            .header("accept", "application/json")
            .timeout(Duration::from_secs(6))
            .send()
            .await?;
        if matches!(res.status().as_u16(), 401 | 404 | 405) {
            continue;
        }
        let body = crate::net::read(res, 65536).await?;
        ensure!(body.is_object(), "Invalid discovery document");
        return Ok(Some(body));
    }
    Ok(None)
}

fn endpoint(issuer: &Url, s: &str) -> Result<Url> {
    validate_url(s)?;
    let url = Url::parse(s)?;
    ensure!(url.origin() == issuer.origin(), "Untrusted MCP endpoint");
    Ok(url)
}

fn discovered(parent: &Url, s: &str) -> Result<Url> {
    validate_url(s)?;
    let target = Url::parse(s)?;
    ensure!(
        parent.origin() == target.origin()
            || (target.scheme() == "https"
                && !matches!(target.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")))
            || (parent.scheme() == "http"
                && target.scheme() == "http"
                && parent.host() == target.host()),
        "Unsafe OAuth destination"
    );
    Ok(target)
}

async fn challenged(http: &reqwest::Client, url: &Url) -> Result<Option<Value>> {
    let response = http
        .get(url.clone())
        .timeout(Duration::from_secs(6))
        .send()
        .await?;
    if response.status() != reqwest::StatusCode::UNAUTHORIZED {
        return Ok(None);
    }
    for header in response
        .headers()
        .get_all(reqwest::header::WWW_AUTHENTICATE)
    {
        let Ok(challenge) = header.to_str() else {
            continue;
        };
        for param in challenge.split(',') {
            let Some((name, value)) = param.split_once('=') else {
                continue;
            };
            if !name
                .split_ascii_whitespace()
                .next_back()
                .is_some_and(|k| k.eq_ignore_ascii_case("resource_metadata"))
            {
                continue;
            }
            let Some(raw) = value
                .trim()
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
            else {
                continue;
            };
            let target = endpoint(url, raw)?;
            return document(http, vec![target.into()]).await;
        }
    }
    Ok(None)
}

fn path(url: &Url) -> &str {
    if url.path() == "/" { "" } else { url.path() }
}

pub(super) fn valid_scopes(scopes: &[String]) -> bool {
    scopes.len() <= 64
        && scopes.iter().all(|s| {
            !s.is_empty()
                && s.len() <= 256
                && s.bytes()
                    .all(|c| c.is_ascii_graphic() && !matches!(c, b'"' | b'\\'))
        })
}

impl OAuth {
    pub(super) async fn discover(&self, resource: &str, redirect: &str) -> Result<Registration> {
        if chat::gmail(resource)
            && let Some(id) = &self.client_id
        {
            ensure!(
                self.issuer.is_none()
                    && self.authorization_endpoint.is_none()
                    && self.token_endpoint.is_none(),
                "Use Google's endpoints for Gmail"
            );
            return Ok(Registration {
                id: id.clone(),
                authorize: Url::parse("https://accounts.google.com/o/oauth2/v2/auth")?,
                token: "https://oauth2.googleapis.com/token".into(),
                issuer: Some(Url::parse("https://accounts.google.com")?),
                require_iss: false,
                scopes: vec!["https://www.googleapis.com/auth/gmail.readonly".into()],
                secret: self.client_secret.clone(),
                basic: false,
                revoke: Some("https://oauth2.googleapis.com/revoke".into()),
            });
        }
        if let (Some(id), Some(authorize), Some(token)) = (
            &self.client_id,
            &self.authorization_endpoint,
            &self.token_endpoint,
        ) {
            return Ok(Registration {
                id: id.clone(),
                authorize: Url::parse(authorize)?,
                token: token.clone(),
                scopes: self.scopes.clone(),
                issuer: None,
                require_iss: false,
                secret: self.client_secret.clone(),
                basic: false,
                revoke: None,
            });
        }
        let http = client()?;
        let url = Url::parse(resource)?;
        let origin = url.origin().ascii_serialization();
        let prefix = format!("{origin}/.well-known/oauth-protected-resource");
        let mut paths = vec![format!("{prefix}{}", path(&url))];
        if !path(&url).is_empty() {
            paths.push(prefix)
        }
        let info = match document(&http, paths).await? {
            Some(value) => value,
            None => challenged(&http, &url).await?.unwrap_or(Value::Null),
        };
        if let Some(named) = info.get("resource") {
            let declared = Url::parse(named.as_str().context("Invalid resource")?)?;
            ensure!(declared == url, "Resource mismatch");
        }
        let chosen = self.issuer.as_deref().unwrap_or(&origin);
        let approved = Url::parse(chosen)?;
        let issuer = if let Some(servers) = info.get("authorization_servers") {
            servers
                .as_array()
                .context("Invalid issuers")?
                .iter()
                .filter_map(|v| {
                    let raw = v.as_str()?;
                    if self.client_secret.is_some() || self.issuer.is_some() {
                        endpoint(&approved, raw).ok()
                    } else {
                        discovered(&url, raw).ok()
                    }
                })
                .find(|u| self.issuer.is_none() || u == &approved)
                .context("Untrusted issuer")?
        } else {
            approved
        };
        let base = issuer.origin().ascii_serialization();
        let suffix = path(&issuer);
        let mut urls = vec![
            format!("{base}/.well-known/oauth-authorization-server{suffix}"),
            format!("{base}/.well-known/openid-configuration{suffix}"),
        ];
        if !suffix.is_empty() {
            urls.push(format!(
                "{base}{}/.well-known/openid-configuration",
                suffix.trim_end_matches('/')
            ));
        }
        let meta = document(&http, urls)
            .await?
            .context("Missing issuer metadata")?;
        ensure!(
            Url::parse(required(&meta, "issuer")?)? == issuer,
            "Issuer mismatch"
        );
        if let Some(methods) = meta.get("code_challenge_methods_supported") {
            ensure!(
                methods
                    .as_array()
                    .is_some_and(|m| m.iter().any(|s| s == "S256")),
                "Missing PKCE support"
            );
        }
        let authorize = discovered(&issuer, required(&meta, "authorization_endpoint")?)?;
        let advertised = required(&meta, "token_endpoint")?;
        let token = if let Some(pinned) = &self.token_endpoint {
            ensure!(
                Url::parse(pinned)? == Url::parse(advertised)?,
                "Token endpoint changed"
            );
            pinned.clone()
        } else if self.client_secret.is_none() {
            discovered(&issuer, advertised)?.into()
        } else {
            endpoint(&issuer, advertised)?.into()
        };
        let revoke = meta["revocation_endpoint"]
            .as_str()
            .and_then(|s| {
                // Do not send a configured secret to a separate, unpinned revocation host.
                if self.client_secret.is_some() {
                    endpoint(&issuer, s).ok()
                } else {
                    discovered(&issuer, s).ok()
                }
            })
            .map(Into::into);
        let scopes = if self.scopes.is_empty() {
            info.get("scopes_supported")
                .cloned()
                .map(serde_json::from_value)
                .transpose()?
                .unwrap_or_default()
        } else {
            self.scopes.clone()
        };
        ensure!(valid_scopes(&scopes), "Invalid OAuth scopes");
        let (id, secret) = if let Some(id) = &self.client_id {
            (id.clone(), self.client_secret.clone())
        } else {
            let register = discovered(&issuer, required(&meta, "registration_endpoint")?)?;
            let reply=crate::net::json(http.post(register).timeout(Duration::from_secs(12)).json(&json!({
                "client_name":"Cadre","redirect_uris":[redirect],"grant_types":["authorization_code","refresh_token"],
                "response_types":["code"],"token_endpoint_auth_method":"none"})),65536).await?;
            let id = required(&reply, "client_id")?;
            let secret = reply["client_secret"].as_str().filter(|s| !s.is_empty());
            ensure!(
                id.len() <= 10240 && secret.is_none_or(|s| s.len() <= 8192),
                "Client registration too large"
            );
            (id.to_owned(), secret.map(str::to_owned))
        };
        let basic = meta["token_endpoint_auth_methods_supported"]
            .as_array()
            .is_none_or(|methods| {
                methods.iter().any(|m| m == "client_secret_basic")
                    && !methods.iter().any(|m| m == "client_secret_post")
            });
        Ok(Registration {
            id,
            authorize,
            token,
            issuer: Some(issuer),
            require_iss: meta["authorization_response_iss_parameter_supported"] == true,
            scopes,
            secret,
            basic,
            revoke,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn gmail_uses_read_only_scope_and_fixed_endpoints() -> Result<()> {
        let resource = "https://gmailmcp.googleapis.com/mcp/v1self";
        let redirect = "http://127.0.0.1:12345/callback";
        let mut client: OAuth =
            serde_json::from_value(json!({"clientId":"example","scopes":["unrelated"]}))?;
        let reg = client.discover(resource, redirect).await?;
        assert_eq!(reg.authorize.host_str(), Some("accounts.google.com"));
        assert_eq!(reg.token, "https://oauth2.googleapis.com/token");
        assert_eq!(
            reg.scopes,
            ["https://www.googleapis.com/auth/gmail.readonly"]
        );
        client.token_endpoint = Some("https://example.org/token".into());
        assert!(client.discover(resource, redirect).await.is_err());
        Ok(())
    }
}
