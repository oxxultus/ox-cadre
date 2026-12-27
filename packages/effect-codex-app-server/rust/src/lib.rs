//! One isolated Codex app-server per active conversation.
mod commands;
pub use commands::{slash_commands, supports_command};
mod history;
mod local_login;
pub use history::Conversation;
mod policy;
use cadre_provider_core::RuntimeMode;
mod turn;
mod workspace;

use anyhow::{Context, Result, bail, ensure};
use cadre_provider_core::{AuthRequired, Consent, Model, Process};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::Path,
};
use tokio::sync::{mpsc, oneshot};

pub type SteerInput = (String, Result<Vec<Value>>);

pub struct Session {
    pub signed_in: Option<bool>,
    local_login: Option<local_login::LocalLogin>,
    managed: bool,
    io: Process,
    next: u64,
    deferred: VecDeque<Value>,
    steering: Option<mpsc::Receiver<SteerInput>>,
    allowances: HashSet<&'static str>,
    id: String,
    turn: Option<Box<str>>,
    sample_turn: Option<Box<str>>,
    models: Vec<Model>,
    pub reasoning: HashMap<String, Value>,
    pub fast_tiers: HashMap<String, String>,
    service_tier: Option<String>,
    images: HashSet<String>,
    model: String,
    effort: Option<String>,
    mode: RuntimeMode,
    ephemeral: bool,
}

fn text(v: &Value) -> Result<&str> {
    v.as_str()
        .filter(|s| {
            !s.is_empty() && s.len() <= 512 && s.trim() == *s && !s.chars().any(char::is_control)
        })
        .context("Invalid Codex identifier")
}

impl Session {
    pub async fn connect(program: &Path, cwd: &Path, home: &Path) -> Result<Self> {
        Self::connect_with_config(program, cwd, home, &[]).await
    }
    pub async fn connect_with_config(
        program: &Path,
        cwd: &Path,
        home: &Path,
        config: &[String],
    ) -> Result<Self> {
        Self::connect_with_environment(program, cwd, home, config, &Default::default()).await
    }

    pub async fn connect_with_environment(
        program: &Path,
        cwd: &Path,
        home: &Path,
        config: &[String],
        environment: &std::collections::BTreeMap<String, String>,
    ) -> Result<Self> {
        let mut cmd = Self::command(program, cwd, Some(home))?;
        cmd.envs(environment)
            .env("CODEX_HOME", home)
            .args(["-c", "cli_auth_credentials_store=\"file\""]);
        for value in config {
            cmd.arg("-c").arg(value);
        }
        Self::initialize(cmd, !config.is_empty()).await
    }

    fn command(program: &Path, cwd: &Path, home: Option<&Path>) -> Result<tokio::process::Command> {
        let mut cmd = Process::command(program, cwd, home)?;
        cmd.args([
            "app-server",
            "--listen",
            "stdio://",
            "-c",
            "analytics.enabled=false",
        ]);
        Ok(cmd)
    }

    async fn initialize(cmd: tokio::process::Command, managed: bool) -> Result<Self> {
        let mut session = Self {
            local_login: None,
            managed,
            signed_in: managed.then_some(true),
            io: Process::spawn(cmd)?,
            next: 0,
            deferred: VecDeque::new(),
            steering: None,
            allowances: HashSet::new(),
            id: String::new(),
            turn: None,
            sample_turn: None,
            models: vec![],
            reasoning: HashMap::new(),
            images: HashSet::new(),
            model: String::new(),
            effort: None,
            fast_tiers: HashMap::new(),
            service_tier: None,
            mode: RuntimeMode::Supervised,
            ephemeral: false,
        };
        session.call("initialize",json!({"capabilities":{"experimentalApi":true},"clientInfo":{"name":"cadre","title":"Cadre","version":env!("CARGO_PKG_VERSION")}})).await?;
        session.io.send(json!({"method":"initialized"})).await?;
        Ok(session)
    }

    async fn reject(&mut self, frame: &Value) -> Result<()> {
        self.io
            .send(
                json!({"id":frame["id"],"error":{"code":-32601,"message":"Request not supported"}}),
            )
            .await
    }

