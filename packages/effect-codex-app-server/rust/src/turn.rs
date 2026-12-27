use super::{Session, text};
use anyhow::{Context, Result, bail, ensure};
use cadre_provider_core::SubagentEntry;
use cadre_provider_core::{Activity, ApprovalOptions, CommandEvent};
use cadre_provider_core::{Decision, End, Plan, PromptEvent, PromptRequest, RuntimeMode};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};
use tokio::{
    sync::{mpsc, oneshot},
    time::timeout,
};

impl Session {
    pub async fn cancel(&mut self) {
        if let Some(id) = self.turn.take() {
            let _ = timeout(
                Duration::from_millis(500),
                self.call("turn/interrupt", json!({"threadId":self.id,"turnId":id})),
            )
            .await;
        }
    }

    pub fn set_steering(&mut self, receiver: mpsc::Receiver<super::SteerInput>) {
        self.steering = Some(receiver);
    }

    fn turn_input(&self, blocks: Vec<Value>) -> Result<Vec<Value>> {
        let mut input = Vec::new();
        for block in blocks {
            match block["type"].as_str() {
                Some("text") => input.push(block),
                Some("image") if self.supports_images() => {
                    let mime = block["mimeType"].as_str().context("Missing image type")?;
                    let data = block["data"].as_str().context("Missing image")?;
                    input.push(json!({"type":"image","url":format!("data:{mime};base64,{data}")}));
                }
                _ => bail!("Unsupported input"),
            }
        }
        Ok(input)
    }

    pub async fn prompt(
        &mut self,
        blocks: Vec<Value>,
        output: mpsc::Sender<PromptEvent>,
        plan: bool,
        context: &Value,
    ) -> Result<End> {
        self.prompt_with_schema(blocks, output, plan, context, &Value::Null)
            .await
    }

    pub async fn prompt_with_schema(
        &mut self,
        blocks: Vec<Value>,
        output: mpsc::Sender<PromptEvent>,
        plan: bool,
        context: &Value,
        schema: &Value,
    ) -> Result<End> {
        let input = self.turn_input(blocks)?;
        let policy = super::policy::Policy(self.mode);
        let mut params = json!({
            "threadId":self.id, "input":input, "model":self.model, "effort":self.effort,
            "collaborationMode":{"mode":if plan {"plan"} else {"default"},
              "settings":{"model":self.model,"reasoning_effort":self.effort}},
            "approvalPolicy":policy.approvals(),"approvalsReviewer":policy.reviewer(),"sandboxPolicy":policy.sandbox()
        });
        if let Some(tier) = &self.service_tier {
            params["serviceTierForTurn"] = json!(tier);
        }
        if !context.is_null() {
            params["additionalContext"] = context.clone();
        }
        if !schema.is_null() {
            params["outputSchema"] = schema.clone();
        }
        self.sample_turn = None;
        let start = self.call("turn/start", params).await?;
        let turn = text(&start["turn"]["id"])?;
        let end = self.stream_turn(turn, output, false).await?;
        if !self.ephemeral && schema.is_null() && end == End::Complete {
            self.sample_turn = Some(turn.into());
        }
        Ok(end)
    }

    pub async fn prompt_suggestion(
        &mut self,
        model: Option<&str>,
        effort: &str,
        instruction: &str,
    ) -> Result<(String, Option<(String, cadre_provider_core::Usage)>)> {
        let turn = self
            .sample_turn
            .take()
            .context("No completed turn to sample")?;
        let model = model.unwrap_or(&self.model).to_owned();
        ensure!(
            self.models.iter().any(|m| m.id == model),
            "Unknown suggestion model"
        );
        let response = self
            .call(
                "thread/sample",
                json!({
                    "threadId": self.id,
                    "expectedTurnId": turn,
                    "turnTrigger": "automation",
                    "model": model,
                    "effort": effort,
                    "disableMcp": true,
                    "prompt": instruction
                }),
            )
            .await?;
        ensure!(
            response
                .get("sourceTurnId")
                .is_none_or(|value| value == turn.as_ref()),
            "Stale suggestion"
        );
        Ok((
            response["text"].as_str().unwrap_or_default().to_owned(),
            sample_usage(&model, &response),
        ))
    }

