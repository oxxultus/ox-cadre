//! Only the standard Mac CLI installations may use the host's login.
//! CLI credentials and browser callbacks stay with the CLI.
use super::*;
use cadre_provider_core::{AuthMethod, Process};
use std::process::Stdio;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LocalCli {
    Claude,
    Antigravity,
}

impl LocalCli {
    const ALL: [Self; 2] = [Self::Claude, Self::Antigravity];

    fn spec(
        self,
    ) -> (
        &'static str,
        &'static str,
        &'static str,
        &'static [&'static str],
    ) {
        match self {
            Self::Claude => ("localClaude", "Claude Code", "claude", &[]),
            Self::Antigravity => ("localGoogle", "Antigravity (Gemini)", "agy", &["acp"]),
        }
    }

    pub(super) fn defaults(records: &mut Value) {
        for cli in Self::ALL {
            let (id, label, binary, args) = cli.spec();
            let Some(path) = installed_cli(binary) else {
                continue;
            };
            let (driver, config) = if cli == Self::Claude {
                ("claudeAgent", json!({}))
            } else {
                (
                    "acpRegistry",
                    json!({"source":"local", "commandPath":path, "commandArgs":args}),
                )
            };
            records[id] =
                json!({"driver":driver,"displayName":label,"enabled":true,"config":config});
        }
    }

    pub(super) fn trusted(agent: &Provider, record: &Value) -> Option<Self> {
        if record
            .get("environment")
            .is_some_and(|v| !v.as_array().is_some_and(Vec::is_empty))
        {
            return None;
        }
        let config = &record["config"];
        Self::ALL.into_iter().find(|cli| {
            let (id, _, binary, args) = cli.spec();
            agent.instance == id
                && agent.arguments == args
                && if *cli == Self::Claude {
                    agent.driver == Driver::ClaudeAgent
                        && config
                            .get("binaryPath")
                            .is_none_or(|p| p == "" || p == "claude")
                } else {
                    agent.driver == Driver::AcpRegistry
                        && config.get("agentId").is_none_or(|id| id == "")
                        && config["source"] == "local"
                        && installed_cli(binary).is_some_and(|p| config["commandPath"] == json!(p))
                }
                && installed_cli(binary)
                    .and_then(|p| p.canonicalize().ok())
                    .as_ref()
                    == Some(&agent.command)
        })
    }

    pub(super) fn label(self) -> &'static str {
        self.spec().1
    }

    pub(super) fn methods(self) -> Vec<AuthMethod> {
        vec![AuthMethod {
            id: "local-cli".into(),
            name: self.label().into(),
        }]
    }

    fn command(self, provider: &Provider) -> Result<tokio::process::Command> {
        let mut cmd = Process::command(&provider.command, &provider.directory.join("work"), None)?;
        cmd.kill_on_drop(true)
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        if self == Self::Claude {
            cmd.args(["--setting-sources", "", "auth"]);
        }
        Ok(cmd)
    }

    pub(super) async fn signed_in(self, provider: &Provider) -> Result<bool> {
        match self {
            Self::Claude => {
                let response = self
                    .command(provider)?
                    .args(["status", "--json"])
                    .output()
                    .await?;
                let status: Value = serde_json::from_slice(&response.stdout)?;
                Ok(response.status.success()
                    && status["loggedIn"] == true
                    && status["authMethod"] == "claude.ai")
            }
            Self::Antigravity => Ok(self
                .command(provider)?
                .args(["login", "--status"])
                .stdout(Stdio::null())
                .status()
                .await?
                .success()),
        }
    }

    pub(super) async fn login(self, provider: &Provider) -> Result<()> {
        let mut child = self
            .command(provider)?
            .arg("login")
            .stdout(Stdio::null())
            .spawn()?;
        if self == Self::Antigravity {
            // macOS may complete the account login in Antigravity while the CLI
            // is still waiting for its own browser callback.
            loop {
                tokio::select! {
                    status = child.wait() => {
                        let _ = status?;
                        ensure!(provider.local_login_current().await?, "Google sign-in did not complete");
                        return Ok(());
                    }
                    _ = tokio::time::sleep(Duration::from_secs(3)) => {
                        if matches!(provider.local_login_current().await, Ok(true)) {
                            return Ok(());
                        }
                    }
                }
            }
        }
        ensure!(
            child.wait().await?.success(),
            "CLI sign-in did not complete"
        );
        Ok(())
    }
}

impl Provider {
    pub(super) async fn local_login_current(&self) -> Result<bool> {
        match self.local_cli {
            None => Ok(true),
            Some(cli) => timeout(Duration::from_secs(6), cli.signed_in(self)).await?,
        }
    }
}
