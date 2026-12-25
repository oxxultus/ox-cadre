use super::*;

pub async fn projects(State(app): State<App>, headers: HeaderMap) -> Response {
    let Some((mode, _, _, _)) = auth::peer::admit(&app, &headers) else {
        return auth::invalid();
    };
    if mode == "read-only" {
        return StatusCode::FORBIDDEN.into_response();
    }
    match spawn_blocking(move || app.store.projects()).await {
        Ok(Ok(data)) => {
            let projects: Vec<_> = data["projects"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|p| p["archivedAt"].is_null() && p["deletedAt"].is_null())
                .map(
                    |p| json!({"id":p["id"],"title":p["title"],"workspaceRoot":p["workspaceRoot"]}),
                )
                .collect();
            Json(json!({"projects":projects,"cadreTransfer":2})).into_response()
        }
        _ => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

pub(super) async fn choices(peers: &Peers, entry: &Record) -> Result<(Vec<Value>, &'static str)> {
    ensure!(entry.link.access != "read-only", "Read-only link");
    let base = peers.resolve(entry).await?;
    let reply = peers
        .http
        .get(format!("{base}/api/links/handoff/projects"))
        .bearer_auth(&entry.token)
        .timeout(Duration::from_secs(10))
        .send()
        .await?;
    let direct = if reply.status().is_success() {
        net::read(reply, 512 * 1024)
            .await
            .ok()
            .filter(|v| v["projects"].is_array())
    } else {
        ensure!(
            matches!(
                reply.status(),
                StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
            ),
            "Link unavailable"
        );
        None
    };
    let transport = match &direct {
        Some(v) if v["cadreTransfer"] == 2 => "cadre",
        Some(_) => "legacy",
        None => "mcp",
    };
    let mut items = vec![];
    let mut cursor = 0;
    loop {
        let page;
        let value = if let Some(v) = &direct {
            v
        } else {
            page = mcp::call(
                peers,
                entry,
                &base,
                "t3_project_list",
                json!({"cursor":cursor,"limit":100}),
            )
            .await?;
            &page
        };
        let projects = value["projects"].as_array().context("No project list")?;
        for p in projects.iter().take(256 - items.len()) {
            items.push(json!({"id":required(p,"id")?,"title":required(p,"title")?,"workspaceRoot":required(p,"workspaceRoot")?}))
        }
        let Some(next) = value["nextCursor"].as_u64() else {
            break;
        };
        if direct.is_some() || projects.is_empty() || items.len() >= 256 {
            break;
        }
        ensure!(next > cursor, "Invalid project cursor");
        cursor = next;
    }
    Ok((items, transport))
}

pub(super) async fn options(app: &App, id: String) -> Result<Value, Value> {
    let local = app.clone();
    let t = spawn_blocking(move || detail::thread(&*local.store.connection()?, &id))
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(missing)?;
    let entries: Vec<_> = app
        .peers
        .links()
        .values()
        .filter(|v| v.entry.link.expires_at > Utc::now())
        .map(|v| v.entry.clone())
        .collect();
    let scratch = scratch::folder(app, &t).is_some();
    let list=stream::iter(entries).map(|entry|{
        let allowed=eligible(&t);
        async move{
            let link=&entry.link;
            let mut option=json!({"environmentId":link.environment_id,"label":link.label,"projectId":null,"reason":null});
            if !allowed{option["reason"]=refused()["message"].clone()}
            else if scratch{
                if link.access!="full-access"{option["reason"]=json!("This folder requires a link with write access.");}
            }
            else if let Ok((projects,_))=choices(&app.peers,&entry).await&& !projects.is_empty(){
                option["projectSelectionRequired"]=json!(true);
                option["projectChoices"]=json!(projects);
            }else{option["reason"]=json!("No writable project on this link.")}
            option
        }
    }).buffered(4).collect::<Vec<_>>().await;
    Ok(json!({"options":list,"scratch":scratch}))
}
