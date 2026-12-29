use super::*;

fn capabilities(driver: &str) -> Value {
    let codex = driver == "codex";
    let claude = driver == "claudeAgent";
    json!({
        "sessions":{"supportsMultipleProviderThreadsPerSession":false,"supportsModelSwitchInSession":!claude,
            "supportsProviderSwitchingViaHandoff":true,"supportsRuntimeModeSwitchInSession":false,"pendingRequestsSurviveRestart":false},
        "threads":{"canCreateEmptyThread":true,"canReadThreadSnapshot":false,"canRollbackThread":false,
            "canForkThread":true,"canForkFromTurn":true,"canForkFromSubagentThread":false,"exposesNativeThreadId":true},
        "turns":{"exposesNativeTurnId":false,"emitsTurnStarted":true,"emitsTurnCompleted":true,"supportsInterrupt":true,
            "supportsSteeringByInterruptRestart":false,"supportsQueuedMessages":true,
            "terminalStatusQuality":"strong"},
        "streaming":{"streamsAssistantText":true,"streamsReasoning":!claude,"streamsToolOutput":!claude,
            "streamsPlanText":codex,"emitsMessageCompleted":true},
        "tools":{"exposesToolItemIds":!claude,"emitsToolStarted":!claude,"emitsToolCompleted":!claude,"emitsToolOutput":!claude,
            "supportsMcpTools":true,"supportsDynamicToolCallbacks":codex},
        "approvals":{"supportsCommandApproval":true,"supportsFileReadApproval":!codex,"supportsFileChangeApproval":true,
            "supportsApplyPatchApproval":codex,"approvalsHaveNativeRequestIds":false,"approvalCallbacksAreLiveOnly":true,
            "approvalsCanOriginateFromSubagents":codex},
        "planning":{"emitsPlanUpdated":codex,"emitsTodoList":false,"emitsProposedPlan":codex||claude,"supportsStructuredQuestions":codex,
            "planDeltasHaveItemIds":false},
        "subagents":{"supportsSubagents":codex||claude,"exposesSubagentThreadIds":codex,"emitsSubagentLifecycle":codex||claude,
            "canWaitForSubagents":false,"canCloseSubagents":claude,"canForkSubagentThread":false},
        "context":{"acceptsSystemContext":false,"acceptsDeveloperContext":false,"acceptsSyntheticUserContext":true,
            "canGenerateSummaries":false,"canConsumeHandoffSummaries":true,"supportsDeltaHandoff":true,
            "supportsFullThreadHandoff":true,"maxRecommendedHandoffChars":524288},
        "checkpointing":{"appCanCheckpointFilesystem":true,"supportsNestedCheckpointScopes":false,
            "providerCanRollbackConversation":false,"providerRollbackReturnsSnapshot":false,"providerCanReadConversationSnapshot":false},
        "identity":{"nativeThreadIds":"strong","nativeTurnIds":"none","nativeItemIds":"none","nativeRequestIds":"none"}
    })
}

