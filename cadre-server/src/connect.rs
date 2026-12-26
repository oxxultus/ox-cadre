//! Connect account credentials are separate from environment pairing and relay credentials.
use crate::{auth, net, settings};
use anyhow::{Context, Result, bail, ensure};
use axum::{
    Router,
    extract::Query,
    http::{StatusCode, header},
    routing::get,
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE_NO_PAD},
};
use chrono::Utc;
use clap::{Parser, Subcommand};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::time::{Instant, sleep, timeout, timeout_at};
use url::Url;

#[derive(Parser)]
#[command(
    name = "cadre-server connect",
    about = "Manage a Connect account in an isolated Rust profile. Login does not expose this host."
)]
struct Args {
    #[arg(long, global = true, env = "CADRE_RUST_HOME", hide_env_values = true)]
    home_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    Login {
        #[arg(long)]
        headless: bool,
    },
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Remove a stopped environment from the configured account and local profile.
    Unlink {
        /// Forget only the local link when the relay is unreachable.
        #[arg(long)]
        local_only: bool,
        #[arg(long)]
        connect_ca: Option<PathBuf>,
    },
    Logout,
}

struct OAuth {
    issuer: String,
    client: String,
    http: reqwest::Client,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Token {
    issuer: String,
    client: String,
    access_token: String,
    refresh_token: String,
    expires_at_epoch_ms: i64,
}

fn https(s: &str) -> Result<Url> {
    let url = Url::parse(s)?;
    ensure!(
        url.scheme() == "https"
            && url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
            && !s.chars().any(char::is_control),
        "Expected an HTTPS URL"
    );
    Ok(url)
}

fn config() -> Result<OAuth> {
    let key = env::var("CADRE_CLERK_PUBLISHABLE_KEY").context("Set CADRE_CLERK_PUBLISHABLE_KEY")?;
    let client = env::var("CADRE_CLERK_CLI_OAUTH_CLIENT_ID")
        .context("Set CADRE_CLERK_CLI_OAUTH_CLIENT_ID")?;
    let raw = key
        .strip_prefix("pk_test_")
        .or_else(|| key.strip_prefix("pk_live_"))
        .context("Invalid Clerk key")?;
    let host = String::from_utf8(
        STANDARD
            .decode(raw)
            .or_else(|_| STANDARD_NO_PAD.decode(raw))?,
    )?;
    let host = host.strip_suffix('$').unwrap_or(&host);
    let issuer = format!("https://{host}");
    ensure!(
        https(&issuer)?.origin().ascii_serialization() == issuer && !client.trim().is_empty(),
        "Invalid Clerk configuration"
    );
    Ok(OAuth {
        issuer,
        client,
        http: net::client()?,
    })
}

enum Exchange {
    Token(Token),
    Pending,
    SlowDown,
    Expired,
}
impl OAuth {
    async fn exchange(&self, params: &[(&str, &str)], previous: Option<&str>) -> Result<Exchange> {
        let mut form = vec![("client_id", self.client.as_str())];
        form.extend_from_slice(params);
        let mut response = self
            .http
            .post(format!("{}/oauth/token", self.issuer))
            .form(&form)
            .send()
            .await?;
        let status = response.status();
        if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
            return Ok(Exchange::SlowDown);
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                bytes.len() + chunk.len() <= 65536,
                "OAuth response too large"
            );
            bytes.extend_from_slice(&chunk)
        }
        let v: Value = serde_json::from_slice(&bytes).context("Invalid OAuth response")?;
        if !status.is_success() {
            return match v["error"].as_str() {
                Some("authorization_pending") => Ok(Exchange::Pending),
                Some("slow_down") => Ok(Exchange::SlowDown),
                Some("expired_token" | "invalid_grant") => Ok(Exchange::Expired),
                Some("access_denied") => bail!("Sign-in denied"),
                _ => bail!("OAuth request failed ({status})"),
            };
        }
        let access = v["access_token"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context("Missing access token")?;
        let seconds = v["expires_in"]
            .as_i64()
            .filter(|&v| v > 0)
            .context("Invalid token expiry")?;
        let expiry = seconds
            .checked_mul(1000)
            .and_then(|v| Utc::now().timestamp_millis().checked_add(v))
            .context("Invalid token expiry")?;
        Ok(Exchange::Token(Token {
            issuer: self.issuer.clone(),
            client: self.client.clone(),
            access_token: access.into(),
            refresh_token: v["refresh_token"]
                .as_str()
                .or(previous)
                .unwrap_or_default()
                .into(),
            expires_at_epoch_ms: expiry,
        }))
    }