    pub(super) async fn stream_turn(
        &mut self,
        turn: &str,
        output: mpsc::Sender<PromptEvent>,
        compact: bool,
    ) -> Result<End> {
        self.turn = Some(turn.into());
        let mut streamed = HashSet::new();
        let mut asked = HashSet::new();
        let mut streaming_item = None;
        let mut last_usage_total = None;
        let mut children = HashSet::new();
        let mut hydrated = HashSet::new();
        let mut child_allowances = HashMap::<String, HashSet<&'static str>>::new();
        let mut file_changes = HashMap::new();
        let mut proposed = false;
        let mut steering = self.steering.take();
        loop {
            let frame = tokio::select! {
                biased;
                frame=self.event()=>frame?,
                value=async{steering.as_mut().unwrap().recv().await},if steering.is_some()=>{
                    let Some((queued,content))=value else{steering=None;continue};
                    let accepted = match content.and_then(|blocks| self.turn_input(blocks)) {
                        Ok(input) => self.call("turn/steer", json!({
                            "threadId":self.id,"expectedTurnId":turn,"input":input
                        })).await.is_ok_and(|v| v["turnId"] == turn),
                        Err(_) => false,
                    };
                    if accepted {
                        // A provider may continue sending deltas under the same id after a steer.
                        streaming_item = None;
                    }
                    output.send(PromptEvent::Steered{queued,accepted}).await.context("Stream closed")?;
                    continue
                }
            };
            let p = &frame["params"];
            let method = frame["method"]
                .as_str()
                .context("Invalid Codex notification")?;
            let matching = p["threadId"] == self.id && p["turnId"] == turn;
            // Only a child announced by this parent turn can forward a request.
            // Child turns finish independently and never drive the parent's lifecycle.
            let owner = p["threadId"].as_str().unwrap_or_default();
            let child_request = owner != self.id
                && child_allowances.contains_key(owner)
                && p["turnId"].as_str().is_some_and(|s| !s.is_empty());
            let request_matches = matching || child_request;
            if request_matches
                && matches!(method, "item/started" | "item/completed")
                && p["item"]["type"] == "fileChange"
                && let Ok(id) = text(&p["item"]["id"])
            {
                let key = (owner.to_owned(), id.to_owned());
                file_changes.remove(&key);
                if method == "item/started"
                    && file_changes.len() < 64
                    && let Some(summary) = file_change_summary(&p["item"]["changes"])
                {
                    file_changes.insert(key, summary);
                }
            }
            if let Some(id) = frame.get("id") {
                if method == "mcpServer/elicitation/request" {
                    let result = if request_matches {
                        mcp_elicitation(p, &output, self.mode).await
                    } else {
                        json!({"action":"cancel","content":null})
                    };
                    self.io.send(json!({"id":id,"result":result})).await?;
                } else if request_matches
                    && matches!(
                        method,
                        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval"
                    )
                {
                    // Codex can send the paths on item/started and a null reason on the request.
                    let files = if method == "item/fileChange/requestApproval" {
                        p["itemId"]
                            .as_str()
                            .and_then(|id| file_changes.remove(&(owner.to_owned(), id.to_owned())))
                    } else {
                        None
                    };
                    let decision = approval(
                        method,
                        p,
                        files,
                        &output,
                        self.mode,
                        child_allowances
                            .get_mut(owner)
                            .unwrap_or(&mut self.allowances),
                    )
                    .await;
                    self.io
                        .send(json!({"id":id,"result":{"decision":decision}}))
                        .await?;
                } else if request_matches
                    && method == "item/tool/requestUserInput"
                    && let Some(questions) = questions(&p["questions"])
                {
                    let (answer, rx) = oneshot::channel();
                    output
                        .send(PromptEvent::Request(
                            PromptRequest::Questions(questions),
                            answer,
                        ))
                        .await
                        .context("Stream closed")?;
                    let Decision::Answers(values) = rx.await.context("Request cancelled")? else {
                        bail!("Expected question answers")
                    };
                    let mut answers = serde_json::Map::new();
                    for (key, value) in values.as_object().context("Missing answers")? {
                        let selections = value
                            .as_array()
                            .map(Vec::as_slice)
                            .unwrap_or_else(|| std::slice::from_ref(value));
                        answers.insert(key.clone(), json!({"answers":selections}));
                    }
                    self.io
                        .send(json!({"id":id,"result":{"answers":answers}}))
                        .await?;
                } else {
                    self.reject(&frame).await?
                }
                continue;
            }
            if p["threadId"] != self.id {
                continue;
            }
            if matching
                && matches!(method, "item/started" | "item/completed")
                && matches!(
                    p["item"]["type"].as_str(),
                    Some("collabAgentToolCall" | "subAgentActivity")
                )
            {
                for mut child in subagents(&p["item"], &mut children) {
                    if matches!(child.status, "running" | "pending") && child.native_id != self.id {
                        hydrated.remove(&child.native_id);
                        child_allowances.entry(child.native_id.clone()).or_default();
                    } else {
                        child_allowances.remove(&child.native_id);
                    }
                    if matches!(child.status, "completed" | "failed" | "interrupted")
                        && method == "item/completed"
                        && hydrated.insert(child.native_id.clone())
                    {
                        // Codex v2 reports child status on the parent, but keeps the answer
                        // on the child. Never attribute a sibling's or inherited turn to it.
                        if let Ok(reply) = self
                            .call(
                                "thread/read",
                                json!({"threadId":child.native_id,"includeTurns":true}),
                            )
                            .await
                        {
                            child.transcript =
                                child_transcript(&reply["thread"], &self.id, &child.native_id);
                            if let Some(answer) =
                                child.transcript.iter().rev().find_map(|entry| match entry {
                                    SubagentEntry::Message { text, .. } => Some(text),
                                    _ => None,
                                })
                            {
                                child.result = Some(answer.chars().take(16384).collect());
                            }
                        }
                    }
                    output
                        .send(PromptEvent::Subagent(child))
                        .await
                        .context("Stream closed")?;
                }
                continue;
            }
            if matching && method == "item/completed" && p["item"]["type"] == "plan" {
                let markdown = p["item"]["text"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty() && s.len() <= 256 * 1024)
                    .context("Invalid proposed plan")?;
                output
                    .send(PromptEvent::Plan(Plan::Proposal(markdown.to_owned())))
                    .await
                    .context("Stream closed")?;
                proposed = true;
                continue;
            }
            if matching && method == "turn/plan/updated" {
                if let Some(todo) = todo(p) {
                    output
                        .send(PromptEvent::Plan(todo))
                        .await
                        .context("Stream closed")?;
                }
                continue;
            }
            if matching && let Some(command) = command_event(method, p) {
                output
                    .send(PromptEvent::Command(command))
                    .await
                    .context("Stream closed")?;
                continue;
            }
            if matching && matches!(method, "item/started" | "item/completed") {
                for activity in activities(method, &p["item"]) {
                    output
                        .send(PromptEvent::Activity(activity))
                        .await
                        .context("Stream closed")?;
                }
            }
            let previous_count = streamed.len();
            let chunk = match method {
                "thread/tokenUsage/updated" if matching => {
                    if let Some(usage) = usage(&self.model, &p["tokenUsage"])
                        && last_usage_total != Some(usage.total)
                    {
                        last_usage_total = Some(usage.total);
                        output
                            .send(PromptEvent::Usage(usage))
                            .await
                            .context("Stream closed")?;
                    }
                    continue;
                }
                "item/agentMessage/delta" if matching => {
                    let delta = p["delta"].as_str().context("Invalid delta")?;
                    if delta.is_empty() {
                        continue;
                    }
                    let id = text(&p["itemId"])?;
                    if streaming_item.as_deref() != Some(id) {
                        if !streamed.insert(id.to_owned()) && streaming_item.is_some() {
                            continue;
                        }
                        streaming_item = Some(id.to_owned());
                    }
                    delta
                }
                "item/completed" if matching && p["item"]["type"] == "agentMessage" => {
                    let id = text(&p["item"]["id"])?;
                    let item = &p["item"];
                    if item["delivery"] == "async"
                        && let Some(rows) = message_questions(&item["questions"])
                    {
                        if asked.insert(id.to_owned()) {
                            ensure!(asked.len() <= 64, "Too many questions");
                            output
                                .send(PromptEvent::MessageQuestions(rows))
                                .await
                                .context("Stream closed")?;
                        }
                        continue;
                    }
                    let full = p["item"]["text"]
                        .as_str()
                        .context("Invalid Codex message")?;
                    if !streamed.insert(id.to_owned()) {
                        // A late completion must never overwrite a newer item or a redirect.
                        if streaming_item.as_deref() == Some(id) {
                            streaming_item = None;
                            if !full.is_empty() {
                                output
                                    .send(PromptEvent::TextSnapshot(full.to_owned()))
                                    .await
                                    .context("Stream closed")?;
                            }
                        }
                        continue;
                    }
                    streaming_item = None;
                    full
                }
                "item/completed"
                    if matching
                        && p["item"]["type"] == "exitedReviewMode"
                        && streamed.is_empty() =>
                {
                    p["item"]["review"]
                        .as_str()
                        .context("Missing Codex review")?
                }
                "turn/completed" if p["threadId"] == self.id && p["turn"]["id"] == turn => {
                    self.turn = None;
                    if compact && p["turn"]["status"] == "completed" && streamed.is_empty() {
                        output
                            .send(PromptEvent::Text("Context compacted.".into()))
                            .await
                            .context("Stream closed")?;
                    }
                    return match p["turn"]["status"].as_str() {
                        Some("completed") if proposed => Ok(End::Planned),
                        Some("completed") => Ok(End::Complete),
                        Some("interrupted") => Ok(End::Cancelled),
                        _ => bail!("Codex turn failed"),
                    };
                }
                _ => continue,
            };
            ensure!(streamed.len() <= 4096, "Too many message items");
            if previous_count != 0 && streamed.len() > previous_count {
                output
                    .send(PromptEvent::MessageBoundary)
                    .await
                    .context("Stream closed")?;
            }
            output
                .send(PromptEvent::Text(chunk.to_owned()))
                .await
                .context("Stream closed")?;
        }
    }
}

