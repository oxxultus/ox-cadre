use anyhow::Result;
use cadre_provider_core::{AuthMethod, Consent, End, Model, PromptEvent};
use serde_json::Value;
use std::path::Path;
use tokio::sync::mpsc;

#[derive(Default, Copy, Clone, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) enum Driver {
    #[default]
    AcpRegistry,
    ClaudeAgent,
    Codex,
}
impl Driver {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::AcpRegistry => "acpRegistry",
            Self::ClaudeAgent => "claudeAgent",
            Self::Codex => "codex",
        }
    }
}

pub(super) enum Session {
    Acp(cadre_acp::Session),
    Claude(super::claude::Claude),
    Codex(cadre_codex::Session),
}

impl Session {
    pub(super) fn methods(&self) -> Vec<AuthMethod> {
        match self {
            Self::Claude(_) => vec![],
            Self::Acp(s) => s.methods(),
            Self::Codex(s) if s.uses_local_login() => vec![],
            Self::Codex(_) => vec![AuthMethod {
                id: "chatgpt".into(),
                name: "ChatGPT".into(),
            }],
        }
    }
    pub(super) fn can_logout(&self) -> bool {
        match self {
            Self::Claude(_) => false,
            Self::Acp(s) => s.can_logout(),
            Self::Codex(s) => !s.uses_local_login(),
        }
    }
    pub(super) async fn authenticated(&mut self) -> Result<Option<bool>> {
        match self {
            Self::Claude(_) => Ok(None),
            Self::Acp(s) => s.authenticated().await,
            Self::Codex(s) => s.authenticated().await,
        }
    }
    pub(super) async fn login(
        &mut self,
        method: &str,
        device: bool,
        consent: mpsc::Sender<Consent>,
    ) -> Result<()> {
        match self {
            Self::Claude(_) => anyhow::bail!("External login"),
            Self::Acp(s) => s.login(method, consent).await,
            Self::Codex(s) => s.login(method, device, consent).await,
        }
    }
    pub(super) async fn logout(&mut self) -> Result<()> {
        match self {
            Self::Claude(_) => anyhow::bail!("External login"),
            Self::Acp(s) => s.logout().await,
            Self::Codex(s) => s.logout().await,
        }
    }
    pub(super) async fn discover(&mut self, cwd: &Path) -> Result<()> {
        match self {
            Self::Claude(s) => s.open_text(cwd, "default").await,
            Self::Acp(s) => {
                s.open(cwd, "default", None, &[]).await?;
                s.discover_commands().await
            }
            Self::Codex(s) => s.discover().await,
        }
    }
    pub(super) fn models(&self) -> &[Model] {
        match self {
            Self::Claude(s) => &s.models,
            Self::Acp(s) => s.models(),
            Self::Codex(s) => s.models(),
        }
    }
    pub(super) async fn open(
        &mut self,
        cwd: &Path,
        model: &str,
        prior: Option<&str>,
        servers: &[Value],
        disabled_skills: &[String],
        mode: cadre_provider_core::RuntimeMode,
    ) -> Result<()> {
        match self {
            Self::Claude(s) => s.open(cwd, model, prior, servers).await,
            Self::Acp(s) => s.open(cwd, model, prior, servers).await,
            Self::Codex(s) => {
                s.open(cwd, model, prior, servers, disabled_skills, mode)
                    .await
            }
        }
    }
    pub(super) async fn select_options(
        &mut self,
        options: &crate::command::ModelOptions,
    ) -> Result<()> {
        if let Self::Codex(session) = self {
            session.select_speed(options.service_tier.as_deref())?;
        } else {
            anyhow::ensure!(options.service_tier.is_none(), "Unsupported service tier");
        }
        let Some((key, value)) = &options.reasoning else {
            return Ok(());
        };
        match self {
            Self::Claude(s) => s.select_reasoning(key, value).await,
            Self::Acp(s) => s.select_reasoning(key, value).await,
            Self::Codex(s) => s.select_reasoning(key, value),
        }
    }
    pub(super) fn id(&self) -> &str {
        match self {
            Self::Claude(s) => s.id(),
            Self::Acp(s) => s.id(),
            Self::Codex(s) => s.id(),
        }
    }
    pub(super) fn running(&mut self) -> bool {
        match self {
            Self::Claude(_) => false,
            Self::Acp(s) => s.running(),
            Self::Codex(s) => s.running(),
        }
    }
    pub(super) fn supports_load(&self) -> bool {
        match self {
            Self::Claude(_) => true,
            Self::Acp(s) => s.supports_load(),
            Self::Codex(_) => true,
        }
    }
    pub(super) fn supports_images(&self) -> bool {
        match self {
            Self::Claude(_) => false,
            Self::Acp(s) => s.supports_images(),
            Self::Codex(s) => s.supports_images(),
        }
    }
    pub(super) async fn prompt(
        &mut self,
        blocks: Vec<Value>,
        output: mpsc::Sender<PromptEvent>,
        plan: bool,
        context: &Value,
    ) -> Result<End> {
        match self {
            Self::Claude(s) => s.prompt(blocks, output).await,
            Self::Acp(s) => s.prompt(blocks, output).await,
            Self::Codex(s) => s.prompt(blocks, output, plan, context).await,
        }
    }
    pub(super) async fn cancel(&mut self) {
        match self {
            Self::Claude(s) => s.cancel(),
            Self::Acp(s) => s.cancel().await,
            Self::Codex(s) => s.cancel().await,
        }
    }
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn local_codex_login_follows_cli_without_owning_its_credentials() -> Result<()> {
    use std::{fs, os::unix::fs::PermissionsExt};

    let dir = tempfile::tempdir()?;
    let work = dir.path();
    let program = work.join("codex");
    let home = work.join("profile");
    fs::create_dir(&home)?;
    fs::write(
        &program,
        r#"#!/usr/bin/env python3
import base64, json, os, pathlib, sys
root = pathlib.Path(__file__).parent
isolated = os.getenv("CODEX_HOME") == str(root / "profile")
signed_in = False
for line in sys.stdin:
    req = json.loads(line)
    if "id" not in req: continue
    method, result = req["method"], {}
    if method == "getAuthStatus":
        assert not isolated and req["params"]["includeToken"]
        account = (root / "account").read_text()
        if account:
            data = {"https://api.openai.com/auth": {"chatgpt_account_id": account}}
            payload = base64.urlsafe_b64encode(json.dumps(data).encode()).decode().rstrip("=")
            result = {"authMethod": "chatgpt", "authToken": "test." + payload + ".test"}
    elif method == "account/login/start":
        assert isolated and 'cli_auth_credentials_store="ephemeral"' in sys.argv
        assert req["params"]["chatgptAccountId"] == "first"
        signed_in = True
        result = {"type": req["params"]["type"]}
    elif method == "account/read":
        assert isolated
        result = {"account": {"type": "chatgpt"} if signed_in else None}
    else: assert method == "initialize"
    print(json.dumps({"id": req["id"], "result": result}), flush=True)
"#,
    )?;
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700))?;
    let account = work.join("account");
    let connect = || cadre_codex::Session::connect_with_local_login(&program, work, &home, work);
    fs::write(&account, "first")?;
    let mut active = Session::Codex(connect().await?);
    assert_eq!(active.authenticated().await?, Some(true));
    assert!(active.methods().is_empty() && !active.can_logout());
    let Session::Codex(mut client) = active else {
        unreachable!()
    };
    assert!(client.logout().await.is_err());
    fs::write(&account, "second")?;
    assert!(!client.login_current().await);
    fs::write(&account, "")?;
    let mut fresh = Session::Codex(connect().await?);
    assert_eq!(fresh.authenticated().await?, Some(false));
    assert_eq!(fresh.methods()[0].id, "chatgpt");
    Ok(())
}