    async fn device(&self) -> Result<Token> {
        let v = net::json(
            self.http
                .post(format!("{}/oauth/device_authorization", self.issuer))
                .form(&[
                    ("client_id", self.client.as_str()),
                    ("scope", "openid profile email offline_access"),
                ]),
            16384,
        )
        .await?;
        let code = v["device_code"].as_str().context("Missing device code")?;
        let user = v["user_code"]
            .as_str()
            .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
            .context("Missing user code")?;
        let link = https(
            v["verification_uri_complete"]
                .as_str()
                .or(v["verification_uri"].as_str())
                .context("Missing sign-in URL")?,
        )?;
        let deadline = Instant::now()
            + Duration::from_secs(
                v["expires_in"]
                    .as_u64()
                    .context("Invalid device code expiry")?
                    .min(3600),
            );
        let mut interval = Duration::from_secs(v["interval"].as_u64().unwrap_or(5).clamp(1, 3600));
        println!("Open {link}\nCode {user}");
        timeout_at(deadline, async {
            loop {
                sleep(interval).await;
                let result = self
                    .exchange(
                        &[
                            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                            ("device_code", code),
                        ],
                        None,
                    )
                    .await;
                if result.as_ref().is_err_and(|e| {
                    e.downcast_ref::<reqwest::Error>()
                        .is_some_and(|e| e.is_timeout() || e.is_connect())
                }) {
                    interval += Duration::from_secs(5);
                    continue;
                }
                match result? {
                    Exchange::Token(token) => return Ok(token),
                    Exchange::Pending => {}
                    Exchange::SlowDown => interval += Duration::from_secs(5),
                    Exchange::Expired => bail!("Device code expired"),
                }
            }
        })
        .await
        .context("Device code expired")?
    }

    async fn browser(
        &self,
        listener: tokio::net::TcpListener,
        hosted_app_url: &str,
        open: impl FnOnce(Url),
    ) -> Result<Token> {
        let state = auth::random_token();
        let verifier = auth::random_token();
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let mut page = https(hosted_app_url)?.join("/connect")?;
        let hash = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("state", &state)
            .append_pair("challenge", &challenge)
            .append_pair("port", "34338")
            .finish();
        page.set_fragment(Some(&hash));
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let app = Router::new().route(
            "/callback",
            get(move |Query(v): Query<Value>| async move {
                let code = v["code"].as_str().filter(|s| !s.is_empty());
                let headers = [
                    (header::CACHE_CONTROL, "no-store"),
                    (header::REFERRER_POLICY, "no-referrer"),
                ];
                if v["state"] == state
                    && let Some(code) = code
                    && tx.try_send(code.to_owned()).is_ok()
                {
                    (
                        StatusCode::OK,
                        headers,
                        "Return to Cadre to complete sign-in.",
                    )
                } else {
                    (
                        StatusCode::BAD_REQUEST,
                        headers,
                        "Invalid sign-in callback.",
                    )
                }
            }),
        );
        open(page);
        let (stop, done) = tokio::sync::oneshot::channel();
        let mut server = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = done.await;
                })
                .await
        });
        let result = timeout(Duration::from_secs(300), rx.recv()).await;
        let _ = stop.send(());
        if timeout(Duration::from_secs(1), &mut server).await.is_err() {
            server.abort()
        }
        let code = result
            .context("Sign-in timed out")?
            .context("Callback closed")?;
        match self
            .exchange(
                &[
                    ("grant_type", "authorization_code"),
                    ("code", &code),
                    ("code_verifier", &verifier),
                    ("redirect_uri", "http://127.0.0.1:34338/callback"),
                ],
                None,
            )
            .await?
        {
            Exchange::Token(token) => Ok(token),
            _ => bail!("Sign-in could not be completed"),
        }
    }
}

