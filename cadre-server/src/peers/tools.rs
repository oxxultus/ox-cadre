//! Top-level MCP tools share provider dispatch. The peer fence is checked again
//! in the write transaction, including when a thread changes during a request.
mod settlement;
use super::*;
use crate::{detail, provider};
use anyhow::bail;
use axum::http::HeaderMap;
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};

const MODES: [&str; 4] = [
    "approval-required",
    "auto-accept-edits",
    "auto",
    "full-access",
];
pub(crate) fn rank(mode: &str) -> Result<usize> {
    MODES
        .iter()
        .position(|&m| m == mode)
        .context("Unknown mode")
}

#[derive(Clone)]
pub(crate) struct Caller {
    turn: Option<(String, String, String)>,
    session: Uuid,
    peer: bool,
    limit: usize,
    plan: bool,
    pub link: Value,
    pub review: Option<Value>,
    pub delegated: Option<Value>,
}
impl Caller {
    pub(super) fn new(headers: &HeaderMap, session: Uuid, peer: bool, mode: &str) -> Result<Self> {
        let (limit, interaction) = match headers.get("t3-mode-limit") {
            Some(v) => v.to_str()?.split_once('/').context("Invalid mode limit")?,
            None => (if peer { "approval-required" } else { mode }, "default"),
        };
        ensure!(
            matches!(interaction, "default" | "plan"),
            "Invalid interaction mode"
        );
        let limit = rank(mode)?.min(rank(limit)?);
        let link = if peer {
            json!({"sessionId":session,"label":"T3 Code","access":mode})
        } else {
            Value::Null
        };
        Ok(Self {
            turn: None,
            session,
            peer,
            limit,
            plan: interaction == "plan",
            link,
            review: None,
            delegated: None,
        })
    }
    pub(crate) fn for_turn(session: Uuid, t: &Value, run: &str) -> Result<Self> {
        Ok(Self {
            session,
            peer: false,
            limit: rank(required(t, "runtimeMode")?)?,
            plan: t["interactionMode"] == "plan",
            turn: Some((
                required(t, "id")?.to_string(),
                run.to_string(),
                required(t, "projectId")?.into(),
            )),
            link: Value::Null,
            review: None,
            delegated: None,
        })
    }
    pub(crate) fn session(&self) -> Uuid {
        self.session
    }
    pub(crate) fn is_owner(&self) -> bool {
        !self.plan && self.limit + 1 == MODES.len()
    }
    pub fn validate(&self, app: &App, db: &Connection, id: &str, launch: bool) -> Result<()> {
        ensure!(app.auth.active_mcp(self.session), "Revoked MCP session");
        if let Some((parent, run, project)) = &self.turn {
            crate::turn::delegation::active(db, parent, run)?;
            let source = detail::thread(db, parent)?;
            ensure!(
                source["projectId"] == *project
                    && source["archivedAt"].is_null()
                    && handoff::writable(&source)
                    && source["guestShare"].is_null()
                    && source["lineage"]["relationshipToParent"] != "subagent"
                    && (source["linkOrigin"].is_null() || source["linkOrigin"]["adopted"] == true)
                    && rank(required(&source, "runtimeMode")?)? == self.limit
                    && (source["interactionMode"] == "plan") == self.plan,
                "Caller grant changed"
            );
        }
        if !launch {
            let t = detail::thread(db, id)?;
            if let Some((_, _, project)) = &self.turn
                && !self.is_owner()
            {
                ensure!(
                    t["projectId"] == *project
                        && t["guestShare"].is_null()
                        && (t["linkOrigin"].is_null() || t["linkOrigin"]["adopted"] == true),
                    "Target outside project"
                );
            }
            let link = &t["linkOrigin"];
            let own = self.peer
                && link["sessionId"] == self.session.to_string()
                && link["adopted"] != true;
            ensure!(
                t["archivedAt"].is_null()
                    && t["handoff"].get("state").is_none_or(|v| !matches!(
                        v.as_str(),
                        Some("departing" | "departed" | "pending")
                    ))
                    && (handoff::writable(&t) || own)
                    && (!self.peer || self.link["access"] == "full-access" || own)
                    && rank(required(&t, "runtimeMode")?)? <= self.limit
                    && (!self.plan || t["interactionMode"] == "plan"),
                "Thread outside caller grant"
            );
        }
        Ok(())
    }
}

