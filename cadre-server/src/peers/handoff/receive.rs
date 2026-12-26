use super::*;

fn save_history(
    db: &Connection,
    id: &str,
    index: usize,
    message: &Message,
    attachments: &[Value],
    events: &mut Vec<Event>,
    note: bool,
) -> Result<()> {
    let mid = format!("{id}:{index:06}");
    let at = &message.created_at;
    chrono::DateTime::parse_from_rfc3339(at)?;
    let user = message.role == "user";
    ensure!(
        user || message.role == "assistant" && attachments.is_empty(),
        "Invalid message"
    );
    let actor = if user && !note { "user" } else { "agent" };
    let origin = if note { "mcp" } else { "server" };
    let msg = json!({"id":mid,"threadId":id,"runId":null,"nodeId":null,"role":message.role,"text":message.text,
        "createdBy":actor,"creationSource":origin,"streaming":false,"attachments":attachments,"createdAt":at,"updatedAt":at});
    let mut item = json!({"id":format!("import:turn-item:{mid}"),"messageId":mid,"threadId":id,"runId":null,
        "nodeId":null,"providerThreadId":null,"providerTurnId":null,"nativeItemRef":null,"parentItemId":null,
        "ordinal":index+1,"title":null,"status":"completed","startedAt":at,"updatedAt":at,"completedAt":at,"text":message.text});
    if user {
        item["type"] = json!("user_message");
        item["createdBy"] = json!(actor);
        item["creationSource"] = json!(origin);
        item["inputIntent"] = json!("turn_start");
        item["attachments"] = json!(attachments);
    } else {
        item["type"] = json!("assistant_message");
        item["streaming"] = json!(false);
    }
    db.execute("INSERT INTO orchestration_v2_projection_messages(message_id,thread_id,role,streaming,created_at,updated_at,payload_json)
        VALUES(?1,?2,?3,0,?4,?4,?5)",params![mid,id,message.role,at,msg.to_string()])?;
    turn::save_item(db, &item, true)?;
    events.push(Event::new("message.updated", msg, None));
    events.push(Event::new("turn-item.updated", item, None));
    Ok(())
}

pub(super) fn receive(
    app: &App,
    request: Import,
    session: Uuid,
    access: &str,
    label: &str,
    legacy: Option<(String, String)>,
) -> Result<Value> {
    let (id, digest) = match legacy {
        Some(pair) => pair,
        None => (
            request.source.destination()?,
            URL_SAFE_NO_PAD.encode(Sha256::digest(serde_json::to_vec(&request)?)),
        ),
    };
    ensure!(
        request.subagent_branches.is_empty()
            || request.bundle.is_some()
                && request.subagent_branches.len() <= crate::git::handoff::MAX_BRANCHES,
        "Missing branch bundle"
    );
    let scratch_project;
    let project = if request.scratch.is_some() {
        ensure!(
            request.project_id.is_empty()
                && request.bundle.is_none()
                && (app.auth.peer_git(session)
                    || app.auth.active_turn(session) && app.git.as_ref().is_some_and(|g| g.write)),
            "Invalid scratch move"
        );
        scratch_project =
            required(&crate::project::managed::ensure_scratch(app)?, "projectId")?.to_owned();
        &scratch_project
    } else {
        &request.project_id
    };
    let known: Option<String> = app
        .store
        .connection()?
        .query_row(
            "SELECT digest FROM cadre_peer_imports WHERE thread_id=?1",
            [&id],
            |r| r.get(0),
        )
        .optional()?;
    let created = known.is_none();
    let prompt = request.continuation_prompt.as_deref();
    if let Some(text) = prompt {
        ensure!(
            !text.trim().is_empty() && text.chars().count() <= 120_000,
            "Invalid continuation"
        );
    }
    if let Some(old) = known {
        let t = detail::thread(&*app.store.connection()?, &id)?;
        ensure!(
            old == digest
                && t["projectId"] == *project
                && ((app.auth.active_turn(session) && t["linkOrigin"].is_null())
                    || (t["linkOrigin"]["sessionId"] == session.to_string()
                        && t["linkOrigin"]["access"] == access)),
            "Conflicting transfer"
        );
    } else {
        ensure!(
            request.messages.len() <= 2000
                && request.title.chars().count() <= 512
                && label.len() <= 256,
            "Transfer too large"
        );
        let mut create = json!({"projectId":project,"title":request.title,"modelSelection":request.model_selection,"createdBy":"user","creationSource":"web",
            "runtimeMode":"approval-required","interactionMode":request.interaction_mode.as_deref().unwrap_or("default"),"branch":null,"worktreePath":null});
        if request.branch.is_some() || request.worktree_path.is_some() {
            ensure!(
                app.auth.active_turn(session)
                    && request.scratch.is_none()
                    && request.bundle.is_none(),
                "Invalid local checkout"
            );
            create["worktreePath"] = json!(request.worktree_path);
            create["branch"] = json!(request.branch);
        }
        if app.auth.active_turn(session)
            && let Some(mode) = request.runtime_mode.as_deref()
        {
            create["runtimeMode"] = json!(mode);
        }
        if let Some(color) = request.thread_color {
            create["threadColor"] = json!(color);
        }
        let folder = request
            .scratch
            .as_deref()
            .map(|upload| -> Result<_> {
                let bytes = app.assets.peer_tar(app, session, upload)?;
                scratch::unpack(
                    std::path::Path::new(required(&app.config, "scratchWorkspaceRoot")?),
                    &bytes,
                )
            })
            .transpose()?;
        let checkout = request
            .bundle
            .as_ref()
            .map(|bundle| {
                crate::git::handoff::restore(
                    app,
                    project,
                    session,
                    &request.source.handoff_id,
                    bundle,
                    &request.subagent_branches,
                )
            })
            .transpose()?;
        let mut files = crate::assets::Incoming::default();
        app.store.commit_thread(&id, None, |db, now| {
            ensure!(app.auth.active_mcp(session), "Link revoked");
            if let Some(w) = &checkout {
                w.register(db, &mut create)?;
            }
            let mut t = command::create(db, &create, &id, now)?;
            ensure!(
                folder.is_some()
                    || checkout.is_some()
                    || request.worktree_path.is_some()
                    || t["worktreePath"].is_null(),
                "Select an existing project"
            );
            if let Some(dir) = &folder {
                ensure!(
                    scratch::folder(app, &t).is_some(),
                    "Wrong destination folder"
                );
                t["worktreePath"] = json!(dir.path());
            }
            if !app.auth.active_turn(session) {
                t["linkOrigin"] = json!({"sessionId":session,"label":label,"access":access});
            }
            if !request.subagent_branches.is_empty() {
                t["movedSubagentBranches"] = json!(
                    request
                        .subagent_branches
                        .iter()
                        .map(|b| &b.branch)
                        .collect::<Vec<_>>()
                );
            }
            t["historyOrigin"] = json!("v1_import");
            t["createdBy"] = json!("agent");
            t["creationSource"] = json!("mcp");
            let mut events = vec![Event::new("thread.created", t.clone(), None)];
            let mut history = vec![];
            let (mut remaining, mut total, mut count) = (MAX_FILES, 0, 0);
            for (index, msg) in request.messages.iter().enumerate() {
                total += msg.text.len();
                count += msg.attachments.len();
                ensure!(
                    total <= MAX_TEXT && msg.text.chars().count() <= 200000 && count <= 100,
                    "Conversation too large"
                );
                let mut attachments = Vec::new();
                for file in &msg.attachments {
                    attachments.push(files.restore(db, &app.assets, file, &mut remaining)?);
                }
                save_history(db, &id, index, msg, &attachments, &mut events, false)?;
                history.push(json!({"role":msg.role,"text":msg.text,"attachments":attachments}));
            }
            if let Some(prompt) = prompt
                && access != "full-access"
            {
                // A fenced transfer preserves the handoff note without starting an unattended turn.
                let note = Message {
                    role: "user".into(),
                    text: prompt.into(),
                    created_at: now.into(),
                    attachments: vec![],
                };
                save_history(db, &id, history.len(), &note, &[], &mut events, true)?;
                history.push(json!({"role":"user","text":prompt,"attachments":[]}));
            }
            db.execute(
                "INSERT INTO cadre_peer_imports(thread_id,digest,history) VALUES(?1,?2,?3)",
                params![id, digest, serde_json::to_string(&history)?],
            )?;
            db.execute(
                "UPDATE orchestration_v2_projection_threads SET payload_json=?2 WHERE thread_id=?1",
                params![id, t.to_string()],
            )?;
            Ok(events)
        })?;
        files.committed();
        if let Some(dir) = folder {
            let _ = dir.keep();
        }
        if let Some(upload) = &request.scratch {
            let _ = app.assets.discard_peer(app, session, upload);
        }
        if let Some(w) = checkout {
            w.committed();
        }
        if let Some(bundle) = &request.bundle {
            let _ = app.assets.discard_peer(app, session, &bundle.attachment_id);
        }
    }
    let mut run = None::<String>;
    if let Some(prompt) = prompt {
        let message = format!("{id}:continue");
        let find_run = || -> Result<Option<String>> {
            Ok(app.store.connection()?.query_row(
            "SELECT run_id FROM orchestration_v2_projection_messages WHERE thread_id=?1 AND message_id=?2",
            params![id,message],|r|r.get(0)).optional()?)
        };
        run = find_run().ok().flatten();
        if created && run.is_none() && access == "full-access" {
            let cmd = json!({"type":"message.dispatch","threadId":id,"commandId":format!("move:{id}"),"messageId":message,"text":prompt,
                "createdBy":"user","creationSource":"web","attachments":[],"dispatchMode":{"type":"start_immediately"}});
            if crate::provider::dispatch(app.clone(), cmd, false).is_ok() {
                run = find_run().ok().flatten();
            }
        }
    }
    Ok(json!({"threadId":id,"projectId":project,"created":created,"runId":run}))
}
pub(crate) fn import_chat(app: &App, value: Value, session: Uuid, access: String) -> Result<Value> {
    if value.get("source").is_some() {
        let request: Import = serde_json::from_value(value)?;
        return receive(app, request, session, &access, "Cadre", None);
    }
    let old: Transfer = serde_json::from_value(value)?;
    let digest = URL_SAFE_NO_PAD.encode(Sha256::digest(serde_json::to_vec(&old)?));
    let id = format!("thread:import:{}", old.handoff_id);
    let now = Utc::now().to_rfc3339();
    let mut messages = Vec::new();
    for pair in old.turns {
        for (role, text) in [("user", pair.0), ("assistant", pair.1)] {
            messages.push(Message {
                role: role.into(),
                text,
                created_at: now.clone(),
                attachments: vec![],
            });
        }
    }
    receive(
        app,
        Import {
            source: Source {
                environment_id: "legacy".into(),
                thread_id: id.clone(),
                handoff_id: old.handoff_id.to_string(),
            },
            project_id: old.project_id,
            scratch: None,
            title: old.title,
            branch: None,
            worktree_path: None,
            model_selection: old.selection,
            messages,
            thread_color: None,
            runtime_mode: None,
            interaction_mode: None,
            continuation_prompt: None,
            subagent_branches: vec![],
            bundle: None,
        },
        session,
        &access,
        &old.label,
        Some((id, digest)),
    )
}

pub async fn import(
    State(app): State<App>,
    headers: HeaderMap,
    body: axum::body::Body,
) -> Response {
    let Some((mode, _, _, session)) = auth::peer::admit(&app, &headers) else {
        return auth::invalid();
    };
    if mode == "read-only" {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(_slot) = app.readers.clone().try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let Ok(bytes) = axum::body::to_bytes(body, 30 * 1024 * 1024).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let Ok(body) = serde_json::from_slice::<Value>(&bytes) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    match spawn_blocking(move || {
        let _guard = app.peers.imports.lock().unwrap_or_else(|e| e.into_inner());
        let Some((_, _, _, current)) = auth::peer::admit(&app, &headers) else {
            anyhow::bail!("Link revoked")
        };
        ensure!(current == session, "Link changed");
        import_chat(&app, body, session, mode)
    })
    .await
    {
        Ok(Ok(id)) => Json(id).into_response(),
        Ok(Err(_)) => StatusCode::CONFLICT.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}
