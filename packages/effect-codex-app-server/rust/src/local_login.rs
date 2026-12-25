use super::{Session, text};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::time::timeout;

pub(super) struct LocalLogin {
    program: PathBuf,
    work: PathBuf,
    account: String,
}

// Only this short-lived client sees the CLI's home. Never open a thread there or
// load a project's configuration while obtaining the CLI's current login.
async fn credentials(program: &Path, work: &Path, refresh: bool) -> Result<Option<Value>> {
    let mut cmd = Session::command(program, work, None)?;
    if let Some(home) = std::env::var_os("CODEX_HOME").filter(|v| Path::new(v).is_absolute()) {
        cmd.env("CODEX_HOME", home);
    }
    let mut source = Session::initialize(cmd, false).await?;
    let mut status = source
        .call(
            "getAuthStatus",
            json!({"includeToken":true,"refreshToken":refresh}),
        )
        .await?;
    if status["authMethod"] != "chatgpt" {
        return Ok(None);
    }
    let token = status["authToken"].take();
    let payload = token
        .as_str()
        .and_then(|s| s.split('.').nth(1))
        .context("Missing ChatGPT credential")?;
    // The account selector is required by chatgptAuthTokens. Codex validates the credential.
    let claims: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload)?)?;
    let account = &claims["https://api.openai.com/auth"];
    let mut params = json!({"chatgptAccountId":text(&account["chatgpt_account_id"])?});
    if let Some(plan) = account["chatgpt_plan_type"].as_str() {
        params["chatgptPlanType"] = json!(plan);
    }
    params["accessToken"] = token;
    Ok(Some(params))
}

impl Session {
    pub async fn connect_with_local_login(
        program: &Path,
        cwd: &Path,
        home: &Path,
        work: &Path,
    ) -> Result<Self> {
        let Some(mut params) =
            timeout(Duration::from_secs(8), credentials(program, work, false)).await??
        else {
            return Self::connect(program, cwd, home).await;
        };
        let mut cmd = Self::command(program, cwd, Some(home))?;
        cmd.env("CODEX_HOME", home)
            .args(["-c", "cli_auth_credentials_store=\"ephemeral\""]);
        let mut session = Self::initialize(cmd, false).await?;
        session.local_login = Some(LocalLogin {
            program: program.into(),
            work: work.into(),
            account: text(&params["chatgptAccountId"])?.into(),
        });
        params["type"] = json!("chatgptAuthTokens");
        let result = session.call("account/login/start", params).await?;
        ensure!(
            result["type"] == "chatgptAuthTokens",
            "Codex did not accept the local account"
        );
        Ok(session)
    }

    pub fn uses_local_login(&self) -> bool {
        self.local_login.is_some()
    }

    pub async fn login_current(&self) -> bool {
        let Some(local) = &self.local_login else {
            return true;
        };
        matches!(timeout(Duration::from_secs(8), credentials(&local.program, &local.work, false)).await,
            Ok(Ok(Some(params))) if params["chatgptAccountId"] == local.account)
    }

    pub(super) async fn read_frame(&mut self) -> Result<Value> {
        loop {
            let frame = self.io.read(8 * 1024 * 1024).await?;
            let Some(local) = &self.local_login else {
                return Ok(frame);
            };
            if frame["method"] != "account/chatgptAuthTokens/refresh" || frame.get("id").is_none() {
                return Ok(frame);
            }
            let prior = &frame["params"]["previousAccountId"];
            if (prior.is_null() || prior == &local.account)
                && let Ok(Ok(Some(params))) = timeout(
                    Duration::from_secs(8),
                    Box::pin(credentials(&local.program, &local.work, true)),
                )
                .await
                && params["chatgptAccountId"] == local.account
            {
                self.io
                    .send(json!({"id":frame["id"],"result":params}))
                    .await?;
            } else {
                self.reject(&frame).await?;
            }
        }
    }
}