fn request_id(session: Uuid, tool: &str, args: &Value) -> Result<String> {
    let key = match args.get("clientRequestId") {
        Some(_) => required(args, "clientRequestId")?.to_owned(),
        None => Uuid::new_v4().to_string(),
    };
    Ok(format!(
        "{:x}",
        Sha256::digest(format!("{session}:{tool}:{key}"))
    ))
}

pub(crate) async fn write(app: App, mut caller: Caller, name: &str, args: &Value) -> Result<Value> {
    let key = request_id(caller.session, name, args)?;
    let command = format!("mcp:{key}");
    ensure!(
        args.get("environmentId")
            .is_none_or(|v| v == &app.config["environment"]["environmentId"]),
        "Cannot forward"
    );
    if name == "t3_project_create" {
        ensure!(
            caller.limit == 3 && !caller.plan && app.auth.active_mcp(caller.session),
            "Environment write required"
        );
        return app.store.mutate_project(&json!({"type":"project.create","commandId":command,"projectId":format!("project:{key}"),
            "title":required(args,"title")?,"workspaceRoot":required(args,"workspaceRoot")?}));
    }
    if name == "t3_thread_interrupt" {
        let thread = required(args, "threadId")?;
        let mut state = {
            let db = app.store.connection()?;
            caller.validate(&app, &db, thread, false)?;
            status(&db, thread, args["runId"].as_str())?
        };
        if state["status"] == "idle" {
            state["status"] = json!("no_active_run");
        } else if !ended(&state) {
            provider::Launcher::Mcp(caller).submit(
                app,
                json!({"type":"run.interrupt","commandId":command,"threadId":thread,"runId":state["runId"]}),
                false,
            ).await?;
            state["status"] = json!("interrupt_requested");
        }
        return Ok(state);
    }
    let launch = name == "t3_thread_launch";
    let mid = format!("msg:{key}");
    let files = args
        .get("attachments")
        .cloned()
        .unwrap_or_else(|| json!([]));
    let idle = launch && args.get("message").is_none() && files == json!([]);
    let text = args["message"].as_str().unwrap_or_default();
    if caller.turn.is_some() {
        crate::assets::validate_turn_uploads(&app, caller.session, &files)?;
    }
    ensure!(
        (caller.turn.is_some()
            || args
                .get("attachments")
                .is_none_or(|v| v.as_array().is_some_and(Vec::is_empty)))
            && args.get("scratch").is_none(),
        "Unsupported launch"
    );
    let mut input = if launch {
        let project = required(args, "projectId")?;
        let projects = app.store.projects()?;
        let p = projects["projects"]
            .as_array()
            .and_then(|a| {
                a.iter()
                    .find(|p| p["id"] == project && p["archivedAt"].is_null())
            })
            .context("Missing project")?;
        let model = args
            .get("modelSelection")
            .unwrap_or(&p["defaultModelSelection"]);
        let requested = rank(args["runtimeMode"].as_str().unwrap_or(MODES[0]))?;
        if let Some((_, _, source)) = &caller.turn {
            ensure!(
                requested <= caller.limit && (caller.is_owner() || source == project),
                "Launch outside caller grant"
            );
        }
        let mode = requested.min(caller.limit);
        let strategy = args
            .get("workspaceStrategy")
            .cloned()
            .unwrap_or(json!({"type":"root"}));
        ensure!(
            strategy["type"] == "root"
                || (caller.limit == 3
                    && (strategy["type"] == "existing_worktree"
                        || !caller.plan && strategy["type"] == "worktree")),
            "Unsupported workspace"
        );
        if caller.peer
            && let Some(origin) = args.get("delegatedFrom")
        {
            for key in ["environmentId", "threadId", "title"] {
                ensure!(required(origin, key)?.len() <= 512, "Invalid delegation");
            }
            caller.delegated = Some(
                json!({"environmentId":origin["environmentId"],"threadId":origin["threadId"],"title":origin["title"]}),
            );
        }
        if let Some(url) = args.get("reviewPullRequest") {
            let url = url.as_str().context("Invalid review URL")?;
            let (repository, n) = crate::requests::review_target(url)?;
            caller.review = Some(
                json!({"host":"github.com","repository":repository,"number":n,"source":"agent","url":format!("https://github.com/{repository}/pull/{n}")}),
            );
        }
        json!({"commandId":command,"threadId":format!("thread:mcp:{key}"),"projectId":project,"title":required(args,"title")?,
            "modelSelection":model,"runtimeMode":MODES[mode],"interactionMode":if caller.plan{"plan"}else{args["interactionMode"].as_str().unwrap_or("default")},
            "workspaceStrategy":strategy,"initialMessage":{"messageId":mid,"text":text,"attachments":[]}})
    } else {
        ensure!(
            name == "t3_thread_send"
                && (matches!(args["mode"].as_str(), None | Some("queue" | "auto"))
                    || caller.turn.is_some()
                        && matches!(args["mode"].as_str(), Some("steer" | "restart"))),
            "Invalid send mode"
        );
        let mut input = json!({"type":"message.dispatch","commandId":command,"threadId":required(args,"threadId")?,"messageId":mid,
            "text":text,"createdBy":"user","creationSource":"web","attachments":[],"dispatchMode":{"type":"queue_after_active"}});
        if let Some(v) = args.get("freshContext") {
            input["freshContext"] = v.clone()
        }
        input
    };
    if idle {
        ensure!(args.get("outputSchema").is_none(), "No initial message");
        input.as_object_mut().unwrap().remove("initialMessage");
    } else if launch {
        input["initialMessage"]["attachments"] = files;
        if let Some(generate) = args.get("generateTitle") {
            input["generateTitle"] = generate.clone()
        }
    } else {
        input["attachments"] = files;
        if caller.turn.is_some() && args["mode"] != "queue" {
            input["dispatchMode"] = json!({"type":"start_immediately"});
            input["deliveryIntent"] = args.get("mode").cloned().unwrap_or(json!("auto"));
        }
    }
    if let Some(schema) = args.get("outputSchema") {
        let message = if launch {
            &mut input["initialMessage"]
        } else {
            &mut input
        };
        message["outputSchema"] = schema.clone();
    }
    let thread = required(&input, "threadId")?.to_owned();
    {
        let db = app.store.connection()?;
        caller.validate(&app, &db, &thread, launch)?;
    }
    provider::Launcher::Mcp(caller)
        .submit(app.clone(), input, launch)
        .await?;
    let db = app.store.connection()?;
    if idle {
        return Ok(json!({"threadId":thread,"projectId":args["projectId"],"status":"idle"}));
    }
    let (run,state):(String,String)=db.query_row("SELECT r.run_id,r.status FROM orchestration_v2_projection_messages m JOIN orchestration_v2_projection_runs r USING(thread_id,run_id) WHERE m.thread_id=?1 AND m.message_id=?2",params![thread,mid],|r|Ok((r.get(0)?,r.get(1)?)))?;
    let t = detail::thread(&db, &thread)?;
    Ok(if launch {
        json!({"threadId":thread,"projectId":t["projectId"],"modelSelection":t["modelSelection"],"runId":run,"status":state})
    } else {
        json!({"threadId":thread,"messageId":mid,"runId":run,"status":state,"delivery":if state=="queued"{"queued"}else{"started"}})
    })
}

