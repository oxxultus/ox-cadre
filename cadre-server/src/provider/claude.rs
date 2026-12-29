//! One Claude stream-json query owns its tasks and their stop acknowledgements.
use super::*;
use crate::auth;
use cadre_provider_core::{Model, Process, Subagent};
use tokio::sync::mpsc;
use uuid::Uuid;

pub(super) struct StopRequest {
    task: String,
    reply: oneshot::Sender<bool>,
}
#[derive(PartialEq, Eq)]
pub(super) enum Account {
    Startup,
    Isolated,
    Local,
}

pub(super) struct Claude {
    program: PathBuf,
    home: PathBuf,
    session: String,
    environment: std::collections::BTreeMap<String, String>,
    account: Account,
    pub(super) models: Vec<Model>,
    pub(super) commands: Option<Vec<Value>>,
    pub(super) reasoning: HashMap<String, Value>,
    selected: String,
    pub(super) planning: bool,
    pub(super) suggestions: bool,
    suggestion: Option<String>,
    pub(super) disabled_skills: Vec<String>,
    io: Option<Process>,
    stops: Option<mpsc::Receiver<StopRequest>>,
    pub(super) steering: Option<mpsc::Receiver<cadre_provider_core::SteerInput>>,
}

pub(super) struct Registration(Arc<Provider>, String);
impl Drop for Registration {
    fn drop(&mut self) {
        if let Ok(mut pool) = self.0.pool.lock() {
            pool.workflow_stops.remove(&self.1);
        }
    }
}
impl Claude {
    pub(super) fn new(
        program: &Path,
        home: PathBuf,
        environment: std::collections::BTreeMap<String, String>,
        account: Account,
    ) -> Self {
        Self {
            program: program.to_owned(),
            home,
            session: String::new(),
            environment,
            account,
            models: Vec::new(),
            commands: None,
            reasoning: HashMap::new(),
            selected: String::new(),
            planning: false,
            suggestions: false,
            suggestion: None,
            disabled_skills: vec![],
            io: None,
            stops: None,
            steering: None,
        }
    }
    pub(super) fn register(&mut self, app: &App, job: &Job) -> Result<Registration> {
        let agent = find(app, &job.instance).context("Unknown Claude provider")?;
        let (tx, rx) = mpsc::channel(8);
        agent.lock()?.workflow_stops.insert(job.run.clone(), tx);
        self.stops = Some(rx);
        Ok(Registration(agent, job.run.clone()))
    }
    pub(super) fn id(&self) -> &str {
        &self.session
    }
    pub(super) fn cancel(&mut self) {
        self.io = None;
    }
    pub(super) async fn open_text(&mut self, cwd: &Path, model: &str) -> Result<()> {
        self.stops = Some(mpsc::channel(1).1);
        self.open_with_tools(cwd, model, None, &[], false).await
    }
    pub(super) async fn open(
        &mut self,
        cwd: &Path,
        model: &str,
        prior: Option<&str>,
        servers: &[Value],
    ) -> Result<()> {
        self.open_with_tools(cwd, model, prior, servers, true).await
    }
    async fn open_with_tools(
        &mut self,
        cwd: &Path,
        model: &str,
        prior: Option<&str>,
        servers: &[Value],
        tools: bool,
    ) -> Result<()> {
        let mut config = None;
        if !servers.is_empty() {
            let mut entries = json!({});
            for server in servers {
                let name = required(server, "name")?;
                let http = server["type"] == "http";
                let mut spec = if http {
                    json!({"type":"http","url":server["url"]})
                } else {
                    json!({"type":"stdio","command":server["command"],"args":server["args"]})
                };
                let key = if http { "headers" } else { "env" };
                for field in server[key].as_array().into_iter().flatten() {
                    spec[key][required(field, "name")?] = field["value"].clone();
                }
                entries[name] = spec;
            }
            let mut file = crate::settings::private_file(&self.home, ".json")?;
            serde_json::to_writer(&mut file, &json!({"mcpServers":entries}))?;
            config = Some(file);
        }
        let id = prior
            .map(Uuid::parse_str)
            .transpose()?
            .unwrap_or_else(Uuid::new_v4);
        self.session = id.to_string();
        let mut cmd = Process::command(
            &self.program,
            cwd,
            (self.account != Account::Local).then_some(&self.home),
        )?;
        // A settings-selected executable must never receive the startup account's credential.
        if self.account == Account::Startup {
            let token = std::env::var_os("CLAUDE_CODE_OAUTH_TOKEN")
                .context("Claude account unavailable")?;
            cmd.env("CLAUDE_CODE_OAUTH_TOKEN", token);
        }
        if self.account != Account::Local {
            cmd.env("CLAUDE_CONFIG_DIR", &self.home);
        }
        cmd.envs(&self.environment).args([
            "--print",
            "--verbose",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--strict-mcp-config",
            "--setting-sources",
            "",
            "--permission-prompt-tool",
            "stdio",
            "--permission-mode",
            if self.planning { "plan" } else { "default" },
            if prior.is_some() {
                "--resume"
            } else {
                "--session-id"
            },
            &self.session,
        ]);
        for skill in &self.disabled_skills {
            ensure!(
                skill
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b)),
                "Invalid skill name"
            );
            cmd.arg("--disallowedTools").arg(format!("Skill({skill})"));
        }
        if tools {
            cmd.arg("--replay-user-messages");
        } else {
            if self.account == Account::Local {
                cmd.env("CLAUDE_CODE_SAFE_MODE", "1");
            }
            cmd.args(["--tools", "", "--no-session-persistence"]);
        }
        // Keep the per-turn bearer out of argv and remove its file after initialization.
        if let Some(file) = config.as_ref() {
            cmd.arg("--mcp-config").arg(file.path());
        }
        if model != "default" {
            cmd.args(["--model", model]);
        }
        self.io = Some(Process::spawn(cmd)?);
        let init = self
            .control(json!({"subtype":"initialize","perTaskStopAffordance":true,
                "promptSuggestions":self.suggestions && !self.planning}))
            .await?;
        self.commands = init["commands"].as_array().cloned();
        self.selected = model.to_owned();
        let mut seen = std::collections::HashSet::new();
        for row in init["models"].as_array().into_iter().flatten().take(512) {
            let Some(id) = row["value"].as_str().map(str::trim).filter(|s| {
                !s.is_empty()
                    && s.len() <= 512
                    && !s.starts_with('-')
                    && !s.chars().any(char::is_control)
                    && seen.insert(*s)
            }) else {
                continue;
            };
            let name = row["displayName"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control))
                .unwrap_or(id);
            self.models.push(Model {
                id: id.to_owned(),
                name: name.to_owned(),
                selected: id == "default",
            });
            if row["supportsEffort"] == true {
                let mut options = vec![json!({"id":"default","label":"Default","isDefault":true})];
                for level in row["supportedEffortLevels"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                {
                    if matches!(level, "low" | "medium" | "high" | "xhigh" | "max")
                        && !options.iter().any(|v| v["id"] == level)
                    {
                        options.push(json!({"id":level,"label":level,"isDefault":false}));
                    }
                }
                if options.len() > 1 {
                    self.reasoning.insert(id.to_owned(),json!({"id":"effort","type":"select","label":"Reasoning","role":"reasoning","currentValue":"default","options":options}));
                }
            }
        }
        Ok(())
    }

    async fn control(&mut self, request: Value) -> Result<Value> {
        let proc = self.io.as_mut().context("Claude is not running")?;
        let id = Uuid::new_v4().to_string();
        timeout(Duration::from_secs(15), async {
            proc.send(json!({"type":"control_request","request_id":id,"request":request}))
                .await?;
            loop {
                let mut f = proc.read(4 * 1024 * 1024).await?;
                if f["type"] == "control_response" && f["response"]["request_id"] == id {
                    ensure!(
                        f["response"]["subtype"] == "success",
                        "Claude control request rejected"
                    );
                    return Ok(f["response"]["response"].take());
                }
                ensure!(
                    f["type"] != "control_request" && f["type"] != "result",
                    "Claude startup failed"
                );
            }
        })
        .await?
    }

    pub(super) async fn select_reasoning(&mut self, key: &str, value: &str) -> Result<()> {
        ensure!(
            key == "effort"
                && self
                    .reasoning
                    .get(&self.selected)
                    .and_then(|d| d["options"].as_array())
                    .is_some_and(|options| options.iter().any(|o| o["id"] == value)),
            "Unknown Claude effort"
        );
        if value != "default" {
            self.control(json!({"subtype":"apply_flag_settings","settings":{"effortLevel":value}}))
                .await?;
        }
        Ok(())
    }

    pub(super) async fn prompt_suggestion(&mut self) -> Result<String> {
        if let Some(text) = self.suggestion.take() {
            return Ok(text);
        }
        let proc = self.io.as_mut().context("No running Claude session")?;
        loop {
            let frame = proc.read(8 * 1024 * 1024).await?;
            if let Some(session) = frame["session_id"].as_str() {
                ensure!(session == self.session, "Wrong Claude session");
            }
            match frame["type"].as_str() {
                Some("prompt_suggestion") => {
                    return Ok(frame["suggestion"].as_str().unwrap_or_default().to_owned());
                }
                Some("system" | "rate_limit_event" | "command_lifecycle") => continue,
                _ => anyhow::bail!("Unexpected Claude event after result"),
            }
        }
    }

    fn steering_blocks(mut blocks: Vec<Value>) -> Result<Vec<Value>> {
        // The CLI echoes this input on stdout. Keep the full replay below the frame limit.
        let mut bytes = 0;
        for block in &mut blocks {
            if block["type"] == "image" {
                let data = block["data"].take();
                bytes += data.as_str().context("Missing image data")?.len();
                ensure!(bytes <= 6 * 1024 * 1024, "Claude steering images too large");
                *block = json!({"type":"image","source":{"type":"base64",
                    "media_type":block["mimeType"],"data":data}});
            }
        }
        Ok(blocks)
    }

    pub(super) async fn prompt(
        &mut self,
        blocks: Vec<Value>,
        out: mpsc::Sender<PromptEvent>,
    ) -> Result<End> {
        let proc = self.io.as_mut().context("No running Claude session")?;
        self.suggestion = None;
        let stops = self.stops.as_mut().context("No Claude controls")?;
        proc.send(json!({"type":"user","message":{"role":"user","content":blocks},"parent_tool_use_id":null,"session_id":self.session})).await?;
        let mut tasks = std::collections::HashSet::<String>::new();
        let mut pending = HashMap::<String, StopRequest>::new();
        let mut replied = false;
        let mut result = None;
        let mut steering = self.steering.take();
        let mut redirect: Option<(String, String)> = None;
        let mut replay_deadline = None;
        loop {
            if tasks.is_empty()
                && pending.is_empty()
                && redirect.is_none()
                && let Some(end) = result
            {
                return Ok(end);
            }
            let f = tokio::select! {
                biased;
                _=async { tokio::time::sleep_until(replay_deadline.unwrap()).await }, if replay_deadline.is_some() => {
                    anyhow::bail!("Missing Claude steering acknowledgement");
                }
                frame=proc.read(8*1024*1024)=>frame?,
                input=async { steering.as_mut().unwrap().recv().await },
                    if steering.is_some() && redirect.is_none() && result.is_none() => {
                    let Some((queued, content)) = input else { steering = None; continue };
                    let Ok(blocks) = content.and_then(Self::steering_blocks) else {
                        out.send(PromptEvent::Steered {queued, accepted:false}).await?;
                        continue;
                    };
                    let uuid = Uuid::new_v4().to_string();
                    proc.send(json!({"type":"user","uuid":uuid,"session_id":self.session,
                        "message":{"role":"user","content":blocks},"parent_tool_use_id":null})).await?;
                    redirect = Some((queued, uuid));
                    continue;
                }
                _=async {
                    if let Some(request)=pending.values_mut().next(){request.reply.closed().await;}
                },if !pending.is_empty()&&tasks.is_empty()&&result.is_some()=>{
                    pending.retain(|_,r|!r.reply.is_closed());
                    continue
                }
                Some(stop)=stops.recv()=>{
                    pending.retain(|_,s|!s.reply.is_closed());
                    if !tasks.contains(&stop.task)||pending.values().any(|p|p.task==stop.task){
                        let _=stop.reply.send(false);continue;
                    }
                    let id=Uuid::new_v4().to_string();
                    proc.send(json!({"type":"control_request","request_id":id,"request":{"subtype":"stop_task","task_id":stop.task}})).await?;
                    pending.insert(id,stop);
                    continue
                }
            };
            if let Some(session) = f["session_id"].as_str() {
                ensure!(session == self.session, "Wrong Claude session");
            }
            match f["type"].as_str() {
                Some("user")
                    if f["isReplay"] == true
                        && f["session_id"] == self.session
                        && redirect
                            .as_ref()
                            .is_some_and(|(_, uuid)| f["uuid"] == *uuid) =>
                {
                    let (queued, _) = redirect.take().unwrap();
                    out.send(PromptEvent::Steered {
                        queued,
                        accepted: true,
                    })
                    .await?;
                    self.suggestion = None;
                    replied = false;
                    result = None;
                    replay_deadline = None;
                }
                Some("prompt_suggestion") if result.is_some() => {
                    self.suggestion = f["suggestion"].as_str().map(str::to_owned);
                }
                Some("control_response") => {
                    let r = &f["response"];
                    if let Some(request) =
                        r["request_id"].as_str().and_then(|id| pending.remove(id))
                    {
                        let _ = request.reply.send(r["subtype"] == "success");
                    }
                }
                Some("control_request") => {
                    let req = &f["request"];
                    let tool = req["tool_name"].as_str().unwrap_or_default();
                    let prompt = format!("{tool}\n{}", req["input"]);
                    if self.planning && req["subtype"] == "can_use_tool" && tool == "ExitPlanMode" {
                        if let Some(plan) = req["input"]["plan"]
                            .as_str()
                            .map(str::trim)
                            .filter(|v| !v.is_empty() && v.len() <= 131072)
                        {
                            out.send(PromptEvent::Plan(cadre_provider_core::Plan::Proposal(
                                plan.into(),
                            )))
                            .await?;
                        }
                        proc.send(json!({"type":"control_response","response":{"subtype":"success","request_id":f["request_id"],"response":{"behavior":"deny","message":"Stay in plan mode. Wait for explicit approval in Cadre."}}})).await?;
                        continue;
                    }
                    let allow = if (!self.planning
                        || matches!(
                            tool,
                            "Read" | "Glob" | "Grep" | "WebSearch" | "WebFetch" | "AskUserQuestion"
                        ))
                        && req["subtype"] == "can_use_tool"
                        && !tool.is_empty()
                        && prompt.len() <= 32768
                        && req["input"].is_object()
                    {
                        let (tx, rx) = oneshot::channel();
                        out.send(PromptEvent::Request(
                            PromptRequest::Approval {
                                kind: "permission",
                                prompt,
                                options: Default::default(),
                            },
                            tx,
                        ))
                        .await?;
                        matches!(rx.await, Ok(Decision::Accept))
                    } else {
                        false
                    };
                    let response = if allow {
                        json!({"behavior":"allow","updatedInput":req["input"]})
                    } else {
                        json!({"behavior":"deny","message":"Permission denied."})
                    };
                    proc.send(json!({"type":"control_response","response":{"subtype":"success","request_id":f["request_id"],"response":response}})).await?;
                }
                Some("system")
                    if matches!(
                        f["subtype"].as_str(),
                        Some("task_started" | "task_notification")
                    ) =>
                {
                    let task = required(&f, "task_id")?;
                    ensure!(task.len() <= 512, "Invalid task id");
                    let status = if f["subtype"] == "task_started" {
                        if !matches!(
                            f["task_type"].as_str(),
                            Some("local_workflow" | "local_agent" | "remote_agent")
                        ) || !tasks.insert(task.into())
                        {
                            continue;
                        }
                        "running"
                    } else {
                        if !tasks.remove(task) {
                            continue;
                        }
                        match f["status"].as_str() {
                            Some("completed") => "completed",
                            Some("stopped" | "cancelled") => "cancelled",
                            _ => "failed",
                        }
                    };
                    let info = |key: &str| {
                        f[key]
                            .as_str()
                            .filter(|s| !s.trim().is_empty())
                            .map(str::to_owned)
                    };
                    let child = Subagent {
                        transcript: Vec::new(),
                        native_id: task.into(),
                        workflow: f["task_type"] == "local_workflow",
                        status,
                        prompt: info("prompt"),
                        title: info("workflow_name").or_else(|| info("description")),
                        model: None,
                        result: info("summary"),
                    };
                    out.send(PromptEvent::Subagent(child)).await?;
                }
                Some("assistant") if f["parent_tool_use_id"].is_null() => {
                    for block in f["message"]["content"].as_array().into_iter().flatten() {
                        if block["type"] == "text"
                            && let Some(text) = block["text"].as_str()
                            && !text.is_empty()
                        {
                            replied = true;
                            out.send(PromptEvent::Text(text.into())).await?;
                        }
                    }
                }
                Some("result") => {
                    ensure!(
                        f["subtype"] == "success" && f["is_error"] != true,
                        "Claude turn failed"
                    );
                    if !replied
                        && let Some(text) = f["result"].as_str()
                        && !text.is_empty()
                    {
                        out.send(PromptEvent::Text(text.into())).await?;
                        replied = true;
                    }
                    // If a tool is running, the replay can arrive in the same query.
                    // Otherwise the first result precedes the replay and a second result.
                    if redirect.is_some() {
                        replay_deadline = Some(Instant::now() + Duration::from_secs(120));
                    }
                    result = Some(End::Complete);
                }
                _ => {}
            }
        }
    }
}