fn child_transcript(thread: &Value, parent: &str, child: &str) -> Vec<SubagentEntry> {
    if thread["id"] != child || thread["parentThreadId"] != parent || child == parent {
        return vec![];
    }
    let Some(items) = thread["turns"]
        .as_array()
        .and_then(|turns| turns.last())
        .and_then(|turn| turn["items"].as_array())
    else {
        return vec![];
    };
    let mut remaining = 512 * 1024;
    let mut entries = Vec::new();
    // Prefer the final response over old tool output in a long child turn.
    for item in items.iter().rev().take(256) {
        let Some(id) = item["id"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 512)
        else {
            continue;
        };
        let mut take = |key: &str, limit: usize| {
            let s = item[key].as_str().unwrap_or_default();
            let end = s.floor_char_boundary(s.len().min(limit).min(remaining));
            remaining -= end;
            s[..end].to_string()
        };
        match item["type"].as_str() {
            Some("agentMessage") => {
                let text = take("text", 128 * 1024);
                if !text.trim().is_empty() {
                    entries.push(SubagentEntry::Message {
                        id: id.into(),
                        text,
                    });
                }
            }
            Some("commandExecution") if item["status"] != "inProgress" => {
                let input = take("command", 16384);
                if !input.is_empty() {
                    entries.push(SubagentEntry::Command {
                        id: id.into(),
                        input,
                        output: take("aggregatedOutput", 65536),
                        exit_code: item["exitCode"].as_i64(),
                    });
                }
            }
            _ => {}
        }
    }
    entries.reverse();
    entries
}

