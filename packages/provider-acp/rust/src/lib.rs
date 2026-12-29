//! One ACP v1 stdio process per conversation. No client filesystem or terminal capabilities.
mod catalog;
mod history;
use anyhow::{Context, Result, bail, ensure};
use cadre_provider_core::{
    AuthMethod, AuthRequired, Consent, Decision, End, Model, Process, PromptEvent, PromptRequest,
    SteerInput,
};
pub use catalog::models;
use serde_json::{Value, json};
use std::{path::Path, time::Duration};
use tokio::{
    sync::{mpsc, oneshot},
    time::timeout,
};

struct Redirect {
    id: u64,
    queued: String,
    completed: Option<Value>,
}

pub struct Session {
    process: Process,
    replay: Option<history::Replay>,
    id: String,
    next: u64,
    suggestion: Option<String>,
    hello: Value,
    models: Vec<Model>,
    commands: Option<(String, Vec<Value>)>,
    reasoning: Option<Value>,
    mode: Option<Value>,
    consent: Option<mpsc::Sender<Consent>>,
    steering: Option<mpsc::Receiver<SteerInput>>,
}

// Only offer unambiguous single-use choices. A session or project grant must
// never be selected as the fallback for "allow once".
async fn permission(params: &Value, events: &mpsc::Sender<PromptEvent>) -> Option<String> {
    let options = params["options"].as_array()?;
    if options.len() > 32 {
        return None;
    }
    let mut ids = std::collections::HashSet::new();
    let mut allow = None;
    let mut reject = None;
    for option in options {
        let id = option["optionId"].as_str()?;
        if id.trim().is_empty() || id.len() > 512 || !ids.insert(id) {
            return None;
        }
        match option["kind"].as_str()? {
            "allow_once" if allow.is_none() => allow = Some(id),
            "reject_once" if reject.is_none() => reject = Some(id),
            "allow_always" | "reject_always" => {}
            _ => return None,
        }
    }
    let allow = allow?;
    let tool = &params["toolCall"];
    let title = tool["title"].as_str()?.trim();
    if title.is_empty() || title.len() > 1024 {
        return None;
    }
    let kind = match tool["kind"].as_str() {
        Some("execute") => "command",
        Some("read") => "file-read",
        Some("edit" | "delete" | "move") => "file-change",
        _ => "permission",
    };
    let mut prompt = title.to_owned();
    for entry in tool["content"].as_array().into_iter().flatten() {
        if let Some(text) = entry["content"]["text"].as_str() {
            prompt.push('\n');
            prompt.push_str(text);
        }
    }
    if let Some(input) = tool.get("rawInput").filter(|v| !v.is_null()) {
        prompt.push('\n');
        prompt.push_str(&input.to_string());
    }
    if prompt.len() > 16 * 1024 || prompt.contains('\0') {
        return None;
    }
    let (answer, rx) = oneshot::channel();
    events
        .send(PromptEvent::Request(
            PromptRequest::Approval {
                kind,
                prompt,
                options: Default::default(),
            },
            answer,
        ))
        .await
        .ok()?;
    match rx.await.ok()? {
        Decision::Accept => Some(allow.to_owned()),
        Decision::Decline => reject.map(str::to_owned),
        _ => None,
    }
}

impl Session {
    pub async fn connect(
        program: &Path,
        args: &[String],
        environment: &std::collections::BTreeMap<String, String>,
        cwd: &Path,
        home: Option<&Path>,
        interactive: bool,
        suggestions: bool,
    ) -> Result<Self> {
        let mut cmd = Process::command(program, cwd, home)?;
        cmd.args(args).envs(environment);
        let mut agent = Self {
            process: Process::spawn(cmd)?,
            replay: None,
            id: String::new(),
            next: 0,
            hello: Value::Null,
            models: Vec::new(),
            commands: None,
            reasoning: None,
            mode: None,
            consent: None,
            steering: None,
            suggestion: None,
        };
        let mut capabilities = if interactive {
            json!({"elicitation":{"url":{}}})
        } else {
            json!({})
        };
        if suggestions {
            capabilities["session"] = json!({"promptSuggestions":{}});
        }
        let hello = agent
            .call(
                "initialize",
                json!({
                    "protocolVersion":1,"clientCapabilities":capabilities,
                    "clientInfo":{"name":"cadre","version":env!("CARGO_PKG_VERSION")}
                }),
                None,
            )
            .await?;
        ensure!(hello["protocolVersion"] == 1, "Unsupported ACP version");
        agent.hello = hello;
        Ok(agent)
    }