pub(super) fn update(
    db: &Connection,
    row: &mut Value,
    record: &Value,
    now: &str,
    status: &str,
    steering: Option<Steering>,
    events: &mut Vec<Event>,
) -> Result<()> {
    let id = required(record, "threadId")?;
    let existing: Option<String> = db
        .query_row(
            "SELECT s.payload_json FROM orchestration_v2_projection_provider_sessions s
        JOIN orchestration_v2_projection_provider_session_bindings b USING(provider_session_id)
        WHERE b.thread_id=?1 AND b.provider_session_id=?2",
            params![id, row["providerSessionId"].as_str()],
            |r| r.get(0),
        )
        .optional()?;
    let mut session: Value = if let Some(raw) = existing.as_ref() {
        serde_json::from_str(raw)?
    } else {
        if status != "running" {
            return Ok(());
        }
        let cwd: String = db.query_row(
            "SELECT coalesce(json_extract(t.payload_json,'$.worktreePath'),p.workspace_root)
            FROM orchestration_v2_projection_threads t JOIN projection_projects p USING(project_id)
            WHERE t.thread_id=?1",
            [id],
            |r| r.get(0),
        )?;
        let key = Uuid::new_v4().to_string();
        row["providerSessionId"] = json!(key);
        json!({"id":key,"driver":row["driver"],"providerInstanceId":row["providerInstanceId"],
            "capabilities":capabilities(required(row,"driver")?),"cwd":cwd,"createdAt":now,"extensionStatuses":[],"lastError":null})
    };
    if let Some(mode) = steering {
        let turns = &mut session["capabilities"]["turns"];
        turns["supportsActiveSteering"] = json!(!matches!(mode, Steering::Off));
        turns["activeSteeringAcceptsAttachments"] = json!(matches!(mode, Steering::Images));
    }
    session["status"] = json!(status);
    session["model"] = record["modelSelection"]["model"].clone();
    session["updatedAt"] = json!(now);
    let key = required(&session, "id")?;
    db.execute("INSERT INTO orchestration_v2_projection_provider_sessions
        (provider_session_id,thread_id,provider,status,model,updated_at,payload_json,driver,provider_instance_id)
        VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?3) ON CONFLICT(provider_session_id) DO UPDATE
        SET status=excluded.status,model=excluded.model,updated_at=excluded.updated_at,payload_json=excluded.payload_json",
        params![key,id,required(row,"providerInstanceId")?,status,session["model"].as_str(),now,session.to_string(),required(row,"driver")?])?;
    let kind = if existing.is_none() {
        db.execute("INSERT INTO orchestration_v2_projection_provider_session_bindings(provider_session_id,thread_id) VALUES(?1,?2)",[key,id])?;
        "provider-session.attached"
    } else {
        "provider-session.updated"
    };
    events.push(Event::new(kind, session, Some(required(record, "id")?)));
    Ok(())
}

pub(crate) fn unbind(
    db: &Connection,
    id: &str,
    session: &str,
    now: &str,
    reason: Option<&str>,
    events: &mut Vec<Event>,
) -> Result<()> {
    if db.execute("DELETE FROM orchestration_v2_projection_provider_session_bindings WHERE thread_id=?1 AND provider_session_id=?2",[id,session])?==0{return Ok(())}
    db.execute("UPDATE orchestration_v2_projection_provider_sessions SET status='stopped',updated_at=?2,
        payload_json=json_set(payload_json,'$.status','stopped','$.updatedAt',?2) WHERE provider_session_id=?1
        AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_provider_session_bindings WHERE provider_session_id=?1)",[session,now])?;
    let mut body = json!({"providerSessionId":session,"detachedAt":now});
    if let Some(reason) = reason {
        body["reason"] = json!(reason)
    }
    events.push(Event::new("provider-session.detached", body, None));
    Ok(())
}

pub(crate) fn detach(
    db: &Connection,
    id: &str,
    input: &Value,
    now: &str,
) -> Result<(Vec<Event>, bool)> {
    command::allow_only(input, &["providerSessionId", "reason"])?;
    let session = required(input, "providerSessionId")?;
    let reason = input
        .get("reason")
        .map(|v| {
            v.as_str()
                .filter(|s| s.len() <= 4096)
                .context("Invalid reason")
        })
        .transpose()?;
    let thread = detail::thread(db, id)?;
    ensure!(crate::peers::handoff::writable(&thread), "Read-only thread");
    command::ensure_idle(db, id)?;
    let mut events = vec![];
    unbind(db, id, session, now, reason, &mut events)?;
    ensure!(!events.is_empty(), "Session does not belong to this thread");
    let raw:Option<String>=db.query_row("UPDATE orchestration_v2_projection_provider_threads
        SET status='not_loaded',updated_at=?4,payload_json=json_set(payload_json,'$.providerSessionId',NULL,'$.status','not_loaded','$.updatedAt',?4)
        WHERE thread_id=?1 AND provider_thread_id=?2 AND json_extract(payload_json,'$.providerSessionId')=?3 RETURNING payload_json",
        params![id,thread["activeProviderThreadId"].as_str(),session,now],|r|r.get(0)).optional()?;
    let current = raw.is_some();
    if let Some(raw) = raw {
        events.push(Event::new(
            "provider-thread.updated",
            serde_json::from_str(&raw)?,
            None,
        ))
    }
    Ok((events, current))
}