fn subagents(item: &Value, known: &mut HashSet<String>) -> Vec<cadre_provider_core::Subagent> {
    use cadre_provider_core::Subagent;
    let field = |v: &Value, n: usize| {
        v.as_str()
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.chars().take(n).collect::<String>())
    };
    let mut accept =
        |id: &str| known.contains(id) || (known.len() < 64 && known.insert(id.to_owned()));
    if item["type"] == "subAgentActivity" {
        let Ok(id) = text(&item["agentThreadId"]) else {
            return vec![];
        };
        let status = match item["kind"].as_str() {
            Some("started" | "interacted") => "running",
            Some("completed") => "completed",
            Some("interrupted") => "interrupted",
            _ => return vec![],
        };
        if !accept(id) {
            return vec![];
        }
        return vec![Subagent {
            transcript: Vec::new(),
            workflow: false,
            native_id: id.to_owned(),
            status,
            title: field(&item["agentPath"], 256),
            prompt: None,
            model: field(&item["model"], 256),
            result: None,
        }];
    }
    let spawn = item["tool"] == "spawnAgent";
    let mut ids = std::collections::BTreeSet::new();
    for id in item["receiverThreadIds"]
        .as_array()
        .into_iter()
        .flatten()
        .take(64)
    {
        if let Ok(id) = text(id)
            && (spawn || item["agentsStates"][id].is_object())
            && accept(id)
        {
            ids.insert(id);
        }
    }
    for id in item["agentsStates"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.keys())
        .take(64)
    {
        if known.contains(id) {
            ids.insert(id.as_str());
        }
    }
    ids.into_iter()
        .filter_map(|id| {
            let state = &item["agentsStates"][id];
            let status = match state["status"].as_str() {
                Some("pendingInit") => "pending",
                Some("running") => "running",
                Some("interrupted") => "interrupted",
                Some("completed") => "completed",
                Some("errored" | "notFound") => "failed",
                Some("shutdown") => "cancelled",
                _ if spawn && item["status"] == "failed" => "failed",
                _ if spawn => "running",
                _ => return None,
            };
            Some(Subagent {
                transcript: Vec::new(),
                workflow: false,
                native_id: id.to_owned(),
                status,
                prompt: if spawn {
                    field(&item["prompt"], 16384)
                } else {
                    None
                },
                model: field(&item["model"], 256),
                title: None,
                result: field(&state["message"], 16384),
            })
        })
        .collect()
}

fn todo(p: &Value) -> Option<Plan> {
    let list = p["plan"].as_array()?;
    if list.len() > 256 || p.to_string().len() > 64 * 1024 {
        return None;
    }
    let mut steps = Vec::new();
    for (index, step) in list.iter().enumerate() {
        let status = match step["status"].as_str()? {
            "inProgress" => "running",
            "completed" => "completed",
            "pending" => "pending",
            _ => return None,
        };
        let text = step["step"].as_str()?.trim();
        if text.is_empty() {
            return None;
        }
        steps.push(json!({"id":format!("step-{}",index+1),"text":text,"status":status}));
    }
    let explanation = p["explanation"]
        .as_str()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_owned);
    Some(Plan::Todo { steps, explanation })
}

fn message_questions(input: &Value) -> Option<Vec<Value>> {
    let rows = input.as_array()?;
    if rows.is_empty() || rows.len() > 32 || input.to_string().len() > 32 * 1024 {
        return None;
    }
    rows.iter().enumerate().map(|(index, row)| {
        if row.get("isSecret").is_some_and(|v| v != false) {
            return None;
        }
        let title = row["title"].as_str()?.trim();
        if title.is_empty() {
            return None;
        }
        let mut options = Vec::new();
        let mut seen = HashSet::new();
        if !row["options"].is_null() {
            for option in row["options"].as_array()? {
                let label = option.as_str()?.trim();
                if !label.is_empty() && seen.insert(label) {
                    options.push(json!({"label":label,"description":label}));
                }
            }
        }
        Some(json!({"id":index.to_string(),"header":"Question","question":title,"options":options}))
    }).collect()
}