    pub fn methods(&self) -> Vec<AuthMethod> {
        catalog::methods(&self.hello)
    }

    pub fn configurable_providers(&self) -> bool {
        self.hello["agentCapabilities"]["providers"].is_object()
    }

    pub async fn list_providers(&mut self) -> Result<Value> {
        ensure!(
            self.configurable_providers(),
            "Provider configuration unsupported"
        );
        self.call("providers/list", json!({}), None).await
    }

    pub async fn configure_provider(&mut self, settings: Value, disable: bool) -> Result<()> {
        ensure!(
            self.configurable_providers(),
            "Provider configuration unsupported"
        );
        let method = if disable {
            "providers/disable"
        } else {
            "providers/set"
        };
        ensure!(
            self.call(method, settings, None).await?.is_object(),
            "Missing configuration response"
        );
        Ok(())
    }

    pub fn can_logout(&self) -> bool {
        self.hello["agentCapabilities"]["auth"]["logout"].is_object()
    }

    pub async fn authenticated(&mut self) -> Result<Option<bool>> {
        if !self.hello["agentCapabilities"]["auth"]["status"].is_object() {
            return Ok(None);
        }
        let result = self.call("auth/status", json!({}), None).await?;
        Ok(match result["state"].as_str() {
            Some("authenticated") => Some(true),
            Some("unauthenticated") => Some(false),
            _ => None,
        })
    }

    pub async fn login(&mut self, method: &str, consent: mpsc::Sender<Consent>) -> Result<()> {
        ensure!(
            self.methods().iter().any(|m| m.id == method),
            "Unavailable ACP login"
        );
        self.consent = Some(consent);
        let result = self
            .call("authenticate", json!({"methodId":method}), None)
            .await;
        self.consent = None;
        ensure!(result?.is_object(), "Missing ACP login response");
        Ok(())
    }

    pub async fn logout(&mut self) -> Result<()> {
        ensure!(self.can_logout(), "ACP logout unsupported");
        ensure!(
            self.call("logout", json!({}), None).await?.is_object(),
            "Missing ACP logout response"
        );
        Ok(())
    }

    pub fn commands(&self) -> Option<&[Value]> {
        let (id, commands) = self.commands.as_ref()?;
        (id == &self.id).then_some(commands)
    }

    // Some agents post the initial catalog immediately after session/new returns.
    // Only the disposable discovery session waits. Regular turns consume updates inline.
    pub async fn discover_commands(&mut self) -> Result<()> {
        if self.commands().is_none() {
            if let Ok(result) =
                timeout(Duration::from_millis(300), self.read_result(None, None)).await
            {
                result?;
            }
        }
        Ok(())
    }

    pub fn models(&self) -> &[Model] {
        &self.models
    }

    pub fn reasoning(&self) -> Option<&Value> {
        self.reasoning.as_ref()
    }

    fn mode_option(setup: &Value) -> Option<&Value> {
        setup["configOptions"]
            .as_array()?
            .iter()
            .find(|v| v["category"] == "mode" && v["type"] == "select")
    }

    pub async fn select_mode(&mut self, value: &str) -> Result<()> {
        let mode = self.mode.as_ref().context("No ACP mode selector")?;
        let id = mode["id"]
            .as_str()
            .context("Invalid ACP mode selector")?
            .to_owned();
        ensure!(
            mode["options"]
                .as_array()
                .is_some_and(|options| options.iter().any(|o| o["value"] == value)),
            "Unsupported ACP mode"
        );
        if mode["currentValue"] != value {
            let result = self
                .call(
                    "session/set_config_option",
                    json!({"sessionId":self.id,"configId":id,"value":value}),
                    None,
                )
                .await?;
            let mode = Self::mode_option(&result).context("Missing ACP mode after selection")?;
            ensure!(
                mode["id"] == id && mode["currentValue"] == value,
                "Agent did not confirm ACP mode"
            );
            self.mode = Some(mode.clone());
        }
        Ok(())
    }