fn clear(file: &Path) -> Result<()> {
    match fs::remove_file(file) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}
async fn valid(path: &Path) -> Result<bool> {
    let Some(token) = serde_json::from_value::<Option<Token>>(settings::read(path, Value::Null)?)?
    else {
        return Ok(false);
    };
    renew(path, &config()?, &token).await
}
async fn renew(path: &Path, config: &OAuth, token: &Token) -> Result<bool> {
    ensure!(
        token.issuer == config.issuer && token.client == config.client,
        "Connect account belongs to another issuer or client. Log out before switching."
    );
    if token.expires_at_epoch_ms > Utc::now().timestamp_millis() + 60000 {
        return Ok(true);
    }
    if token.refresh_token.is_empty() {
        return Ok(token.expires_at_epoch_ms > Utc::now().timestamp_millis());
    }
    match config
        .exchange(
            &[
                ("grant_type", "refresh_token"),
                ("refresh_token", &token.refresh_token),
            ],
            Some(&token.refresh_token),
        )
        .await?
    {
        Exchange::Token(new) => {
            settings::save(path, &json!(new))?;
            Ok(true)
        }
        Exchange::Expired => {
            clear(path)?;
            Ok(false)
        }
        _ => bail!("Refresh unavailable. Credentials kept."),
    }
}

pub(crate) fn publishes_activity(db: &rusqlite::Connection) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM cadre_connect_preferences WHERE id=1 AND publish_activity=1)",
        [],
        |r| r.get(0),
    )
}

fn profile_activity(dir: &Path) -> Result<bool> {
    use rusqlite::{Connection, OpenFlags};
    // SQLite NOFOLLOW also rejects a symlinked parent such as /tmp on macOS.
    let path = dir.canonicalize()?.join("workspace.sqlite");
    if !path.try_exists()? {
        return Ok(false);
    }
    ensure!(
        path.symlink_metadata()?.is_file(),
        "Expected a preview workspace"
    );
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF;")?;
    Ok(db.table_exists(None, "cadre_connect_preferences")? && publishes_activity(&db)?)
}

fn lock_profile(dir: &Path) -> Result<fs::File> {
    let lock = fs::File::options()
        .create(true)
        .append(true)
        .open(dir.join("connect.lock"))?;
    lock.try_lock()
        .context("Another Connect operation is active")?;
    Ok(lock)
}

async fn read_account(dir: &Path) -> Result<String> {
    let file = dir.join("connect-account.json");
    ensure!(valid(&file).await?, "Sign in with connect login first");
    let account: Token = serde_json::from_value(settings::read(&file, Value::Null)?)?;
    Ok(account.access_token)
}
pub(crate) async fn account(dir: &Path) -> Result<String> {
    let _guard = lock_profile(dir)?;
    read_account(dir).await
}

pub(crate) async fn disconnect(
    dir: &Path,
    http: &reqwest::Client,
    relay: &str,
    env: &str,
    tunnel_only: bool,
) -> Result<()> {
    ensure!(
        auth::connect::relay_url()? == relay,
        "CADRE_RELAY_URL must match the linked relay"
    );
    let token = if tunnel_only {
        account(dir).await?
    } else {
        read_account(dir).await?
    };
    let mut url = Url::parse(relay)?;
    {
        let mut path = url
            .path_segments_mut()
            .map_err(|_| anyhow::anyhow!("Invalid relay URL"))?;
        path.extend(["v1", "client", "environment-links", env]);
        if tunnel_only {
            path.push("tunnel");
        }
    }
    let reply = net::json(http.delete(url).bearer_auth(token), 65536).await?;
    ensure!(reply["ok"].is_boolean(), "Invalid unlink response");
    Ok(())
}