fn questions(input: &Value) -> Option<Vec<Value>> {
    let rows = input.as_array()?;
    if rows.is_empty() || rows.len() > 32 || input.to_string().len() > 32 * 1024 {
        return None;
    }
    let mut ids = HashSet::new();
    let mut questions = Vec::new();
    for row in rows {
        // This channel persists ordinary answers in history. Secrets need a separate transport.
        let id = text(&row["id"]).ok()?;
        if row.get("isSecret").is_some_and(|v| v != false) || !ids.insert(id) {
            return None;
        }
        let question = row["question"].as_str()?.trim();
        if question.is_empty() {
            return None;
        }
        let header = text(&row["header"]).unwrap_or("Question");
        let mut options = Vec::new();
        if !row["options"].is_null() {
            for option in row["options"].as_array()? {
                let label = text(&option["label"]).ok()?;
                let description = option["description"]
                    .as_str()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .unwrap_or(label);
                options.push(json!({"label":label,"description":description}));
            }
        }
        questions.push(json!({"id":id,"header":header,"question":question,"options":options}));
    }
    Some(questions)
}

fn mcp_confirmation(p: &Value) -> Option<String> {
    // Acknowledge only a confirmation. Never submit a blank form on the user's behalf.
    let schema = &p["requestedSchema"];
    if p["mode"] != "form"
        || schema["type"] != "object"
        || !schema["properties"].as_object()?.is_empty()
        || !schema
            .get("required")
            .is_none_or(|v| v.as_array().is_some_and(Vec::is_empty))
    {
        return None;
    }
    let server = p["serverName"].as_str()?.trim();
    let message = p["message"].as_str()?.trim();
    if server.is_empty()
        || server.chars().any(char::is_control)
        || message.is_empty()
        || message.contains('\0')
        || server.len() + message.len() > 16384
    {
        return None;
    }
    let mut prompt = format!("MCP · {server}\n{message}");
    if p["_meta"]["codex_approval_kind"] == "mcp_tool_call"
        && let Some(display) = p["_meta"]
            .get("tool_params_display")
            .filter(|v| !v.is_null())
    {
        let details = display
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| display.to_string());
        if details.contains('\0') || prompt.len() + details.len() > 32768 {
            return None;
        }
        if !details.trim().is_empty() && !prompt.contains(&details) {
            prompt.push('\n');
            prompt.push_str(&details);
        }
    }
    Some(prompt)
}

fn ordinary_tool_call(p: &Value) -> bool {
    let meta = &p["_meta"];
    let Some(tool) = meta["tool_name"].as_str() else {
        return false;
    };
    if meta["codex_approval_kind"] != "mcp_tool_call"
        || !(1..=128).contains(&tool.len())
        || !tool
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        || !p["url"].is_null()
        || !p["elicitationId"].is_null()
    {
        return false;
    }
    // Server questions and authorization flows are separate from Codex tool invocation prompts.
    let action = format!(
        "{} {} {}",
        tool, meta["tool_params"]["action"], meta["tool_params"]["operation"]
    )
    .to_ascii_lowercase()
    .replace(['-', '_'], "");
    ![
        "auth",
        "login",
        "signin",
        "permission",
        "grant",
        "revoke",
        "consent",
        "credential",
        "accesscontrol",
        "setaccess",
        "shareaccess",
        "invite",
        "requestsecret",
        "requestuserinput",
        "askuser",
        "confirm",
        "setrole",
        "changerole",
        "assignrole",
        "updateaccess",
        "approval",
        "approve",
        "changemode",
        "setruntimemode",
        "mcpserverupdate",
        "threadconfigure",
    ]
    .iter()
    .any(|word| action.contains(word))
}

async fn mcp_elicitation(
    p: &Value,
    output: &mpsc::Sender<PromptEvent>,
    mode: RuntimeMode,
) -> Value {
    let cancel = json!({"action":"cancel","content":null});
    let Some(prompt) = mcp_confirmation(p) else {
        return cancel;
    };
    let ordinary = ordinary_tool_call(p);
    if mode == RuntimeMode::Full && ordinary {
        return json!({"action":"accept","content":{}});
    }
    let supports = |scope: &str| {
        ordinary
            && p["_meta"]["persist"]
                .as_array()
                .is_some_and(|values| values.iter().any(|v| v == scope))
    };
    let internal = p["serverName"] == "cadre";
    let session = supports("session");
    let always = supports("always");
    let (answer, rx) = oneshot::channel();
    let request = PromptRequest::Approval {
        kind: "mcp-elicitation",
        prompt,
        options: ApprovalOptions {
            session,
            always: always && !internal,
            project_tool: (always && internal)
                .then(|| p["_meta"]["tool_name"].as_str().unwrap().to_owned()),
        },
    };
    if output
        .send(PromptEvent::Request(request, answer))
        .await
        .is_err()
    {
        return cancel;
    }
    match rx.await {
        Ok(Decision::Accept) => json!({"action":"accept","content":{}}),
        Ok(Decision::AcceptForSession) if session => {
            json!({"action":"accept","content":{},"_meta":{"persist":"session"}})
        }
        Ok(Decision::AcceptAlways) if always && !internal => {
            json!({"action":"accept","content":{},"_meta":{"persist":"always"}})
        }
        Ok(Decision::Decline) => json!({"action":"decline","content":null}),
        _ => cancel,
    }
}

