use super::*;

pub(super) async fn call(s: &Scope<'_>, name: &str, p: &Value) -> Result<Value> {
    let project = s.project_id(p);
    if name == "t3_project_read" {
        return s.project_data(project);
    }
    if name == "t3_worktree_status" || name == "t3_worktree_list" {
        let thread = s.read(s.target(p))?;
        let root = s.project_data(required(&thread, "projectId")?)?;
        let cwd = crate::project::managed::cwd(
            &*s.app.store.connection()?,
            &thread,
            required(&root, "workspaceRoot")?.to_string(),
            false,
        )?;
        let mut args = pick(
            p,
            &[
                "query",
                "cursor",
                "limit",
                "refKind",
                "includeMatchingRemoteRefs",
            ],
        );
        args["cwd"] = json!(cwd);
        if name == "t3_worktree_list" {
            return s.rpc("vcs.listRefs", args).await;
        }
        args["localOnly"] = json!(true);
        let state = s.rpc("vcs.refreshStatus", args).await?;
        return Ok(
            json!({"cwd":cwd,"workspaceRoot":root["workspaceRoot"],"worktreePath":thread["worktreePath"],"branch":state["refName"],"status":state}),
        );
    }
    if name == "t3_thread_handoff" {
        let mut key = Value::Null;
        s.app.store.commit_thread(&s.run.thread, None, |db, now| {
            turn::delegation::active(db, &s.run.thread, &s.run.id)?;
            let mut item = turn::new_item(db, &s.run.thread, &s.run.id, now)?;
            item.as_object_mut()
                .unwrap()
                .extend(p.as_object().unwrap().clone());
            item["type"] = json!("handoff_request");
            item["handoffStatus"] = json!("pending");
            item["status"] = json!("waiting");
            item["completedAt"] = Value::Null;
            key = item["id"].clone();
            turn::save_item(db, &item, true)?;
            Ok(vec![Event::new("turn-item.updated", item, Some(&s.run.id))])
        })?;
        return Ok(
            json!({"turnItemId":key,"status":"pending","message":"Choose a destination and confirm the move in the handoff card."}),
        );
    }
    s.admin()?;
    match name {
        "t3_environment_links" => s.rpc("peerLinks.names", json!({})).await,
        "t3_environment_unlink" => s.rpc("peerLinks.unlink", p.clone()).await,
        "t3_project_list" => peers::handoff::mcp::list(&s.app, p),
        "t3_project_clone" => s.rpc("sourceControl.cloneRepository", p.clone()).await,
        "t3_project_create" | "t3_project_update" | "t3_project_delete" => {
            let create = name == "t3_project_create";
            let mut args = p.clone();
            args.as_object_mut().unwrap().remove("environmentId");
            let mut kind = &name[11..];
            if create && p["workspaceRoot"].is_null() {
                let result = crate::project::managed::call(
                    &s.app,
                    auth::available(&s.app),
                    "projects.createNew",
                    json!({"name":required(p,"title")?}),
                )
                .await
                .map_err(|_| anyhow::anyhow!("Managed project unavailable"))?;
                args = pick(p, &["defaultModelSelection", "scripts", "trackedFolders"]);
                if args.as_object().unwrap().is_empty() {
                    return Ok(result);
                }
                args["projectId"] = result["projectId"].clone();
                kind = "update";
            } else if create {
                args["projectId"] = json!(id());
            } else {
                ensure!(
                    kind != "delete" || project != s.project(),
                    "Cannot delete the running project"
                );
            }
            args["commandId"] = json!(id());
            args["type"] = json!(format!("project.{kind}"));
            let pid = args["projectId"].clone();
            let mut result = s.rpc("projects.mutate", args).await?;
            result["projectId"] = pid;
            Ok(result)
        }
        "t3_worktree_handoff" => {
            ensure!(
                s.thread["worktreePath"].is_null() && auth::available(&s.app).git_write,
                "Requires root checkout and Git write"
            );
            let branch = required(p, "branch")?;
            ensure!(
                !branch.starts_with('-') && !branch.contains(char::is_whitespace),
                "Invalid branch"
            );
            defer(s, Deferred::Worktree(p.clone()))
        }
        _ => anyhow::bail!("Unknown project operation"),
    }
}

pub(super) async fn move_workspace(app: &App, job: &turn::Job, t: &Value, p: &Value) -> Result<()> {
    let root:String=app.store.connection()?.query_row("SELECT workspace_root FROM projection_projects WHERE project_id=?1 AND deleted_at IS NULL AND archived_at IS NULL",[required(t,"projectId")?],|r|r.get(0))?;
    ensure!(t["worktreePath"].is_null(), "Workspace changed");
    let base = p["baseRef"]
        .as_str()
        .or_else(|| t["branch"].as_str())
        .unwrap_or("HEAD");
    let start = if p["startFromOrigin"] == true {
        crate::git::handoff_base(app, &root, base).await?
    } else {
        base.into()
    };
    let access = auth::available(app);
    let branch = required(p, "branch")?;
    let args =
        json!({"cwd":root,"path":null,"refName":start,"newRefName":branch,"baseRefName":base});
    let (result, _) = crate::git::call(app, access, "vcs.createWorktree", args)
        .await
        .map_err(|_| anyhow::anyhow!("Could not create worktree"))?;
    let path = required(&result["worktree"], "path")?;
    let follow = if let Some(prompt) = p.get("continuationPrompt") {
        json!({"messageId":id(),"text":prompt})
    } else {
        json!({"messageId":id(),"resumeRunId":job.run})
    };
    let command = json!({"type":"thread.metadata.update","commandId":id(),"threadId":job.thread,"branch":branch,"worktreePath":path,"expectedWorktreePath":null,"expectedBranch":t["branch"],"continuation":follow});
    let server = app.clone();
    if let Err(error) =
        tokio::task::spawn_blocking(move || crate::provider::dispatch(server, command, false))
            .await?
    {
        let _ = crate::git::call(
            app,
            access,
            "vcs.removeWorktree",
            json!({"cwd":root,"path":path}),
        )
        .await;
        return Err(error);
    }
    if p["runSetupScript"] != false && access.terminal_operate {
        run_setup(app, &job.thread, required(t, "projectId")?, path).await?;
    }
    Ok(())
}
async fn run_setup(app: &App, tid: &str, project: &str, path: &str) -> Result<()> {
    let projects = app.store.projects()?;
    let Some(script) = items(&projects["projects"])
        .iter()
        .find(|p| p["id"] == project)
        .and_then(|p| {
            items(&p["scripts"])
                .iter()
                .find(|s| s["runOnWorktreeCreate"] == true)
        })
    else {
        return Ok(());
    };
    let command = required(script, "command")?;
    let term = format!("setup-{}", id());
    let access = auth::available(app);
    let owner = Arc::new(());
    let mut args = json!({"threadId":tid,"terminalId":term,"cwd":path,"worktreePath":path,"cols":100,"rows":30,"stopOnSettle":script["stopOnSettle"]==true});
    let (opened, _) = crate::terminal::call(
        app,
        access,
        owner.clone(),
        "terminal.open".into(),
        args.clone(),
    )
    .await
    .map_err(|_| anyhow::anyhow!("Setup terminal unavailable"))?;
    args["expectedPid"] = opened["pid"].clone();
    args["data"] = json!(format!("{command}\r"));
    crate::terminal::call(app, access, owner, "terminal.write".into(), args)
        .await
        .map_err(|_| anyhow::anyhow!("Could not start setup script"))?;
    Ok(())
}