fn status(db: &Connection, thread: &str, run: Option<&str>) -> Result<Value> {
    let result=db.query_row("SELECT run_id,status FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND (?2 IS NULL OR run_id=?2) ORDER BY ordinal DESC LIMIT 1",
        params![thread,run],|r|Ok(json!({"threadId":thread,"runId":r.get::<_,String>(0)?,"status":r.get::<_,String>(1)?}))).optional()?;
    if let Some(v) = result {
        return Ok(v);
    }
    ensure!(run.is_none(), "Unknown run");
    detail::thread(db, thread)?;
    Ok(json!({"threadId":thread,"runId":null,"status":"idle"}))
}
fn ended(state: &Value) -> bool {
    matches!(
        state["status"].as_str(),
        Some("idle" | "completed" | "failed" | "interrupted" | "cancelled" | "rolled_back")
    )
}

fn observe(app: &App, args: &Value, delegated: bool) -> Result<(Value, bool)> {
    let thread = required(args, "threadId")?;
    let run = args["runId"].as_str();
    let db = app.store.connection()?;
    let mut state = status(&db, thread, run)?;
    let mut done = ended(&state);
    if let Some(id) = state["runId"].as_str() {
        let (requested,output):(bool,Option<String>)=db.query_row(
            "SELECT json_type(payload_json,'$.outputSchema') IS 'object',json_extract(payload_json,'$.output')
            FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2",
            params![thread,id],|r|Ok((r.get(0)?,r.get(1)?)))?;
        if let Some(s) = output {
            state["output"] = serde_json::from_str::<Value>(&s)?["value"].take();
        } else if requested && args["untilOutput"] == true && state["status"] == "completed" {
            done = false;
        }
        if done && delegated {
            if let Some(report) = settlement::result(&db, thread, run)? {
                state["resultRun"] = report;
            } else {
                done = false;
            }
        }
    }
    Ok((state, done))
}