#[cfg(test)]
#[tokio::test]
async fn codex_mcp_confirmation_requires_one_explicit_decision() {
    let (tx, mut rx) = mpsc::channel(1);
    let mut p = json!({"serverName":"cadre","message":"Read thread?","mode":"form","requestedSchema":{"type":"object","properties":{}}});
    for (decision, expected) in [
        (Decision::Decline, "decline"),
        (Decision::Accept, "accept"),
        (Decision::Cancel, "cancel"),
    ] {
        let (response, ()) = tokio::join!(mcp_elicitation(&p, &tx, RuntimeMode::Full), async {
            let Some(PromptEvent::Request(
                PromptRequest::Approval {
                    kind: "mcp-elicitation",
                    prompt,
                    ..
                },
                reply,
            )) = rx.recv().await
            else {
                panic!()
            };
            assert!(prompt.contains("cadre") && prompt.contains("Read thread?"));
            assert!(reply.send(decision).is_ok());
        });
        assert_eq!(response["action"], expected);
        assert_eq!(response["content"].is_object(), expected == "accept");
    }
    p["requestedSchema"]["properties"]["secret"] = json!({"type":"string"});
    assert!(mcp_confirmation(&p).is_none());
    p["requestedSchema"]["properties"] = json!({});
    p["mode"] = json!("url");
    assert!(mcp_confirmation(&p).is_none());
}

#[cfg(test)]
#[tokio::test]
async fn only_full_access_confirms_ordinary_tool_calls() {
    let (tx, mut rx) = mpsc::channel(1);
    let mut p = json!({"serverName":"cadre","message":"Allow tool?","mode":"form",
        "requestedSchema":{"type":"object","properties":{}},
        "_meta":{"codex_approval_kind":"mcp_tool_call","tool_name":"preview_navigate"}});
    for server in ["cadre", "external"] {
        p["serverName"] = json!(server);
        let result = mcp_elicitation(&p, &tx, RuntimeMode::Full).await;
        assert_eq!(result["action"], "accept");
        assert!(rx.try_recv().is_err());
    }
    let (response, ()) = tokio::join!(mcp_elicitation(&p, &tx, RuntimeMode::Supervised), async {
        let Some(PromptEvent::Request(_, answer)) = rx.recv().await else {
            panic!()
        };
        assert!(answer.send(Decision::Decline).is_ok());
    });
    assert_eq!(response["action"], "decline");
    p["_meta"]["persist"] = json!(["session", "always"]);
    for (choice, scope) in [
        (Decision::AcceptForSession, "session"),
        (Decision::AcceptAlways, "always"),
    ] {
        let (response, ()) =
            tokio::join!(mcp_elicitation(&p, &tx, RuntimeMode::Supervised), async {
                let Some(PromptEvent::Request(PromptRequest::Approval { options, .. }, answer)) =
                    rx.recv().await
                else {
                    panic!()
                };
                assert!(options.session && options.always && options.project_tool.is_none());
                assert!(answer.send(choice).is_ok());
            });
        assert_eq!(response["_meta"]["persist"], scope);
    }
    for tool in [
        "change_permissions",
        "login",
        "request_user_input",
        "request_secret",
        "confirm_action",
    ] {
        p["_meta"]["tool_name"] = json!(tool);
        assert!(!ordinary_tool_call(&p));
    }
    p["_meta"]["tool_name"] = json!("preview_navigate");
    p["requestedSchema"]["properties"]["secret"] = json!({"type":"string"});
    assert_eq!(
        mcp_elicitation(&p, &tx, RuntimeMode::Full).await["action"],
        "cancel"
    );
}