pub(super) fn stop_subagent(app: &App, input: &Value) -> Result<Value> {
    crate::command::allow_only(input, &["runId", "subagentId"])?;
    let id = required(input, "threadId")?;
    let run = required(input, "runId")?;
    let child = required(input, "subagentId")?;
    let agent = thread_provider(app, id)?.context("Unknown provider")?;
    let pool = agent.lock()?;
    let mut outgoing = None;
    let seq=app.store.commit_thread(id,Some(input),|db,now|{
        let thread=detail::thread(db,id)?;
        ensure!(crate::peers::handoff::writable(&thread) && thread["providerInstanceId"]==agent.instance,"Invalid owner");
        let raw:String=db.query_row("SELECT payload_json FROM orchestration_v2_projection_subagents
           WHERE thread_id=?1 AND run_id=?2 AND subagent_id=?3 AND origin='provider_native'",
           [id,run,child],|r|r.get(0))?;
        let mut task:Value=serde_json::from_str(&raw)?;
        ensure!(task["driver"]=="claudeAgent" && task["providerInstanceId"]==agent.instance
            && task["nativeTaskRef"]["strength"]=="strong","Unsupported native subagent");
        if matches!(task["status"].as_str(),Some("running"|"waiting"|"pending")) {
            let native=required(&task["nativeTaskRef"],"nativeId")?.to_string();
            let permit=pool.workflow_stops.get(run).context("No owning turn")?.clone().try_reserve_owned()?;
            outgoing=Some((permit,native));
            task["updatedAt"]=json!(now);
            db.execute("UPDATE orchestration_v2_projection_subagents SET updated_at=?2,payload_json=?3 WHERE subagent_id=?1",
                rusqlite::params![child,now,task.to_string()])?;
        }
        Ok(vec![crate::command::Event::new("subagent.updated",task,Some(run))])
    })?;
    if let Some((permit, task)) = outgoing {
        let (reply, _) = oneshot::channel();
        permit.send(StopRequest { task, reply });
    }
    Ok(json!({"sequence":seq}))
}

