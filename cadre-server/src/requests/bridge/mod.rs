//! The agent transport only accepts typed tools. It never passes caller-supplied RPC names.
mod forge;
pub(crate) fn review_target(url: &str) -> Result<(String, u64)> {
    forge::url_target(url, "pull")
}
mod project;
mod services;
mod threads;
use super::*;
use crate::{detail, peers};
use std::sync::{LazyLock, OnceLock};
use uuid::Uuid;

#[derive(Debug)]
pub(super) struct ToolError(&'static str);
impl std::fmt::Display for ToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for ToolError {}

struct Tool {
    spec: Value,
    validator: OnceLock<jsonschema::Validator>,
}
static CATALOG: LazyLock<Vec<Tool>> = LazyLock::new(|| {
    serde_json::from_str::<Vec<Value>>(include_str!("catalog.json"))
        .expect("MCP catalog")
        .into_iter()
        .map(|spec| Tool {
            spec,
            validator: OnceLock::new(),
        })
        .collect()
});
pub(super) fn schemas(items: &mut Vec<Value>) {
    items.extend(CATALOG.iter().map(|t| t.spec.clone()));
}
pub(super) fn contains(name: &str) -> bool {
    CATALOG.iter().any(|t| t.spec["name"] == name)
}
fn pick(v: &Value, keys: &[&str]) -> Value {
    Value::Object(
        keys.iter()
            .filter_map(|&k| v.get(k).map(|x| (k.into(), x.clone())))
            .collect(),
    )
}
fn id() -> String {
    Uuid::new_v4().to_string()
}
fn items(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
struct Scope<'a> {
    app: App,
    run: &'a Run,
    thread: Value,
    full: bool,
    orchestrator: bool,
}
impl Scope<'_> {
    fn project(&self) -> &str {
        self.thread["projectId"].as_str().unwrap_or_default()
    }
    fn project_id<'a>(&'a self, p: &'a Value) -> &'a str {
        p["projectId"].as_str().unwrap_or(self.project())
    }
    fn project_data(&self, id: &str) -> Result<Value> {
        ensure!(
            self.full || id == self.project(),
            "Project outside caller scope"
        );
        items(&self.app.store.projects()?["projects"])
            .iter()
            .find(|v| v["id"] == id && v["deletedAt"].is_null())
            .cloned()
            .context("Missing project")
    }
    fn target<'a>(&'a self, p: &'a Value) -> &'a str {
        p["threadId"].as_str().unwrap_or(&self.run.thread)
    }
    fn read(&self, id: &str) -> Result<Value> {
        let t = detail::thread(&*self.app.store.connection()?, id)?;
        if !self.full && id != self.run.thread {
            ensure!(
                self.orchestrator
                    && t["projectId"] == self.project()
                    && t["guestShare"].is_null()
                    && (t["linkOrigin"].is_null() || t["linkOrigin"]["adopted"] == true)
                    && peers::tools::rank(required(&t, "runtimeMode")?)?
                        <= peers::tools::rank(required(&self.thread, "runtimeMode")?)?,
                "Thread outside caller scope"
            );
        }
        Ok(t)
    }
    fn projection(&self, id: &str) -> Result<Value> {
        self.read(id)?;
        self.app
            .store
            .projection(&detail::Request::full(id.into()), false)
    }
    fn check(&self) -> Result<()> {
        let db = self.app.store.connection()?;
        turn::delegation::active(&db, &self.run.thread, &self.run.id)?;
        let t = detail::thread(&db, &self.run.thread)?;
        ensure!(
            t["runtimeMode"] == self.thread["runtimeMode"]
                && t["interactionMode"] == self.thread["interactionMode"]
                && t["projectId"] == self.thread["projectId"]
                && t["archivedAt"].is_null()
                && peers::handoff::writable(&t),
            "Grant changed"
        );
        Ok(())
    }
    fn admin(&self) -> Result<()> {
        ensure!(
            self.full,
            ToolError("This tool requires an active full-access thread outside plan mode.")
        );
        self.check()
    }
    async fn rpc(&self, name: &str, input: Value) -> Result<Value> {
        self.check()?;
        let access = if self.full {
            auth::available(&self.app)
        } else {
            Permissions::default()
        };
        crate::rpc::agent_service(&self.app, access, self.run.session, name, input)
            .await
            .map_err(|_| anyhow::anyhow!("Service refused {name}"))
    }
    async fn command(&self, kind: &str, thread: &str, mut input: Value) -> Result<Value> {
        self.admin()?;
        let t = self.read(thread)?;
        ensure!(peers::handoff::writable(&t), "Read-only thread");
        if !matches!(kind, "thread.fork" | "thread.merge_back") {
            input["threadId"] = json!(thread)
        }
        input["type"] = json!(kind);
        input["commandId"] = json!(id());
        self.rpc("orchestration.dispatchCommand", input).await
    }
}
pub(super) async fn call(app: App, run: &Run, name: &str, input: &Value) -> Result<Value> {
    let tool = CATALOG
        .iter()
        .find(|t| t.spec["name"] == name)
        .context("Unknown tool")?;
    let validator = tool.validator.get_or_init(|| {
        jsonschema::validator_for(&tool.spec["inputSchema"]).expect("valid bundled schema")
    });
    let mut args = if input.is_null() {
        json!({})
    } else {
        input.clone()
    };
    ensure!(
        validator.is_valid(&args),
        ToolError("Invalid arguments. Check the tool input schema.")
    );
    args.as_object_mut().context("Arguments")?.retain(|k, v| {
        !v.is_null()
            || matches!(
                k.as_str(),
                "server"
                    | "defaultModelSelection"
                    | "projectIcon"
                    | "faviconPath"
                    | "defaultThreadEnvMode"
                    | "beforeRunId"
                    | "value"
            )
    });
    let thread = detail::thread(&*app.store.connection()?, &run.thread)?;
    let orchestrator = thread["interactionMode"] != "plan"
        && thread["lineage"]["relationshipToParent"] != "subagent"
        && app.store.can_edit()
        && thread["guestShare"].is_null()
        && (thread["linkOrigin"].is_null() || thread["linkOrigin"]["adopted"] == true);
    let s = Scope {
        app,
        run,
        full: orchestrator && thread["runtimeMode"] == "full-access",
        orchestrator,
        thread,
    };
    s.check()?;
    s.app.auth.register_turn(run.session, &run.lease);
    if name != "t3_environment_unlink"
        && name != "t3_thread_handoff"
        && let Some(env) = args["environmentId"].as_str()
        && s.app.config["environment"]["environmentId"] != env
    {
        s.admin()?;
        ensure!(
            matches!(
                name,
                "t3_project_create"
                    | "t3_project_list"
                    | "t3_project_read"
                    | "t3_thread_interrupt"
                    | "t3_thread_launch"
                    | "t3_thread_list"
                    | "t3_thread_read"
                    | "t3_thread_send"
                    | "t3_thread_wait"
            ),
            "Tool unavailable on peer"
        );
        let env = env.to_owned();
        let mut peer = s.app.peers.linked_peer(&env).await?;
        args.as_object_mut().unwrap().remove("environmentId");
        let notify = name == "t3_thread_launch" && args["notifyOnCompletion"] == true;
        let result = peer.call(&s.app, name, args).await?;
        if notify {
            threads::notify(&s, &result, Some(env.clone()));
        }
        return Ok(threads::linked(name, &env, result));
    }
    let result = match name {
        "cadre_mini_app" => {
            ensure!(
                s.orchestrator && s.thread["agentProfile"].is_object(),
                ToolError("Open an agent chat to manage mini apps.")
            );
            let server = s.app.clone();
            let thread = s.run.thread.clone();
            let turn = s.run.id.clone();
            tokio::task::spawn_blocking(move || {
                crate::workflows::agent_action(&server, &thread, &turn, &args)
            })
            .await?
        }
        "cadre_workflow" => {
            s.admin()?;
            ensure!(
                s.thread["lineage"]["workflowStep"] != true && s.thread["workflowRun"].is_null(),
                ToolError("A workflow step cannot manage workflows.")
            );
            let (server, project, model) = (
                s.app.clone(),
                s.project().to_string(),
                s.thread["modelSelection"].clone(),
            );
            tokio::task::spawn_blocking(move || {
                crate::workflows::for_chat(&server, &project, &model, &args)
            })
            .await?
        }
        "tool_search" => {
            let query = required(&args, "query")?.to_lowercase();
            let list = super::mcp::tools(&s.app);
            let found: Vec<_> = items(&list["tools"])
                .iter()
                .filter(|v| {
                    let text = format!("{} {}", v["name"], v["description"]).to_lowercase();
                    query.split_whitespace().all(|term| text.contains(term))
                })
                .take(20)
                .collect();
            Ok(json!({"tools":found}))
        }
        "send_to_user" => Ok(
            json!({"sentMessage":required(&args,"message")?,"message":"Shown to the user. Don't repeat it."}),
        ),
        "t3_thread_handoff" | "t3_environment_links" | "t3_environment_unlink" => {
            project::call(&s, name, &args).await
        }
        n if n.starts_with("t3_project_") || n.starts_with("t3_worktree_") => {
            project::call(&s, name, &args).await
        }
        n if n.contains("pull_request") || n.contains("issue") || n.starts_with("ci_") => {
            forge::call(&s, name, &args).await
        }
        n if n.starts_with("t3_thread_")
            || matches!(
                n,
                "create_threads"
                    | "t3_queue"
                    | "t3_pending_request"
                    | "t3_workflow_stop"
                    | "t3_background_wait"
            ) =>
        {
            threads::call(&s, name, &args).await
        }
        _ => services::call(&s, name, &args).await,
    }?;
    let env = s.app.config["environment"]["environmentId"]
        .as_str()
        .unwrap_or("local");
    Ok(threads::linked(name, env, result))
}