#[cfg(test)]
#[tokio::test]
async fn command_approval_is_scoped_to_session_and_unmanaged_commands() {
    let (tx, mut rx) = mpsc::channel(1);
    let method = "item/commandExecution/requestApproval";
    let cmd = json!({"command":"cargo build"});
    let mut grants = HashSet::new();
    for choice in [Decision::Accept, Decision::AcceptForSession] {
        let (reply, ()) = tokio::join!(
            approval(
                method,
                &cmd,
                None,
                &tx,
                RuntimeMode::Supervised,
                &mut grants
            ),
            async {
                let Some(PromptEvent::Request(PromptRequest::Approval { options, .. }, answer)) =
                    rx.recv().await
                else {
                    panic!()
                };
                assert!(options.session);
                assert!(answer.send(choice).is_ok());
            }
        );
        assert_eq!(
            reply,
            if grants.is_empty() {
                "accept"
            } else {
                "acceptForSession"
            }
        );
    }
    drop(rx);
    assert_eq!(
        approval(
            method,
            &cmd,
            None,
            &tx,
            RuntimeMode::Supervised,
            &mut grants
        )
        .await,
        "acceptForSession"
    );
    assert_eq!(
        approval(
            "item/fileChange/requestApproval",
            &json!({"reason":"edit"}),
            None,
            &tx,
            RuntimeMode::Supervised,
            &mut grants
        )
        .await,
        "cancel"
    );
    let network = json!({"command":"fetch","networkApprovalContext":{"host":"example.org"}});
    for mode in [RuntimeMode::Supervised, RuntimeMode::Full] {
        assert_eq!(
            approval(method, &network, None, &tx, mode, &mut grants).await,
            "cancel"
        );
    }
    grants.clear();
    assert_eq!(
        approval(method, &cmd, None, &tx, RuntimeMode::Full, &mut grants).await,
        "accept"
    );
    assert_eq!(
        approval(
            method,
            &Value::Null,
            None,
            &tx,
            RuntimeMode::Full,
            &mut grants
        )
        .await,
        "cancel"
    );
}

fn file_change_summary(changes: &Value) -> Option<String> {
    let mut summary = String::new();
    for change in changes.as_array()? {
        let kind = &change["kind"];
        let operation = kind["type"].as_str()?;
        let path = change["path"].as_str()?;
        if path.trim().is_empty() || !matches!(operation, "add" | "delete" | "update") {
            return None;
        }
        summary.push_str(&format!("{operation} {path:?}"));
        if let Some(target) = kind["move_path"].as_str() {
            summary.push_str(&format!(" → {target:?}"));
        }
        if summary.len() > 8192 {
            return None;
        }
        summary.push('\n');
    }
    (!summary.is_empty()).then_some(summary)
}

async fn approval(
    method: &str,
    params: &Value,
    files: Option<String>,
    output: &mpsc::Sender<PromptEvent>,
    mode: RuntimeMode,
    allowances: &mut HashSet<&'static str>,
) -> &'static str {
    let command = method == "item/commandExecution/requestApproval";
    let kind = if command { "command" } else { "file-change" };
    let managed = !params["networkApprovalContext"].is_null()
        || params
            .get("proposedNetworkPolicyAmendments")
            .is_some_and(|v| !v.is_null() && !v.as_array().is_some_and(Vec::is_empty));
    let provided = |key: &str| params[key].as_str().is_some_and(|s| !s.trim().is_empty());
    if command {
        if !provided("command") {
            return "cancel";
        }
        if !managed && mode == RuntimeMode::Full && params["grantRoot"].is_null() {
            return "accept";
        }
    } else if !params["grantRoot"].is_null() || (files.is_none() && !provided("reason")) {
        return "cancel";
    }
    let mut prompt = files.unwrap_or_default();
    for key in ["command", "cwd", "reason", "networkApprovalContext", "kind"] {
        let field = &params[key];
        if !field.is_null() {
            prompt.push_str(&format!("{key}: {field}\n"))
        }
    }
    if prompt.len() > 8192 {
        return "cancel";
    }
    let session = !managed && params["grantRoot"].is_null();
    if session && allowances.contains(kind) {
        return "acceptForSession";
    }
    let (answer, rx) = oneshot::channel();
    if output
        .send(PromptEvent::Request(
            PromptRequest::Approval {
                kind,
                prompt,
                options: ApprovalOptions {
                    session,
                    ..Default::default()
                },
            },
            answer,
        ))
        .await
        .is_err()
    {
        return "cancel";
    }
    match rx.await {
        Ok(Decision::Accept) => "accept",
        Ok(Decision::AcceptForSession) if session => {
            allowances.insert(kind);
            "acceptForSession"
        }
        Ok(Decision::Decline) => "decline",
        _ => "cancel",
    }
}

// Codex reports the last request and cumulative session counters. Never charge the
// entire session to a later request when the thread is resumed.
fn sample_usage(model: &str, response: &Value) -> Option<(String, cadre_provider_core::Usage)> {
    let id = response["responseId"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 512)?;
    let total = response["inputTokens"]
        .as_u64()?
        .checked_add(response["outputTokens"].as_u64()?)?;
    let tokens = json!({"total":{"totalTokens":total},"last":{
        "inputTokens":response["inputTokens"], "outputTokens":response["outputTokens"],
        "cachedInputTokens":response["cachedInputTokens"],"reasoningOutputTokens":0
    }});
    Some((format!("sample:{id}"), usage(model, &tokens)?))
}