pub async fn stop(
    app: &App,
    access: auth::Permissions,
    input: &Value,
) -> Result<crate::rpc::ServiceReply, Value> {
    if !access.editable {
        return Err(
            json!({"_tag":"EnvironmentAuthorizationError","message":"Requires orchestration access.","requiredScope":"orchestration:operate"}),
        );
    }
    let error = |reason: &str| json!({"_tag":"OrchestrationV2StopWorkflowError","threadId":input["threadId"],"subagentId":input["subagentId"],"reason":reason});
    let lookup = || -> Result<Option<Value>> {
        use rusqlite::OptionalExtension;
        let db = app.store.connection()?;
        let thread = required(input, "threadId")?;
        ensure!(
            detail::thread(&db, thread)?["deletedAt"].is_null(),
            "Deleted thread"
        );
        let row: Option<String> = db
            .query_row(
                "SELECT payload_json FROM orchestration_v2_projection_subagents
            WHERE thread_id=?1 AND subagent_id=?2 AND status='running'",
                [thread, required(input, "subagentId")?],
                |r| r.get(0),
            )
            .optional()?;
        Ok(row.map(|r| serde_json::from_str(&r)).transpose()?)
    };
    let task = lookup()
        .map_err(|_| error("unavailable"))?
        .filter(|t| t["workflow"].is_object())
        .ok_or_else(|| error("not-running"))?;
    if task["origin"] != "provider_native" || task["driver"] != "claudeAgent" {
        return Err(error("unsupported"));
    }
    let channel = || -> Option<_> {
        let p = find(app, task["providerInstanceId"].as_str()?)?;
        let pool = p.lock().ok()?;
        pool.workflow_stops.get(task["runId"].as_str()?).cloned()
    };
    let tx = channel().ok_or_else(|| error("unavailable"))?;
    let task = required(&task["nativeTaskRef"], "nativeId")
        .map_err(|_| error("unavailable"))?
        .to_owned();
    let (reply, rx) = oneshot::channel();
    tx.try_send(StopRequest { task, reply })
        .map_err(|_| error("stop-failed"))?;
    if matches!(timeout(Duration::from_secs(15), rx).await, Ok(Ok(true))) {
        Ok((Value::Null, None))
    } else {
        Err(error("stop-failed"))
    }
}