async fn unlink(dir: &Path, local_only: bool, ca: Option<&Path>) -> Result<()> {
    let server = fs::File::options()
        .create(true)
        .append(true)
        .open(dir.join("server.lock"))?;
    server
        .try_lock()
        .context("Use the running server to unlink this environment")?;
    let path = dir.join("connect-link.json");
    let data = settings::read(&path, Value::Null)?;
    if !local_only && !data.is_null() {
        let link = if data["revoked"].is_object() {
            &data["revoked"]
        } else {
            &data["config"]
        };
        disconnect(
            dir,
            &net::https(ca)?,
            link["relayUrl"].as_str().context("Missing relay URL")?,
            data["environmentId"]
                .as_str()
                .context("Missing environment")?,
            false,
        )
        .await?;
    }
    let db = dir.canonicalize()?.join("workspace.sqlite");
    if db.try_exists()? {
        use rusqlite::{Connection, OpenFlags};
        let db = Connection::open_with_flags(
            db,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.execute_batch("PRAGMA trusted_schema=OFF;BEGIN IMMEDIATE;")?;
        for table in ["cadre_connect_activity", "cadre_connect_preferences"] {
            if db.table_exists(None, table)? {
                db.execute(&format!("DELETE FROM {table}"), [])?;
            }
        }
        db.execute_batch("COMMIT")?;
    }
    settings::save(&path, &Value::Null)?;
    settings::save(&dir.join("connect-devices.json"), &Value::Null)?;
    Ok(())
}

pub async fn run() -> Result<()> {
    let args = Args::parse_from(env::args_os().skip(1));
    let dir = args
        .home_dir
        .context("Specify --home-dir for an isolated profile")?
        .join("data");
    fs::create_dir_all(&dir)?;
    ensure!(
        dir.symlink_metadata()?.is_dir(),
        "Expected a dedicated Cadre data directory"
    );
    let _lock = lock_profile(&dir)?;
    let file = dir.join("connect-account.json");
    match args.command {
        Command::Unlink {
            local_only,
            connect_ca,
        } => {
            unlink(&dir, local_only, connect_ca.as_deref()).await?;
            println!("Environment unlinked");
        }
        Command::Logout => {
            clear(&file)?;
            println!("Signed out of Connect");
        }
        Command::Login { headless } => {
            let oauth = config()?;
            let token = if headless {
                oauth.device().await?
            } else {
                let hosted_app_url = env::var("CADRE_HOSTED_APP_URL")
                    .context("Set CADRE_HOSTED_APP_URL or use --headless")?;
                let listener = tokio::net::TcpListener::bind("127.0.0.1:34338")
                    .await
                    .context("Connect callback port busy. Use --headless")?;
                oauth
                    .browser(listener, &hosted_app_url, |page| println!("Open {page}"))
                    .await?
            };
            settings::save(&file, &json!(token))?;
            println!("Signed in to Connect");
        }
        Command::Status { json } => {
            let active = valid(&file).await?;
            let data = settings::read(&dir.join("connect-link.json"), Value::Null)?;
            let revoked = data["revoked"].is_object();
            let link = if revoked {
                &data["revoked"]
            } else {
                &data["config"]
            };
            let linked = link.is_object();
            let managed = link["endpointRuntime"].is_object();
            if json {
                let relay = crate::relay::Client::new(&dir, None).local_status().await;
                println!(
                    "{}",
                    json!({"desired":link["cli"]==true,"authenticated":active,"linked":linked,"revoked":revoked,"cloudUserId":link["cloudUserId"],
                    "relayUrl":link["relayUrl"],"publishAgentActivity":profile_activity(&dir)?,"relayClient":relay,"linkMode":if linked && !managed {"publish_only"} else {"managed"},"reachability":null})
                );
            } else {
                println!(
                    "{}",
                    if revoked {
                        "Connect authorization revoked"
                    } else if linked {
                        "Environment linked to Connect"
                    } else if active {
                        "Signed in to Connect"
                    } else {
                        "Signed out of Connect"
                    }
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Form, Json, routing::post};
    use std::collections::HashMap;

    #[tokio::test]
    async fn login_and_refresh_bind_the_issuer_and_keep_credentials_on_transient_errors()
    -> Result<()> {
        let router=Router::new()
            .route("/oauth/device_authorization",post(|Form(v):Form<HashMap<String,String>>|async move{
                assert_eq!(v["client_id"],"fixture");
                assert_eq!(v["scope"],"openid profile email offline_access");
                Json(json!({"verification_uri":"https://example.invalid/activate","user_code":"TEST","device_code":"dev","expires_in":30,"interval":1}))
            }))
            .route("/oauth/token",post(|Form(v):Form<HashMap<String,String>>|async move{
                assert_eq!(v["client_id"],"fixture");
                match v["grant_type"].as_str(){
                    "urn:ietf:params:oauth:grant-type:device_code"=>{
                        assert_eq!(v["device_code"],"dev");
                        (StatusCode::OK,Json(json!({"access_token":"short","refresh_token":"rotate","expires_in":10})))
                    }
                    "authorization_code"=>{
                        assert_eq!(v["code"],"once");
                        assert_eq!(v["redirect_uri"],"http://127.0.0.1:34338/callback");
                        (StatusCode::OK,Json(json!({"access_token":URL_SAFE_NO_PAD.encode(Sha256::digest(v["code_verifier"].as_bytes())),"expires_in":300})))
                    }
                    "refresh_token" if v["refresh_token"]=="rotate"=>(StatusCode::OK,Json(json!({"access_token":"fresh","expires_in":500}))),
                    "refresh_token" if v["refresh_token"]=="expired"=>(StatusCode::BAD_REQUEST,Json(json!({"error":"invalid_grant"}))),
                    _=>(StatusCode::SERVICE_UNAVAILABLE,Json(Value::Null)),
                }
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let client = OAuth {
            issuer: format!("http://{}", listener.local_addr()?),
            client: "fixture".into(),
            http: reqwest::Client::builder().no_proxy().build()?,
        };
        let server = tokio::spawn(async move { axum::serve(listener, router).await });
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("token.json");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let callback = format!("http://{}/callback", listener.local_addr()?);
        let (tx, rx) = tokio::sync::oneshot::channel();
        let launch = client.browser(listener, "https://cadre.example.invalid", move |url| {
            let _ = tx.send(url);
        });
        let sign_in = async {
            let page = rx.await?;
            assert_eq!(page.host_str(), Some("cadre.example.invalid"));
            assert_eq!(page.path(), "/connect");
            let query = url::form_urlencoded::parse(page.fragment().unwrap().as_bytes())
                .collect::<HashMap<_, _>>();
            let bad = client
                .http
                .get(&callback)
                .query(&[("state", "other"), ("code", "once")])
                .send()
                .await?;
            assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
            client
                .http
                .get(&callback)
                .query(&[("state", query["state"].as_ref()), ("code", "once")])
                .send()
                .await?
                .error_for_status()?;
            Ok::<_, anyhow::Error>(query["challenge"].to_string())
        };
        let (token, challenge) = tokio::try_join!(launch, sign_in)?;
        assert_eq!(token.access_token, challenge);
        let mut token = client.device().await?;
        assert!(renew(&path, &client, &token).await?);
        let saved: Token = serde_json::from_value(settings::read(&path, Value::Null)?)?;
        assert_eq!(saved.refresh_token, "rotate");
        assert_eq!(saved.access_token, "fresh");
        token.issuer = "https://different.invalid".into();
        assert!(renew(&path, &client, &token).await.is_err());
        token.issuer = client.issuer.clone();
        token.refresh_token = "temporary".into();
        assert!(renew(&path, &client, &token).await.is_err());
        assert!(path.is_file());
        token.refresh_token = "expired".into();
        assert!(!renew(&path, &client, &token).await?);
        assert!(!path.exists());
        server.abort();
        Ok(())
    }
}