fn usage(model: &str, v: &Value) -> Option<cadre_provider_core::Usage> {
    let last = &v["last"];
    let input = last["inputTokens"].as_u64()?;
    let output = last["outputTokens"].as_u64()?;
    let cached = last["cachedInputTokens"].as_u64()?;
    let reasoning = last["reasoningOutputTokens"].as_u64()?;
    let total = v["total"]["totalTokens"].as_u64()?;
    if cached > input
        || reasoning > output
        || total == 0
        || total > 9_007_199_254_740_991
        || input.checked_add(output)? > total
        || input + output == 0
    {
        return None;
    }
    Some(cadre_provider_core::Usage {
        model: model.to_owned(),
        input,
        output,
        cached,
        reasoning,
        total,
        used: last["totalTokens"]
            .as_u64()
            .filter(|n| *n > 0 && *n <= total)
            .unwrap_or(input + output),
        window: v["modelContextWindow"]
            .as_u64()
            .filter(|n| *n > 0 && *n <= 9_007_199_254_740_991),
    })
}

fn command_event(method: &str, params: &Value) -> Option<CommandEvent> {
    if method == "item/commandExecution/outputDelta" {
        return Some(CommandEvent::Delta {
            id: text(&params["itemId"]).ok()?.to_owned(),
            text: params["delta"].as_str()?.to_owned(),
        });
    }
    let item = &params["item"];
    if item["type"] != "commandExecution" {
        return None;
    }
    let id = text(&item["id"]).ok()?.to_owned();
    let input = item["command"]
        .as_str()
        .filter(|s| s.len() <= 65536)?
        .to_owned();
    match method {
        "item/started" => Some(CommandEvent::Start { id, input }),
        "item/completed" => Some(CommandEvent::Finish {
            id,
            input,
            output: item["aggregatedOutput"].as_str().map(str::to_owned),
            exit_code: item["exitCode"].as_i64(),
            status: match item["status"].as_str() {
                Some("completed") => "completed",
                Some("declined") => "cancelled",
                _ => "failed",
            },
        }),
        _ => None,
    }
}

fn activities(method: &str, item: &Value) -> Vec<Activity> {
    let Ok(id) = text(&item["id"]) else {
        return vec![];
    };
    let status = if method == "item/started" {
        "running"
    } else {
        match item["status"].as_str() {
            Some("completed") => "completed",
            Some("declined") => "cancelled",
            _ => "failed",
        }
    };
    match item["type"].as_str() {
        Some("mcpToolCall") => {
            let (Ok(server), Ok(tool)) = (text(&item["server"]), text(&item["tool"])) else {
                return vec![];
            };
            let output = if item["error"].is_null() {
                &item["result"]
            } else {
                &item["error"]
            };
            vec![Activity::Tool {
                id: id.to_owned(),
                name: Some(format!("mcp__{server}__{tool}")),
                app: [
                    &item["mcpAppUi"]["resourceUri"],
                    &item["mcpAppResourceUri"],
                    &item["appContext"]["resourceUri"],
                ]
                .into_iter()
                .find_map(Value::as_str)
                .filter(|uri| {
                    status == "completed"
                        && item["error"].is_null()
                        && uri.starts_with("ui://")
                        && uri.len() <= 4096
                        && tool.len() <= 256
                        && server.len() <= 256
                })
                .map(|uri| cadre_provider_core::McpApp {
                    server: server.to_owned(),
                    tool: tool.to_owned(),
                    uri: uri.to_owned(),
                }),
                input: item.get("arguments").cloned(),
                output: (!output.is_null()).then(|| output.clone()),
                status,
            }]
        }
        Some("fileChange") if method == "item/completed" => item["changes"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
            .filter_map(|(index, change)| {
                let path = |v: &Value| {
                    v.as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && s.len() <= 4096)
                        .map(str::to_owned)
                };
                let before = path(&change["path"])?;
                let moved = path(&change["kind"]["move_path"]);
                let operation = match change["kind"]["type"].as_str()? {
                    "add" => "create",
                    "delete" => "delete",
                    "update" if moved.is_some() => "move",
                    "update" => "edit",
                    _ => return None,
                };
                Some(Activity::File {
                    id: format!("{id}/{index}"),
                    path: moved.unwrap_or_else(|| before.clone()),
                    operation,
                    old_path: (operation == "move").then_some(before),
                    diff: change["diff"]
                        .as_str()
                        .filter(|s| s.len() <= 16 * 1024)
                        .map(str::to_owned),
                    status,
                })
            })
            .collect(),
        _ => vec![],
    }
}

#[test]
fn child_history_requires_direct_parent_and_matches_only_the_child_turn() {
    let thread = json!({"id":"child","parentThreadId":"root","turns":[
        {"items":[{"type":"agentMessage","id":"old","text":"inherited"}]},
        {"items":[{"type":"reasoning","id":"hidden"},{"type":"commandExecution","id":"cmd","status":"completed","command":"pwd","exitCode":0},{"type":"agentMessage","id":"answer","text":"done"}]}]});
    assert!(child_transcript(&thread, "other", "child").is_empty());
    assert!(child_transcript(&thread, "root", "sibling").is_empty());
    let parts = child_transcript(&thread, "root", "child");
    assert!(
        matches!(parts.as_slice(),[SubagentEntry::Command{exit_code: Some(0),..}, SubagentEntry::Message{text,..}] if text=="done")
    );
}