pub(crate) async fn wait(app: &App, args: &Value) -> Result<Value> {
    let delegated = args["untilDelegatedWorkSettled"] == true;
    let thread = required(args, "threadId")?;
    let deadline = tokio::time::Instant::now()
        + Duration::from_millis(args["timeoutMs"].as_u64().unwrap_or(30000).min(45000));
    let mut events = app.store.changes.as_ref().map(|tx| tx.subscribe());
    loop {
        let (mut result, done) = if delegated {
            let (owner, query) = (app.clone(), args.clone());
            tokio::task::spawn_blocking(move || observe(&owner, &query, true)).await??
        } else {
            observe(app, args, false)?
        };
        if done || events.is_none() || tokio::time::Instant::now() >= deadline {
            result["timedOut"] = json!(!done);
            return Ok(result);
        }
        let rx = events.as_mut().unwrap();
        loop {
            match tokio::time::timeout_at(deadline, rx.recv()).await {
                Ok(Ok(change))
                    if change.event.as_ref().is_some_and(|v| {
                        v["threadId"] == thread
                            && (v["type"] == "run.updated"
                                || delegated
                                    && matches!(
                                        v["type"].as_str(),
                                        Some(
                                            "subagent.updated"
                                                | "provider-thread.updated"
                                                | "message.updated"
                                                | "thread.updated"
                                        )
                                    ))
                    }) =>
                {
                    break;
                }
                Ok(Ok(_)) => continue,
                Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => bail!("Store closed"),
                _ => break,
            }
        }
    }
}
fn chunk(text: &str, offset: usize, limit: usize) -> Result<(&str, Option<usize>)> {
    let mut pos = 0;
    let mut start = None;
    for (i, c) in text.char_indices() {
        if pos == offset {
            start = Some(i)
        }
        if pos + c.len_utf16() > offset.saturating_add(limit) {
            return Ok((&text[start.context("Invalid offset")?..i], Some(pos)));
        }
        pos += c.len_utf16();
    }
    if offset == pos {
        return Ok(("", None));
    }
    Ok((&text[start.context("Invalid offset")?..], None))
}

pub(crate) fn list(app: &App, session: Uuid, args: &Value) -> Result<Value> {
    let db = app.store.connection()?;
    let db = db.unchecked_transaction()?;
    let project = args["projectId"].as_str();
    ensure!(
        !(args["allProjects"] == true && project.is_some()),
        "Select one project or all"
    );
    let by_request = args
        .get("clientRequestId")
        .map(|_| request_id(session, "t3_thread_launch", args).map(|k| format!("thread:mcp:{k}")))
        .transpose()?;
    let offset = args["cursor"].as_u64().unwrap_or(0);
    let limit = args["limit"].as_u64().unwrap_or(20).clamp(1, 100);
    let mut stmt=db.prepare("WITH selected AS (
        SELECT t.thread_id, t.updated_at, coalesce((SELECT status FROM orchestration_v2_projection_runs r WHERE r.thread_id=t.thread_id ORDER BY ordinal DESC LIMIT 1),'idle') AS last_status
        FROM orchestration_v2_projection_threads t
        WHERE t.deleted_at IS NULL AND (t.archived_at IS NOT NULL)=?1
        AND (?2 IS NULL OR t.project_id=?2) AND (?3 IS NULL OR t.thread_id=?3)
        AND (?4 IS NULL OR instr(lower(t.title),lower(?4))>0)
        AND (?5 OR json_extract(t.payload_json,'$.lineage.relationshipToParent') IS NOT 'subagent')
        AND (?6 IS NULL OR (json_extract(t.payload_json,'$.settledAt') IS NOT NULL)=?6)
        AND (?7 IS NULL OR (json_extract(t.payload_json,'$.snoozedAt') IS NOT NULL)=?7)
    ) SELECT thread_id FROM selected WHERE ?8 IS NULL OR last_status IN (SELECT value FROM json_each(?8))
        ORDER BY updated_at DESC,thread_id DESC")?;
    let ids = stmt.query_map(
        params![
            args["archived"] == true,
            project,
            by_request,
            args["titleContains"].as_str(),
            args["includeSubagents"] == true,
            args["settled"].as_bool(),
            args["snoozed"].as_bool(),
            args.get("statuses").map(Value::to_string)
        ],
        |r| r.get::<_, String>(0),
    )?;
    let mut threads = vec![];
    let mut total = 0;
    for row in ids {
        let id = row?;
        total += 1;
        if total <= offset || threads.len() as u64 >= limit {
            continue;
        }
        let latest = status(&db, &id, None)?;
        threads.push(summary(&db, &id, &latest)?);
    }
    let end = offset.saturating_add(threads.len() as u64);
    Ok(
        json!({"projectId":project,"currentThreadId":null,"threads":threads,"nextCursor":(end<total).then_some(end),"total":total}),
    )
}

