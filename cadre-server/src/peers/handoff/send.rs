use super::*;

pub(super) fn enqueue(
    app: &App,
    db: &Connection,
    t: &mut Value,
    transfer: &Value,
    label: String,
    transport: &str,
) -> Result<()> {
    let id = required(t, "id")?;
    let with_git = transport.ends_with("+git");
    let transport = transport.strip_suffix("+git").unwrap_or(transport);
    let root:String=db.query_row("SELECT workspace_root FROM projection_projects WHERE project_id=?1 AND archived_at IS NULL AND deleted_at IS NULL",
        [required(t,"projectId")?],|r|r.get(0))?;
    let scratch = scratch::folder(app, t);
    ensure!(
        scratch.is_some() == transfer["projectId"].is_null(),
        "Destination changed"
    );
    let source = if let Some(path) = scratch {
        ensure!(
            with_git && std::path::Path::new(&root) == crate::project::managed::scratch(db)?,
            "Cannot move this folder"
        );
        path
    } else if let Some(path) = t["worktreePath"].as_str() {
        ensure!(
            with_git && crate::project::managed::owned_worktree(db, &root, path)?,
            "Cannot move this checkout"
        );
        path
    } else {
        &root
    };
    let pack = scratch.is_some() || std::path::Path::new(source).join(".git").try_exists()?;
    ensure!(
        !pack || with_git,
        "Moving a checkout requires an authorized destination"
    );
    ensure!(t["worktreePath"].is_null() || pack, "Checkout unavailable");
    let request = Import {
        source: Source {
            environment_id: required(&app.config["environment"], "environmentId")?.to_owned(),
            thread_id: id.to_owned(),
            handoff_id: required(transfer, "handoffId")?.to_owned(),
        },
        project_id: transfer["projectId"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
        scratch: None,
        worktree_path: None,
        branch: None,
        title: required(t, "title")?.to_owned(),
        model_selection: t["modelSelection"].clone(),
        thread_color: t["threadColor"].as_str().map(str::to_owned),
        runtime_mode: Some("approval-required".into()),
        interaction_mode: Some(required(t, "interactionMode")?.into()),
        messages: conversation(app, db, id)?,
        subagent_branches: vec![],
        bundle: None,
        continuation_prompt: None,
    };
    request.source.destination()?;
    let count: usize = request.messages.iter().map(|m| m.attachments.len()).sum();
    ensure!(
        count <= 100 && (count == 0 || transport == "cadre"),
        "Receiver cannot preserve attachments"
    );
    let branches = t["movedSubagentBranches"]
        .as_array()
        .filter(|v| !v.is_empty());
    ensure!(
        branches.is_none() || (pack && scratch.is_none() && transport != "legacy"),
        "Cannot preserve branches"
    );
    let body = if transport == "legacy" {
        let mut turns = vec![];
        for pair in request.messages.chunks(2) {
            ensure!(
                pair.len() == 2 && pair[0].role == "user" && pair[1].role == "assistant",
                "Receiver requires paired messages"
            );
            turns.push((pair[0].text.clone(), pair[1].text.clone()));
        }
        let body = serde_json::to_string(&Transfer {
            handoff_id: Uuid::parse_str(&request.source.handoff_id)?,
            project_id: request.project_id,
            title: request.title,
            selection: request.model_selection,
            label,
            turns,
        })?;
        ensure!(body.len() <= 384 * 1024, "Transfer too large");
        body
    } else {
        ensure!(
            matches!(transport, "cadre" | "mcp"),
            "Unknown transfer protocol"
        );
        let mut envelope = json!({"transport":transport,"request":request});
        if pack {
            envelope["pack"] = json!(source);
            if let Some(names) = branches {
                envelope["branches"] = json!(names);
            }
        }
        serde_json::to_string(&envelope)?
    };
    ensure!(body.len() <= 30 * 1024 * 1024, "Transfer too large");

    db.execute("INSERT INTO cadre_peer_moves(thread_id,body) VALUES(?1,?2) ON CONFLICT(thread_id) DO UPDATE SET body=excluded.body",params![id,body])?;
    t["handoff"] = transfer.clone();
    t["handoff"]["state"] = json!("departing");
    t["handoff"].as_object_mut().unwrap().remove("acceptedAt");
    Ok(())
}
async fn settle(app: App, id: String, h: Value, outcome: Option<String>) -> Result<Value, Value> {
    change(app,id,move|db,t,_|{
        ensure!(t["handoff"]["handoffId"]==h["handoffId"]&&t["handoff"]["state"]=="departing","Transfer changed");
        t["handoff"]=json!({"handoffId":h["handoffId"],"environmentId":h["environmentId"],"label":h["label"]});
        if let Some(destination)=outcome{
            t["handoff"]["state"]=json!("departed");
            t["handoff"]["threadId"]=json!(destination);
        }else{
            t["handoff"]["state"]=json!("failed");
            t["handoff"]["lastError"]=json!("The target refused this chat. Verify the project and link before retrying.");
        }
        db.execute("DELETE FROM cadre_peer_moves WHERE thread_id=?1",[required(t,"id")?])?;
        Ok(())
    }).await
}
async fn upload(app: &App, record: &Record, id: &str, mut envelope: Value) -> Result<Value> {
    ensure!(
        record.link.access == "full-access",
        "Receiver cannot restore a worktree"
    );
    let path = required(&envelope, "pack")?;
    let handoff = required(&envelope["request"]["source"], "handoffId")?;
    let (mime, name, bytes, bundle) = if envelope["request"]["projectId"].is_null() {
        let root = std::path::PathBuf::from(required(&app.config, "scratchWorkspaceRoot")?);
        let folder = std::path::PathBuf::from(path);
        let bytes = spawn_blocking(move || scratch::pack(&root, &folder)).await??;
        ("application/x-tar", "scratch.tar".to_string(), bytes, None)
    } else {
        let branches = envelope
            .get("branches")
            .cloned()
            .map(serde_json::from_value)
            .transpose()?
            .unwrap_or_default();
        let bundle =
            crate::git::handoff::pack(app.clone(), path, handoff.to_owned(), branches).await?;
        (
            "application/x-git-bundle",
            format!("{:.12}.bundle", bundle.snapshot),
            bundle.bytes,
            Some((bundle.tip, bundle.snapshot, bundle.branch, bundle.extras)),
        )
    };
    let base = app.peers.resolve(record).await?;
    let prepared = mcp::call(
        &app.peers,
        record,
        &base,
        "t3_attachment_prepare_upload",
        json!({"upload":{"type":"file","name":name,"mimeType":mime,"sizeBytes":bytes.len()}}),
    )
    .await?;
    let attachment = required(&prepared, "attachmentId")?;
    let relative = required(&prepared, "relativeUrl")?;
    let token = relative
        .strip_prefix("/api/attachments/upload/")
        .context("Unexpected upload URL")?;
    ensure!(
        !token.is_empty()
            && !matches!(token, "." | "..")
            && token
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b".-_".contains(&c)),
        "Invalid upload URL"
    );
    app.peers
        .http
        .post(format!("{base}{relative}"))
        .header("content-type", mime)
        .body(bytes)
        .timeout(Duration::from_secs(120))
        .send()
        .await?
        .error_for_status()?;
    envelope
        .as_object_mut()
        .context("Missing transfer")?
        .remove("pack");
    if let Some((tip, snapshot, branch, extras)) = bundle {
        if !extras.is_empty() {
            envelope["request"]["subagentBranches"] = json!(extras);
        }
        envelope.as_object_mut().unwrap().remove("branches");
        envelope["request"]["bundle"] =
            json!({"attachmentId":attachment,"tip":tip,"snapshot":snapshot,"branch":branch});
    } else {
        envelope["request"]["scratch"] = json!(attachment);
    }
    // A retry after a lost acknowledgement must send the very same snapshot.
    let local = app.clone();
    let thread = id.to_owned();
    spawn_blocking(move||->Result<Value>{
        let db=local.store.connection()?;
        ensure!(db.execute("UPDATE cadre_peer_moves SET body=?1 WHERE thread_id=?2
            AND json_extract(body,'$.request.source.handoffId')=?3 AND json_type(body,'$.pack')='text'",
            params![envelope.to_string(),thread,required(&envelope["request"]["source"],"handoffId")?])?==1,"Transfer changed");
        Ok(envelope)
    }).await?
}
struct Sending<'a>(&'a Peers, &'a str);
impl Drop for Sending<'_> {
    fn drop(&mut self) {
        self.0
            .sending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(self.1);
    }
}