    pub async fn select_reasoning(&mut self, id: &str, value: &str) -> Result<()> {
        let descriptor = self
            .reasoning
            .as_ref()
            .context("Reasoning control not offered")?;
        ensure!(
            descriptor["id"] == id
                && descriptor["options"]
                    .as_array()
                    .is_some_and(|choices| choices.iter().any(|c| c["id"] == value)),
            "Unsupported reasoning choice"
        );
        if descriptor["currentValue"] != value {
            let updated = self
                .call(
                    "session/set_config_option",
                    json!({"sessionId":self.id,"configId":id,"value":value}),
                    None,
                )
                .await?;
            let selected = catalog::reasoning(&updated)
                .context("Reasoning control missing after selection")?;
            ensure!(
                selected["id"] == id && selected["currentValue"] == value,
                "Agent did not confirm reasoning choice"
            );
            self.reasoning = Some(selected);
            self.mode = Self::mode_option(&updated).cloned();
        }
        Ok(())
    }

    pub async fn open(
        &mut self,
        cwd: &Path,
        model: &str,
        prior: Option<&str>,
        servers: &[Value],
    ) -> Result<()> {
        ensure!(
            cwd.is_absolute() && self.id.is_empty(),
            "Invalid ACP session"
        );
        ensure!(
            self.supports_http_mcp() || !servers.iter().any(|s| s["type"] == "http"),
            "Agent does not support HTTP MCP servers"
        );
        let mut params = json!({"cwd":cwd,"mcpServers":servers});
        let mut setup = if let Some(id) = prior {
            ensure!(self.supports_load(), "Agent cannot restore history");
            params["sessionId"] = json!(id);
            self.id = id.to_owned();
            self.call("session/load", params, None).await?
        } else {
            let result = self.call("session/new", params, None).await?;
            self.id = result["sessionId"]
                .as_str()
                .filter(|id| !id.is_empty() && id.len() <= 4096)
                .context("Invalid ACP session id")?
                .to_owned();
            result
        };
        if model != "default" {
            if let Some(option) = catalog::selector(&setup) {
                if option["currentValue"] != model {
                    let key = option["id"].as_str().context("Invalid model option")?;
                    let selected = self
                        .call(
                            "session/set_config_option",
                            json!({"sessionId":self.id,"configId":key,"value":model}),
                            None,
                        )
                        .await?;
                    ensure!(
                        selected["configOptions"]
                            .as_array()
                            .is_some_and(|options| options
                                .iter()
                                .any(|o| o["id"] == key && o["currentValue"] == model)),
                        "Model was not selected"
                    );
                    setup["configOptions"] = selected["configOptions"].clone();
                }
            } else if setup["models"]["currentModelId"] != model {
                ensure!(
                    setup["models"]["availableModels"]
                        .as_array()
                        .is_some_and(|list| list.iter().any(|item| item["modelId"] == model)),
                    "Model unavailable"
                );
                self.call(
                    "session/set_model",
                    json!({"sessionId":self.id,"modelId":model}),
                    None,
                )
                .await?;
            }
        }
        self.reasoning = catalog::reasoning(&setup);
        self.mode = Self::mode_option(&setup).cloned();
        self.models = catalog::models(&setup);
        Ok(())
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn running(&mut self) -> bool {
        self.process.running()
    }

    pub async fn cancel(&mut self) {
        // Give the agent a bounded chance to acknowledge the outstanding prompt
        // before kill_on_drop reaps it. Discard any updates after the stop.
        let _ = timeout(Duration::from_millis(500), async {
            self.process
                .send(json!({
                    "jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":self.id}
                }))
                .await?;
            self.read_result(Some(self.next), None).await
        })
        .await;
    }

    pub fn supports_http_mcp(&self) -> bool {
        self.hello["agentCapabilities"]["mcpCapabilities"]["http"] == true
    }

    pub fn supports_load(&self) -> bool {
        self.hello["agentCapabilities"]["loadSession"] == true
    }

    pub fn supports_images(&self) -> bool {
        self.hello["agentCapabilities"]["promptCapabilities"]["image"] == true
    }

    pub fn set_steering(&mut self, steering: mpsc::Receiver<SteerInput>) {
        self.steering = Some(steering);
    }

    pub fn take_suggestion(&mut self) -> Option<String> {
        self.suggestion.take()
    }