fn summary(db: &Connection, thread: &str, latest: &Value) -> Result<Value> {
    let t = detail::thread(db, thread)?;
    let (run_count,item_count,pending,active):(i64,i64,i64,Option<String>)=db.query_row("SELECT
        (SELECT count(*) FROM orchestration_v2_projection_runs WHERE thread_id=?1),
        (SELECT count(*) FROM orchestration_v2_projection_turn_items WHERE thread_id=?1),
        (SELECT count(*) FROM orchestration_v2_projection_runtime_requests WHERE thread_id=?1 AND status='pending'),
        (SELECT run_id FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND status IN ('running','starting','waiting_for_approval','waiting_for_input') ORDER BY ordinal DESC LIMIT 1)",
        [thread],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
    let mut info = json!({"threadId":thread,"projectId":t["projectId"],"title":t["title"],"createdBy":t["createdBy"],"creationSource":t["creationSource"],
        "status":latest["status"],"latestRunId":latest["runId"],"activeRunId":active,"providerInstanceId":t["providerInstanceId"],
        "model":t["modelSelection"]["model"],"runtimeMode":t["runtimeMode"],"interactionMode":t["interactionMode"],
        "linkedPullRequest":t["linkedPullRequest"],"titleRegeneration":t["titleRegeneration"],"branch":t["branch"],"worktreePath":t["worktreePath"],
        "parentThreadId":t["lineage"]["parentThreadId"],"relationshipToParent":t["lineage"]["relationshipToParent"],
        "runCount":run_count,"itemCount":item_count,"pendingRequestCount":pending,"archived":!t["archivedAt"].is_null(),
        "settled":!t["settledAt"].is_null(),"settledAt":t["settledAt"],"snoozed":!t["snoozedAt"].is_null(),
        "snoozedUntil":t["snoozedUntil"],"createdAt":t["createdAt"],"updatedAt":t["updatedAt"]});
    if !handoff::writable(&t) {
        info["readOnly"] = json!(true);
    }

    for key in ["archivedAt", "group", "delegatedFrom"] {
        if !t[key].is_null() {
            info[key] = t[key].clone();
        }
    }
    Ok(info)
}
pub(crate) fn read(app: &App, args: &Value) -> Result<Value> {
    let db = app.store.connection()?;
    let db = db.unchecked_transaction()?;
    let thread = required(args, "threadId")?;
    let mut runs=db.prepare("SELECT payload_json FROM orchestration_v2_projection_runs WHERE thread_id=?1 ORDER BY ordinal DESC LIMIT ?2")?;
    let recent=runs.query_map(params![thread,args["runLimit"].as_u64().unwrap_or(10).clamp(1,50)],|r|r.get::<_,String>(0))?
        .map(|raw|->Result<_>{let r:Value=serde_json::from_str(&raw?)?;
            Ok(json!({"runId":r["id"],"ordinal":r["ordinal"],"providerInstanceId":r["providerInstanceId"],"model":r["modelSelection"]["model"],
                "status":r["status"],"requestedAt":r["requestedAt"],"startedAt":r["startedAt"],"completedAt":r["completedAt"]}))})
        .collect::<Result<Vec<_>>>()?;
    let latest = recent.first().cloned().unwrap_or(json!({"status":"idle"}));
    let info = summary(&db, thread, &latest)?;
    let after = args["afterPosition"].as_i64();
    let before = args["beforePosition"].as_i64();
    let item_id = args["itemId"].as_str();
    let forward = after.is_some();
    ensure!(!forward || before.is_none(), "Invalid cursor");
    let limit = args["limit"].as_u64().unwrap_or(20).clamp(1, 100) as usize;
    let max_chars = args["maxCharsPerItem"]
        .as_u64()
        .unwrap_or(4000)
        .clamp(2, 20000) as usize;
    let offset = args["textOffset"].as_u64().unwrap_or(0) as usize;
    ensure!(offset == 0 || item_id.is_some(), "Item required");
    let order = if forward { "ASC" } else { "DESC" };
    let filter = if args["view"] == "activity" || item_id.is_some() {
        ""
    } else {
        "AND type IN ('user_message','assistant_message')"
    };
    let mut stmt=db.prepare(&format!("SELECT payload_json FROM orchestration_v2_projection_turn_items WHERE thread_id=?1
         AND ordinal>?2 AND ordinal<?3 AND (?4 IS NULL OR turn_item_id=?4) {filter} ORDER BY ordinal {order} LIMIT ?5"))?;
    let mut rows = stmt.query(params![
        thread,
        after.unwrap_or(-1),
        before.unwrap_or(i64::MAX),
        item_id,
        limit + 1
    ])?;
    let mut items = Vec::new();
    let mut more = false;
    let mut bytes = 0;
    while let Some(row) = rows.next()? {
        if items.len() == limit || bytes > 650000 {
            more = true;
            break;
        }
        let v: Value = serde_json::from_str(row.get_ref(0)?.as_str()?)?;
        // Never expose raw provider commands or approval payloads.
        let (text, next) = if matches!(
            v["type"].as_str(),
            Some("user_message" | "assistant_message" | "error")
        ) && let Some(s) = v["text"].as_str()
        {
            let (part, next) = chunk(s, offset, max_chars)?;
            (Some(part), next)
        } else {
            (None, None)
        };
        let item = json!({"position":v["ordinal"],"visibility":"local","sourceThreadId":thread,"itemId":v["id"],"runId":v["runId"],"messageId":v["messageId"],
            "createdBy":v["createdBy"],"creationSource":v["creationSource"],"type":v["type"],"status":v["status"],"title":v["title"],
            "text":text,"textTruncated":next.is_some(),"nextTextOffset":next,"updatedAt":v["updatedAt"]});
        bytes += item.to_string().len();
        items.push(item);
    }
    if !forward {
        items.reverse()
    }
    Ok(json!({"thread":info,"recentRuns":recent,"items":items,
        "nextPosition":items.last().map(|v|&v["position"]),"hasMore":more&&forward,
        "earlierPosition":items.first().filter(|_|more&&!forward).map(|v|&v["position"])}))
}

pub(super) fn schemas(tools: &mut Vec<Value>, mode: &str) {
    let mut add = |name: &str, keys: &[&str], properties: Value| {
        tools.push(json!({"name":name,"inputSchema":{"type":"object","properties":properties,"required":keys}}))
    };
    let string = json!({"type":"string"});
    let number = json!({"type":"integer"});
    let boolean = json!({"type":"boolean"});
    add(
        "t3_project_read",
        &["projectId"],
        json!({"projectId":string}),
    );
    add(
        "t3_thread_list",
        &[],
        json!({"projectId":string,"allProjects":boolean,"cursor":number,"limit":number,"clientRequestId":string,
        "titleContains":string,"statuses":{"type":"array","items":string},"archived":boolean,"settled":boolean,"snoozed":boolean,"includeSubagents":boolean}),
    );
    add(
        "t3_thread_read",
        &["threadId"],
        json!({"threadId":string,"view":{"enum":["messages","activity"]},"limit":number,"runLimit":number,
        "itemId":string,"textOffset":number,"afterPosition":number,"beforePosition":number,"maxCharsPerItem":number}),
    );
    add(
        "t3_thread_wait",
        &["threadId"],
        json!({"threadId":string,"runId":string,"timeoutMs":number,"untilOutput":boolean,"untilDelegatedWorkSettled":boolean}),
    );
    if mode == "read-only" {
        return;
    }
    if mode == "full-access" {
        add(
            "t3_project_create",
            &["title", "workspaceRoot"],
            json!({"title":string,"workspaceRoot":string}),
        )
    }
    add(
        "t3_thread_launch",
        &["projectId", "title", "message"],
        json!({"projectId":string,"title":string,"message":string,"outputSchema":{"type":"object"},"modelSelection":{"type":"object"},
        "runtimeMode":string,"interactionMode":string,"clientRequestId":string,"workspaceStrategy":{"type":"object"}}),
    );
    add(
        "t3_thread_send",
        &["threadId", "message"],
        json!({"threadId":string,"message":string,"outputSchema":{"type":"object"},"mode":{"enum":["queue","auto"]},"clientRequestId":string}),
    );
    add(
        "t3_thread_interrupt",
        &["threadId"],
        json!({"threadId":string,"runId":string,"reason":string}),
    );
}