pub(super) enum Deferred {
    Settle,
    Worktree(Value),
}
fn defer(s: &Scope<'_>, action: Deferred) -> Result<Value> {
    s.admin()?;
    let mut pending = s
        .app
        .requests
        .as_ref()
        .context("Disabled")?
        .1
        .lock()
        .unwrap();
    ensure!(
        !pending.contains_key(&s.run.id),
        "Turn has a pending action"
    );
    pending.insert(s.run.id.clone(), action);
    Ok(json!({"threadId":s.run.thread,"status":"scheduled_after_turn"}))
}

pub(crate) async fn after(app: &App, job: &turn::Job) {
    let Some(action) = app
        .requests
        .as_ref()
        .and_then(|r| r.1.lock().ok()?.remove(&job.run))
    else {
        return;
    };
    if let Err(e) = finish(app, job, action).await {
        eprintln!("Cadre could not apply the pending thread operation: {e}");
    }
}
async fn finish(app: &App, job: &turn::Job, action: Deferred) -> Result<()> {
    let t = {
        let db = app.store.connection()?;
        let t = detail::thread(&db, &job.thread)?;
        ensure!(
            peers::handoff::writable(&t)
                && t["archivedAt"].is_null()
                && t["runtimeMode"] == "full-access"
                && t["interactionMode"] != "plan",
            "Grant changed"
        );
        ensure!(db.query_row("SELECT run_id=?2 AND status='completed' FROM orchestration_v2_projection_runs WHERE thread_id=?1 ORDER BY ordinal DESC LIMIT 1",params![job.thread,job.run],|r|r.get::<_,bool>(0))?,"Turn changed");
        crate::command::ensure_idle(&db, &job.thread)?;
        t
    };
    match action {
        Deferred::Settle => {
            crate::provider::dispatch(
                app.clone(),
                json!({"type":"thread.settle","threadId":job.thread,"expectedLatestRunId":job.run,"commandId":id()}),
                false,
            )?;
        }
        Deferred::Worktree(p) => project::move_workspace(app, job, &t, &p).await?,
    }
    Ok(())
}