pub(super) async fn deliver(app: App, id: String, h: Value, lease: Lease) -> Result<Value, Value> {
    if !app
        .peers
        .sending
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id.clone())
    {
        return Err(fail("failed", "This transfer is already in progress."));
    }
    let _sending = Sending(&app.peers, &id);
    transfer(app.clone(), id.clone(), h, lease).await
}
async fn transfer(app: App, id: String, h: Value, mut lease: Lease) -> Result<Value, Value> {
    let lost = || {
        fail(
            "failed",
            "Cannot confirm the import. Reconnect and retry with the same project.",
        )
    };
    let local = app.clone();
    let thread = id.clone();
    let body: String = spawn_blocking(move || {
        Ok::<_, anyhow::Error>(local.store.connection()?.query_row(
            "SELECT body FROM cadre_peer_moves WHERE thread_id=?1",
            [thread],
            |r| r.get(0),
        )?)
    })
    .await
    .ok()
    .and_then(Result::ok)
    .ok_or_else(lost)?;
    let record = lease.entry.clone();
    let mut envelope: Value = serde_json::from_str(&body).map_err(|_| lost())?;
    if envelope["pack"].is_string() {
        let result = tokio::select! {biased;
            _=lease.ended()=>return Err(lost()),
            r=upload(&app,&record,&id,envelope)=>r,
        };
        envelope = match result {
            Ok(e) => e,
            Err(_) => return settle(app, id, h, None).await,
        };
    }
    let legacy = envelope.get("transport").is_none();
    let mcp = envelope["transport"] == "mcp";
    let request = if legacy {
        envelope
    } else {
        envelope["request"].take()
    };
    let expected = if legacy {
        format!("thread:import:{}", key(&h, "handoffId")?)
    } else {
        serde_json::from_value::<Source>(request["source"].clone())
            .map_err(|_| lost())?
            .destination()
            .map_err(|_| lost())?
    };
    let result = tokio::select! {biased;
        _=lease.ended()=>return Err(lost()),
        result=async{
            let base=app.peers.resolve(&record).await.map_err(|_|lost())?;
            if mcp{
                return match mcp::call(&app.peers,&record,&base,"t3_thread_import",request).await {
                    Ok(value)=>Ok(Some(value)),
                    Err(e) if e.is::<mcp::Refused>()=>Ok(None),
                    Err(_)=>Err(lost()),
                }
            }
            let reply=app.peers.http.post(format!("{base}/api/links/handoff/import")).header("Content-Type","application/json")
                .bearer_auth(&record.token).body(body).timeout(Duration::from_secs(30));
            let reply=if legacy{reply}else{reply.json(&request)}.send().await.map_err(|_|lost())?;
            if reply.status()==StatusCode::CONFLICT{return Ok(None)}
            net::read(reply,16384).await.map(Some).map_err(|_|lost())
        }=>result?
    };
    let Some(response) = result else {
        return settle(app, id, h, None).await;
    };

    if response["threadId"] != expected {
        return Err(lost());
    }
    settle(app, id, h, Some(expected)).await
}