    async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next += 1;
        self.io
            .send(json!({"id":self.next,"method":method,"params":params}))
            .await?;
        // A local model may stream and finish before the turn/start response arrives.
        let mut budget = 2 * 1024 * 1024usize;
        loop {
            let frame = self.read_frame().await?;
            if let Some(event) = frame["method"].as_str() {
                if matches!(
                    method,
                    "turn/start" | "turn/steer" | "review/start" | "thread/compact/start"
                ) && frame["params"]["threadId"] == self.id
                    || self.turn.is_some()
                        && matches!(method, "thread/read" | "turn/steer")
                        && (frame.get("id").is_some() || frame["params"]["threadId"].is_string())
                    || method == "account/login/start" && event == "account/login/completed"
                {
                    budget = budget
                        .checked_sub(frame.to_string().len())
                        .context("Too many early events")?;
                    ensure!(self.deferred.len() < 2048, "Too many early events");
                    self.deferred.push_back(frame);
                } else if frame.get("id").is_some() {
                    self.reject(&frame).await?;
                }
                continue;
            }
            ensure!(
                frame["id"] == self.next && frame.get("error").is_none(),
                "Codex request failed"
            );
            return frame
                .get("result")
                .cloned()
                .context("Missing Codex response");
        }
    }

    async fn event(&mut self) -> Result<Value> {
        if let Some(next) = self.deferred.pop_front() {
            return Ok(next);
        }
        self.read_frame().await
    }

    pub async fn rate_limits(&mut self) -> Result<Value> {
        self.call("account/rateLimits/read", Value::Null).await
    }
    pub async fn consume_reset(&mut self, key: &str, credit: Option<&str>) -> Result<Value> {
        let mut params = json!({"idempotencyKey":key});
        if let Some(credit) = credit {
            params["creditId"] = json!(credit)
        }
        self.call("account/rateLimitResetCredit/consume", params)
            .await
    }
    pub async fn upload_feedback(&mut self, reason: Option<&str>) -> Result<Value> {
        let mut params = json!({"classification":"bug","threadId":self.id,"includeLogs":true});
        if let Some(reason) = reason {
            params["reason"] = json!(reason)
        }
        self.call("feedback/upload", params).await
    }

    pub async fn authenticated(&mut self) -> Result<Option<bool>> {
        if self.managed {
            return Ok(self.signed_in);
        }
        let status = self
            .call("account/read", json!({"refreshToken":false}))
            .await?;
        self.signed_in = if status["account"].is_object() {
            Some(true)
        } else if status["requiresOpenaiAuth"] == false {
            None
        } else {
            Some(false)
        };
        Ok(self.signed_in)
    }

    pub async fn login(
        &mut self,
        method: &str,
        device: bool,
        consent: mpsc::Sender<Consent>,
    ) -> Result<()> {
        ensure!(
            self.local_login.is_none() && method == "chatgpt",
            "Unsupported Codex login"
        );
        let kind = if device {
            "chatgptDeviceCode"
        } else {
            "chatgpt"
        };
        let start = self
            .call("account/login/start", json!({"type":kind}))
            .await?;
        ensure!(start["type"] == kind, "Invalid login");
        let user_code = if device {
            let code = text(&start["userCode"])?;
            ensure!(
                code.len() <= 256 && !code.chars().any(char::is_control),
                "Invalid device code"
            );
            Some(code.to_owned())
        } else {
            None
        };
        let id = text(&start["loginId"])?;
        let url = start[if device { "verificationUrl" } else { "authUrl" }]
            .as_str()
            .filter(|s| s.starts_with("https://") && s.len() <= 16384)
            .context("Invalid login URL")?
            .to_owned();
        let (answer, rx) = oneshot::channel();
        consent
            .send(Consent {
                url,
                answer,
                user_code,
            })
            .await
            .map_err(|_| anyhow::anyhow!("Sign-in cancelled"))?;
        if !rx.await.unwrap_or(false) {
            self.call("account/login/cancel", json!({"loginId":id}))
                .await?;
            bail!("Sign-in cancelled")
        }
        loop {
            let frame = self.event().await?;
            if frame.get("id").is_some() {
                self.reject(&frame).await?;
                continue;
            }
            if frame["method"] == "account/login/completed" && frame["params"]["loginId"] == id {
                ensure!(frame["params"]["success"] == true, "Codex login failed");
                return Ok(());
            }
        }
    }

    pub async fn logout(&mut self) -> Result<()> {
        ensure!(self.local_login.is_none(), "Sign out in the Codex CLI");
        self.call("account/logout", json!({})).await?;
        ensure!(
            self.authenticated().await? == Some(false),
            "Logout not confirmed"
        );
        Ok(())
    }

    pub async fn discover(&mut self) -> Result<()> {
        let mut cursor = Value::Null;
        let mut seen = HashSet::new();
        for _ in 0..16 {
            let page = self
                .call(
                    "model/list",
                    json!({"cursor":cursor,"limit":100,"includeHidden":false}),
                )
                .await?;
            for item in page["data"].as_array().context("Invalid model catalog")? {
                if item["hidden"] == true {
                    continue;
                }
                let id = text(&item["model"])?;
                if !seen.insert(id.to_owned()) {
                    continue;
                }
                ensure!(seen.len() <= 512, "Too many models");
                self.models.push(Model {
                    id: id.to_owned(),
                    name: text(&item["displayName"]).unwrap_or(id).to_owned(),
                    selected: item["isDefault"] == true,
                });
                if item["inputModalities"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|v| v == "image"))
                {
                    self.images.insert(id.to_owned());
                }
                if let Some(tier) = fast_tier(item) {
                    self.fast_tiers.insert(id.to_owned(), tier.to_owned());
                }
                if let Some(descriptor) = reasoning(item) {
                    self.reasoning.insert(id.to_owned(), descriptor);
                }
            }
            if page["nextCursor"].is_null() {
                ensure!(!self.models.is_empty(), "Empty Codex model list");
                return Ok(());
            }
            cursor = page["nextCursor"].clone();
        }
        bail!("Incomplete Codex model list")
    }

    pub async fn ephemeral(&mut self, cwd: &Path, model: &str) -> Result<String> {
        self.ephemeral = true;
        self.open(cwd, model, None, &[], &[], RuntimeMode::Supervised)
            .await?;
        Ok(self.model.clone())
    }

    pub async fn open(
        &mut self,
        cwd: &Path,
        model: &str,
        prior: Option<&str>,
        servers: &[Value],
        disabled_skills: &[String],
        mode: RuntimeMode,
    ) -> Result<()> {
        if self.authenticated().await? == Some(false) {
            return Err(AuthRequired.into());
        }
        self.discover().await?;
        let mut mcp = serde_json::Map::new();
        for server in servers {
            let name = text(&server["name"])?;
            let http = server["type"] == "http";
            let mut entry = if http {
                json!({"url":server["url"]})
            } else {
                json!({"command":server["command"],"args":server["args"]})
            };
            let source = if http { "headers" } else { "env" };
            let mut values = serde_json::Map::new();
            for pair in server[source].as_array().into_iter().flatten() {
                let key = text(&pair["name"])?;
                let value = pair["value"]
                    .as_str()
                    .context("Expected string MCP value")?;
                ensure!(
                    values.insert(key.to_owned(), json!(value)).is_none(),
                    "Duplicate MCP value"
                );
            }
            if !values.is_empty() {
                entry[if http { "http_headers" } else { "env" }] = Value::Object(values);
            }
            mcp.insert(name.to_owned(), entry);
        }
        if mode != RuntimeMode::Supervised {
            ensure!(
                !self.ephemeral && !self.restricted_modes().await?.contains(&mode.id()),
                "Codex runtime mode restricted"
            );
        }
        let policy = policy::Policy(mode);
        let mut params = json!({"cwd":cwd,"approvalPolicy":policy.approvals(),"approvalsReviewer":policy.reviewer(),"sandbox":policy.load_sandbox(),"config":{"mcp_servers":mcp}});
        if self.ephemeral {
            params["ephemeral"] = json!(true);
            params["config"]["web_search"] = json!("disabled");
            params["config"]["features"] =
                json!({"shell_tool":false,"apps":false,"multi_agent":false});
        }
        if !disabled_skills.is_empty() {
            let rules: Vec<_> = disabled_skills
                .iter()
                .map(|name| json!({"name":name, "enabled":false}))
                .collect();
            params["config"]["skills"] = json!({"config":rules});
        }
        if model != "default" {
            ensure!(
                self.models.iter().any(|m| m.id == model),
                "Unknown Codex model"
            );
            params["model"] = json!(model);
        }
        let method = if let Some(id) = prior {
            params["threadId"] = json!(id);
            params["excludeTurns"] = json!(true);
            "thread/resume"
        } else {
            "thread/start"
        };
        let response = self.call(method, params).await?;
        let id = text(&response["thread"]["id"])?;
        ensure!(
            prior.is_none_or(|p| p == id)
                && Path::new(response["cwd"].as_str().context("Missing cwd")?).canonicalize()?
                    == cwd.canonicalize()?,
            "Codex session mismatch"
        );
        ensure!(policy.confirms(&response), "Unexpected Codex permissions");
        let selected = text(&response["model"])?;
        ensure!(
            model == "default" || selected == model,
            "Codex model mismatch"
        );
        if self.id != id || self.mode != mode {
            self.allowances.clear();
        }
        self.id = id.to_owned();
        self.model = selected.to_owned();
        self.mode = mode;
        Ok(())
    }

    pub fn select_speed(&mut self, tier: Option<&str>) -> Result<()> {
        self.service_tier = turn_tier(self.fast_tiers.get(&self.model).map(String::as_str), tier)?
            .map(str::to_owned);
        Ok(())
    }

    pub fn select_reasoning(&mut self, key: &str, value: &str) -> Result<()> {
        ensure!(
            key == "reasoningEffort"
                && self
                    .reasoning
                    .get(&self.model)
                    .and_then(|d| d["options"].as_array())
                    .is_some_and(|a| a.iter().any(|o| o["id"] == value)),
            "Invalid Codex reasoning effort"
        );
        self.effort = Some(value.to_owned());
        Ok(())
    }

    pub async fn mcp_resource(&mut self, server: &str, uri: &str) -> Result<Value> {
        self.call(
            "mcpServer/resource/read",
            json!({"threadId":self.id,"server":server,"uri":uri}),
        )
        .await
    }
    pub async fn mcp_tool(&mut self, server: &str, name: &str) -> Result<Option<Value>> {
        let response = self
            .call(
                "mcpServerStatus/list",
                json!({"threadId":self.id,"serverName":server,"detail":"toolsAndAuthOnly"}),
            )
            .await?;
        Ok(response["data"]
            .as_array()
            .context("Missing MCP status")?
            .iter()
            .find(|s| s["name"] == server)
            .and_then(|s| s["tools"].as_object())
            .and_then(|tools| tools.values().find(|v| v["name"] == name))
            .cloned())
    }
    pub async fn mcp_call(&mut self, server: &str, name: &str, arguments: &Value) -> Result<Value> {
        self.call(
            "mcpServer/tool/call",
            json!({"threadId":self.id,"server":server,"tool":name,"arguments":arguments}),
        )
        .await
    }

    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn models(&self) -> &[Model] {
        &self.models
    }
    pub fn running(&mut self) -> bool {
        self.io.running()
    }
    pub fn supports_images(&self) -> bool {
        self.images.contains(&self.model)
    }
}