#[test]
fn chat_tool_contracts() {
    let mut tools = std::collections::HashMap::new();
    for tool in CATALOG.iter() {
        let name = tool.spec["name"].as_str().unwrap();
        let schema = jsonschema::validator_for(&tool.spec["inputSchema"]).unwrap();
        assert!(
            tools.insert(name, schema).is_none(),
            "duplicate tool {name}"
        );
    }
    assert!(tools["cadre_workflow"].is_valid(&json!({"action":"save","name":"review","title":"Review","steps":[{"id":"a","name":"Review","kind":"agent","prompt":"review changes"}]})));
    assert!(!tools["cadre_workflow"].is_valid(&json!({"action":"answer","choice":"yes"})));
    assert!(tools["t3_mcp_server_update"].is_valid(&json!({"name":"test","server":null})));
    assert!(!tools["pull_request_merge"].is_valid(&json!({"number":42})));
    assert!(!tools["t3_thread_organize"].is_valid(&json!({"action":"drop"})));
    let reply = threads::linked(
        "t3_thread_read",
        "env.1",
        json!({"thread":{"threadId":"thread:delegated/mcp%3A1."}}),
    );
    assert_eq!(
        reply["thread"]["link"],
        "<cadre://threads/env%2E1/thread%3Adelegated%2Fmcp%253A1%2E>"
    );
}