    pub async fn prompt(
        &mut self,
        blocks: Vec<Value>,
        output: mpsc::Sender<PromptEvent>,
    ) -> Result<End> {
        self.suggestion = None;
        let result = self
            .call(
                "session/prompt",
                json!({
                    "sessionId":self.id,"prompt":blocks
                }),
                Some(output),
            )
            .await?;
        match result["stopReason"].as_str() {
            Some("end_turn") => Ok(End::Complete),
            Some("cancelled") => Ok(End::Cancelled),
            _ => bail!("Incomplete provider response"),
        }
    }

    async fn call(
        &mut self,
        method: &str,
        params: Value,
        stream: Option<mpsc::Sender<PromptEvent>>,
    ) -> Result<Value> {
        self.next += 1;
        let request = self.next;
        self.process
            .send(json!({"jsonrpc":"2.0","id":request,"method":method,"params":params}))
            .await?;
        self.read_result(Some(request), stream).await
    }

    async fn read_result(
        &mut self,
        mut request: Option<u64>,
        stream: Option<mpsc::Sender<PromptEvent>>,
    ) -> Result<Value> {
        let mut steering = stream.as_ref().and_then(|_| self.steering.take());
        let mut redirect: Option<Redirect> = None;
        loop {
            let frame = tokio::select! {
                biased;
                frame = self.process.read(1024 * 1024) => frame?,
                input = async { steering.as_mut().unwrap().recv().await },
                    if steering.is_some() && redirect.is_none() => {
                    let Some((queued, blocks)) = input else { steering = None; continue };
                    let valid = blocks.as_ref().is_ok_and(|items| self.supports_images()
                        || items.iter().all(|block| block["type"] == "text"));
                    if !valid {
                        stream.as_ref().context("Missing prompt stream")?.send(PromptEvent::Steered { queued, accepted: false }).await?;
                        continue;
                    }
                    self.next += 1;
                    self.process.send(json!({"jsonrpc":"2.0","id":self.next,"method":"session/prompt",
                        "params":{"sessionId":self.id,"prompt":blocks?}})).await?;
                    redirect = Some(Redirect { id: self.next, queued, completed: None });
                    continue;
                }
            };
            ensure!(frame["jsonrpc"] == "2.0", "Invalid ACP frame");
            let method = frame["method"].as_str();
            if let Some(pending) = redirect.as_mut() {
                let next = Some(pending.id);
                let id = frame["id"].as_u64();
                let success =
                    frame.get("error").is_none() && frame["result"]["stopReason"] == "end_turn";
                // Retiring the old request isn't enough to prove delivery. Its final
                // frame can race a rejection of the new prompt on the same session.
                if method.is_none() && id == request && request != next && success {
                    pending.completed = Some(frame["result"].clone());
                    request = next;
                    continue;
                }
                let continued = pending.completed.is_some()
                    && method == Some("session/update")
                    && frame["params"]["sessionId"] == self.id
                    && matches!(
                        frame["params"]["update"]["sessionUpdate"].as_str(),
                        Some("agent_message_chunk" | "agent_thought_chunk" | "tool_call" | "plan")
                    );
                let answered = method.is_none() && id == next;
                if continued || answered {
                    let accepted = continued || success;
                    if accepted {
                        self.suggestion = None;
                    }
                    stream
                        .as_ref()
                        .context("Missing prompt stream")?
                        .send(PromptEvent::Steered {
                            queued: std::mem::take(&mut pending.queued),
                            accepted,
                        })
                        .await?;
                    if frame.get("error").is_some()
                        && let Some(result) = pending.completed.take()
                    {
                        return Ok(result);
                    }
                    redirect = None;
                    if answered && request != next {
                        continue;
                    }
                }
            }
            let Some(method) = method else {
                ensure!(
                    frame["id"].as_u64() == request && request.is_some(),
                    "Unmatched ACP response"
                );
                if frame["error"]["code"] == -32000 {
                    return Err(AuthRequired.into());
                }
                ensure!(frame.get("error").is_none(), "ACP request failed");
                return frame.get("result").cloned().context("Missing ACP result");
            };
            let params = &frame["params"];
            if let Some(id) = frame.get("id") {
                let answer = if method == "elicitation/create"
                    && params["mode"] == "url"
                    && request.is_some()
                    && params["requestId"].as_u64() == request
                    && params["elicitationId"]
                        .as_str()
                        .is_some_and(|id| !id.trim().is_empty())
                    && let Some(url) = params["url"].as_str().filter(|s| s.len() <= 16_384)
                    && let Some(consent) = self.consent.as_ref()
                {
                    let (answer, rx) = oneshot::channel();
                    consent
                        .send(Consent {
                            user_code: None,
                            url: url.into(),
                            answer,
                        })
                        .await
                        .map_err(|_| anyhow::anyhow!("Login cancelled"))?;
                    let action = if rx.await.unwrap_or(false) {
                        "accept"
                    } else {
                        "decline"
                    };
                    json!({"jsonrpc":"2.0","id":id,"result":{"action":action}})
                } else if method == "session/request_permission" {
                    let choice = if let Some(events) = &stream
                        && params["sessionId"] == self.id
                    {
                        permission(params, events).await
                    } else {
                        None
                    };
                    let outcome = match choice {
                        Some(value) => json!({"outcome":"selected","optionId":value}),
                        None => json!({"outcome":"cancelled"}),
                    };
                    json!({"jsonrpc":"2.0","id":id,"result":{"outcome":outcome}})
                } else {
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not supported"}})
                };
                self.process.send(answer).await?;
                continue;
            }
            if method == "session/update"
                && params["update"]["sessionUpdate"] == "available_commands_update"
                && let Some(id) = params["sessionId"].as_str()
                && !id.is_empty()
                && id.len() <= 4096
                && (self.id.is_empty() || id == self.id)
                && let Some(rows) = params["update"]["availableCommands"].as_array()
            {
                self.commands = Some((id.to_owned(), rows.clone()));
                if request.is_none() {
                    return Ok(Value::Null);
                }
                continue;
            }
            if method == "session/update"
                && params["sessionId"] == self.id
                && params["update"]["sessionUpdate"] == "config_option_update"
            {
                self.reasoning = catalog::reasoning(&params["update"]);
            }
            if stream.is_some()
                && method == "session/update"
                && params["sessionId"] == self.id
                && params["update"]["sessionUpdate"] == "prompt_suggestions_update"
            {
                self.suggestion = params["update"]["suggestions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find_map(|item| {
                        let mut text = String::new();
                        for part in item["prompt"].as_array()? {
                            if part["type"] != "text" {
                                return None;
                            }
                            text.push_str(part["text"].as_str()?);
                            if text.len() > 8192 {
                                return None;
                            }
                        }
                        Some(text)
                    });
            }
            if let Some(replay) = self.replay.as_mut()
                && method == "session/update"
                && params["sessionId"] == self.id
            {
                replay.push(&params["update"])?;
            }
            if let Some(sender) = &stream
                && method == "session/update"
                && params["sessionId"] == self.id
                && let Some(tool) = tool(&params["update"])
            {
                sender
                    .send(PromptEvent::Activity(tool))
                    .await
                    .context("Stream closed")?;
            }
            // session/load may replay history. Only the live prompt can append assistant text.
            if let Some(sender) = &stream
                && method == "session/update"
                && params["sessionId"] == self.id
                && params["update"]["sessionUpdate"] == "agent_message_chunk"
            {
                let content = &params["update"]["content"];
                ensure!(content["type"] == "text", "Non-text response");
                let text = content["text"].as_str().context("Missing text")?;
                if !text.is_empty() {
                    sender
                        .send(PromptEvent::Text(text.to_owned()))
                        .await
                        .context("Stream closed")?;
                }
            }
        }
    }
}

fn tool(update: &Value) -> Option<cadre_provider_core::Activity> {
    let initial = match update["sessionUpdate"].as_str()? {
        "tool_call" => true,
        "tool_call_update" => false,
        _ => return None,
    };
    let id = update["toolCallId"]
        .as_str()
        .filter(|v| !v.is_empty() && v.len() <= 512)?;
    let status = match update["status"].as_str() {
        Some("completed") => "completed",
        Some("failed") => "failed",
        _ if initial => "running",
        _ => return None,
    };
    Some(cadre_provider_core::Activity::Tool {
        app: None,
        id: id.to_owned(),
        name: update["title"]
            .as_str()
            .map(str::trim)
            .filter(|v| !v.is_empty() && v.len() <= 1024)
            .map(str::to_owned),
        input: update.get("rawInput").cloned(),
        output: update.get("rawOutput").cloned(),
        status,
    })
}