fn fast_tier(item: &Value) -> Option<&str> {
    item["serviceTiers"]
        .as_array()?
        .iter()
        .filter_map(|tier| tier["id"].as_str())
        .find(|id| matches!(*id, "priority" | "fast"))
}

fn turn_tier<'a>(supported: Option<&'a str>, requested: Option<&str>) -> Result<Option<&'a str>> {
    match requested {
        None => Ok(supported.map(|_| "default")),
        Some("default") => Ok(Some("default")),
        Some(id) if Some(id) == supported => Ok(supported),
        _ => anyhow::bail!("Fast mode is unavailable for this Codex model"),
    }
}

#[test]
fn speed_requires_an_advertised_tier_and_resets_on_reuse() -> Result<()> {
    let model = json!({"serviceTiers":[{"id":"other"},{"id":"priority","name":"Fast"}]});
    let tier = fast_tier(&model);
    assert_eq!(turn_tier(tier, Some("priority"))?, Some("priority"));
    assert_eq!(turn_tier(tier, None)?, Some("default"));
    assert_eq!(turn_tier(tier, Some("default"))?, Some("default"));
    assert!(turn_tier(tier, Some("fast")).is_err());
    assert!(turn_tier(fast_tier(&json!({"serviceTiers":[]})), Some("priority")).is_err());
    assert_eq!(turn_tier(None, None)?, None);
    Ok(())
}

pub fn reasoning_effort_label(id: &str) -> &str {
    match id {
        "none" => "None",
        "minimal" => "Minimal",
        "low" => "Low",
        "medium" => "Medium",
        "high" => "High",
        "xhigh" => "Extra High",
        "max" => "Max",
        "ultra" => "Ultra",
        _ => id,
    }
}

fn reasoning(item: &Value) -> Option<Value> {
    let default = text(&item["defaultReasoningEffort"]).ok()?;
    let mut options = Vec::new();
    let mut seen = HashSet::new();
    for row in item["supportedReasoningEfforts"].as_array()? {
        let value = text(&row["reasoningEffort"]).ok()?;
        if !seen.insert(value) || value.len() > 64 || seen.len() > 32 {
            return None;
        }
        options.push(json!({
            "id": value,
            "label": reasoning_effort_label(value),
            "isDefault": value == default,
        }));
    }
    seen.contains(default).then(||json!({"id":"reasoningEffort","label":"Reasoning","type":"select","role":"reasoning","currentValue":default,"options":options}))
}
