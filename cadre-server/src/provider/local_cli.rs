//! Only the standard Mac CLI installations may use the host's login.
//! CLI credentials and browser callbacks stay with the CLI.
use super::*;
use cadre_provider_core::{AuthMethod, Model, Process};
use std::process::Stdio;

// Turbo is a process flag, independent of the ACP session's mode selector.
pub(super) fn antigravity_flag(mode: cadre_provider_core::RuntimeMode) -> Result<&'static str> {
    use cadre_provider_core::RuntimeMode;
    match mode {
        RuntimeMode::Full => Ok("--dangerously-skip-permissions"),
        RuntimeMode::Supervised | RuntimeMode::Auto => Ok("--sandbox"),
        RuntimeMode::Edits => anyhow::bail!("Unsupported Antigravity permissions"),
    }
}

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

    pub(super) async fn antigravity_models(
        self,
        provider: &Provider,
    ) -> Result<AntigravityCatalog> {
        ensure!(self == Self::Antigravity, "Expected Antigravity");
        let mut command = self.command(provider)?;
        let response = timeout(Duration::from_secs(8), command.arg("models").output()).await??;
        ensure!(response.status.success(), "Model listing unavailable");
        Ok(parse_antigravity_models(std::str::from_utf8(
            &response.stdout,
        )?))
    }

    pub(super) async fn limits(self, provider: &Provider) -> Result<Value> {
        ensure!(self == Self::Antigravity, "Expected Antigravity");
        let output = timeout(
            Duration::from_secs(10),
            self.command(provider)?.args(["usage", "--json"]).output(),
        )
        .await??;
        ensure!(
            output.status.success() && output.stdout.len() <= 1_048_576,
            "Usage unavailable"
        );
        antigravity_limits(&serde_json::from_slice(&output.stdout)?)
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

#[derive(Default)]
pub(super) struct AntigravityCatalog {
    pub(super) models: Vec<Model>,
    pub(super) reasoning: HashMap<String, Value>,
}

// `agy models` lists one row per effort, while ACP selects the base model and
// thought_level separately. Names such as "Orchestrator (Neon)" are literal.
fn parse_antigravity_models(output: &str) -> AntigravityCatalog {
    const LEVELS: [(&str, &str); 6] = [
        ("none", "None"),
        ("low", "Low"),
        ("medium", "Medium"),
        ("high", "High"),
        ("xhigh", "Extra"),
        ("max", "Max"),
    ];
    let mut catalog = AntigravityCatalog::default();
    let mut levels = HashMap::<&str, [bool; LEVELS.len()]>::new();
    for line in output.lines() {
        let Some((id, name)) = line.split_once('\t') else {
            continue;
        };
        if id.is_empty()
            || id.len() > 512
            || !id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_./:".contains(&c))
            || name.trim().is_empty()
            || name.len() > 512
            || name.chars().any(char::is_control)
        {
            continue;
        }
        let mut effort = None;
        let (id, name) = if let Some((base, level)) = id.rsplit_once('-')
            && let Some((title, label)) = name.strip_suffix(')').and_then(|s| s.rsplit_once(" ("))
            && !base.is_empty()
            && !title.is_empty()
            && label.eq_ignore_ascii_case(level)
            && let Some(index) = LEVELS.iter().position(|(key, _)| *key == level)
        {
            effort = Some(index);
            (base, title)
        } else {
            (id, name)
        };
        if levels.len() >= 512 && !levels.contains_key(id) {
            continue;
        }
        let available = levels.entry(id).or_insert_with(|| {
            catalog.models.push(Model {
                id: id.into(),
                name: name.into(),
                selected: catalog.models.is_empty(),
            });
            [false; LEVELS.len()]
        });
        if let Some(index) = effort {
            available[index] = true;
        }
    }
    for (id, available) in levels {
        let choices: Vec<_> = LEVELS
            .into_iter()
            .zip(available)
            .filter_map(|(level, listed)| listed.then_some(level))
            .collect();
        if choices.len() < 2 {
            continue;
        }
        // The CLI doesn't flag defaults. A live ACP session supplies its actual
        // descriptor and validates any selected level before sending the prompt.
        let preferred = if id.starts_with("claude-") {
            "medium"
        } else {
            "high"
        };
        let current = choices
            .iter()
            .find(|(k, _)| *k == preferred)
            .unwrap_or(&choices[0])
            .0;
        let options: Vec<_> = choices
            .into_iter()
            .map(|(key, label)| json!({"id":key, "label":label, "isDefault":key == current}))
            .collect();
        catalog.reasoning.insert(
            id.into(),
            json!({
                "id":"thought_level", "label":"Thinking Level", "type":"select",
                "role":"reasoning", "currentValue":current, "options":options
            }),
        );
    }
    catalog
}

impl Provider {
    pub(super) async fn local_login_current(&self) -> Result<bool> {
        match self.local_cli {
            None => Ok(true),
            Some(cli) => timeout(Duration::from_secs(6), cli.signed_in(self)).await?,
        }
    }
}

#[test]
fn antigravity_catalog_uses_acp_model_ids_and_preserves_named_variants() {
    let catalog = parse_antigravity_models(
        "Fetching available models...\ngemini-4-neon-high\tGemini Neon (High)\r\n\
         gemini-4-neon-xhigh\tGemini Neon (XHigh)\n\
         gemini-pro-orchestrator-neon\tOrchestrator (Neon)\n\
         claude-sonnet-5-5-low\tClaude Sonnet 5.5 (Low)\n\
         claude-sonnet-5-5-medium\tClaude Sonnet 5.5 (Medium)\n\
         gemini-4-neon-low\tGemini Neon (Low)\n\
         gemini-4-neon-high\tGemini Neon (High)\n\
         actual-high\tActual\nbad id\tSkip\nother\tSkip\ttoo",
    );
    assert_eq!(
        catalog
            .models
            .iter()
            .map(|m| (m.id.as_str(), m.name.as_str(), m.selected))
            .collect::<Vec<_>>(),
        [
            ("gemini-4-neon", "Gemini Neon", true),
            ("gemini-pro-orchestrator-neon", "Orchestrator (Neon)", false),
            ("claude-sonnet-5-5", "Claude Sonnet 5.5", false),
            ("actual-high", "Actual", false),
        ]
    );
    assert_eq!(catalog.reasoning.len(), 2);
    let neon = &catalog.reasoning["gemini-4-neon"];
    assert_eq!(neon["currentValue"], "high");
    assert_eq!(
        neon["options"],
        json!([
            {"id":"low","label":"Low","isDefault":false},
            {"id":"high","label":"High","isDefault":true},
            {"id":"xhigh","label":"Extra","isDefault":false},
        ])
    );
    let sonnet = &catalog.reasoning["claude-sonnet-5-5"];
    assert_eq!(sonnet["currentValue"], "medium");
    assert_eq!(sonnet["options"].as_array().unwrap().len(), 2);
}

fn antigravity_limits(status: &Value) -> Result<Value> {
    ensure!(
        status["status"] == "SUCCESS",
        "Antigravity usage unavailable"
    );
    let mut windows = Vec::new();
    let groups = status["command"]["data"]["groups"]
        .as_array()
        .context("Missing usage groups")?;
    for bucket in groups
        .iter()
        .filter_map(|g| g["buckets"].as_array())
        .flatten()
    {
        let Some(id) = bucket["id"].as_str() else {
            continue;
        };
        let Some((prefix, period)) = id.split_once('-') else {
            continue;
        };
        let family = match prefix {
            "gemini" => "Gemini",
            "3p" => "Claude & GPT",
            _ => continue,
        };
        let (kind, label, mins) = match period {
            "5h" => ("session", "5h", 300),
            "weekly" => ("weekly", "Weekly", 10080),
            _ => continue,
        };
        let remaining = bucket["remaining_fraction"]
            .as_f64()
            .filter(|f| (0.0..=1.0).contains(f))
            .context("Invalid remaining fraction")?;
        let mut row = json!({"id":id,"kind":kind,"label":format!("{family} · {label}"),"windowDurationMins":mins,"usedPercent":100.-remaining*100.});
        if let Some(at) = bucket["reset_time"]
            .as_str()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        {
            row["resetsAt"] = json!(at.to_utc());
        }
        windows.push(row);
    }
    ensure!(!windows.is_empty(), "No reported Antigravity limits");
    windows.sort_by_key(|w| {
        (
            w["id"].as_str().is_none_or(|s| !s.starts_with("gemini-")),
            w["windowDurationMins"].as_u64(),
        )
    });
    Ok(json!({"windows":windows,"checkedAt":chrono::Utc::now()}))
}

#[test]
fn antigravity_separates_quota_groups_and_omits_unknown_resets() {
    let mut value = json!({"status":"SUCCESS","command":{"data":{"groups":[
       {"buckets":[{"id":"gemini-weekly","remaining_fraction":0.88},{"id":"gemini-5h","remaining_fraction":0.25,"reset_time":"2026-12-27T04:12:00Z"}]},
       {"buckets":[{"id":"3p-weekly","remaining_fraction":0.0},{"id":"3p-5h","remaining_fraction":1.0}]}]}}});
    let result = antigravity_limits(&value).unwrap();
    let rows = &result["windows"];
    assert_eq!(rows[0]["usedPercent"], 75.0);
    assert_eq!(rows[0]["resetsAt"], "2026-12-27T04:12:00Z");
    assert_eq!(rows[2]["usedPercent"], 0.0);
    assert_eq!(rows[3]["usedPercent"], 100.0);
    assert!(rows[2].get("resetsAt").is_none());
    value["command"]["data"]["groups"][0]["buckets"][0]["remaining_fraction"] = Value::Null;
    assert!(antigravity_limits(&value).is_err());
}
