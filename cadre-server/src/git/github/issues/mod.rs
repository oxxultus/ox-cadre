use super::*;
mod extra;
pub(crate) mod links;
mod timeline;
pub(crate) mod trackers;
mod write;

fn scope(input: &Value) -> Result<String> {
    ensure!(
        input["tracker"] == "github" && input.get("host").is_none_or(|v| v == "github.com"),
        "Unknown issue tracker"
    );
    let scope = required(input, "scope")?;
    ensure!(
        scope.len() <= 256 && repository(&format!("https://github.com/{scope}"))? == scope,
        "Invalid repository"
    );
    Ok(scope.to_owned())
}
fn key(input: &Value) -> Result<String> {
    let key = required(input, "key")?;
    let n = key.parse::<u32>()?;
    ensure!(n > 0 && n.to_string() == key, "Invalid issue number");
    Ok(n.to_string())
}

pub(super) fn actor(user: &Value) -> Option<Value> {
    let login = user["login"].as_str().filter(|s| !s.trim().is_empty())?;
    Some(
        json!({"login":login,"name":user["name"],"avatarUrl":user["avatar_url"],"isBot":user["type"]=="Bot"}),
    )
}

pub(super) fn label(raw: &Value) -> Value {
    json!({"name":raw["name"],"color":raw["color"],"description":raw["description"]})
}
fn state(reason: &str) -> Value {
    match reason {
        "open" => json!({"category":"open","name":"Open"}),
        "completed" => json!({"category":"closed","name":"Completed","closeReason":"completed"}),
        "not_planned" => {
            json!({"category":"closed","name":"Not planned","closeReason":"not-planned"})
        }
        "duplicate" => json!({"category":"closed","name":"Duplicate","closeReason":"duplicate"}),
        _ => json!({"category":"closed","name":"Closed"}),
    }
}
fn summary(raw: &Value, name: &str) -> Result<Value> {
    let n = raw["number"]
        .as_u64()
        .filter(|v| *v > 0)
        .context("Issue number")?;
    let url = format!("https://github.com/{name}/issues/{n}");
    ensure!(
        raw.get("pull_request").is_none() && required(raw, "html_url")?.eq_ignore_ascii_case(&url),
        "Not an issue in this repository"
    );
    let status = if raw["state"] == "open" {
        state("open")
    } else {
        state(raw["state_reason"].as_str().unwrap_or_default())
    };
    let labels = raw["labels"]
        .as_array()
        .into_iter()
        .flatten()
        .map(label)
        .collect::<Vec<_>>();
    let people = raw["assignees"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(actor)
        .collect::<Vec<_>>();
    Ok(
        json!({"tracker":"github","host":"github.com","scope":name,"key":n.to_string(),"displayKey":format!("#{n}"),
        "title":required(raw,"title")?,"url":url,"author":actor(&raw["user"]),"state":status,
        "createdAt":raw["created_at"],"updatedAt":raw["updated_at"],"closedAt":raw["closed_at"],
        "assignees":people,"labels":labels,"commentCount":raw["comments"]}),
    )
}

fn capabilities(write: bool) -> Value {
    json!({"create":write,"edit":write,"comment":write,"labels":write,"assignees":write,
        "reactions":write,"templates":true,"linkedPullRequests":true,"events":true,"search":true})
}
async fn api(repo: &Repo<'_>, path: &str) -> Result<Value> {
    repo.gh(&["api", "--hostname", "github.com", path]).await
}
async fn comments(repo: &Repo<'_>, path: &str, page: u32) -> Result<Value> {
    ensure!((1..=100000).contains(&page), "Invalid cursor");
    let rows = api(repo, &format!("{path}/comments?per_page=50&page={page}")).await?;
    let rows = rows.as_array().context("Invalid comments")?;
    let (groups, _) = extra::groups(repo, rows, false).await.unwrap_or_default();
    let comments=rows.iter().map(|v|{
        let mut row=json!({"id":v["id"].as_u64().context("Invalid comment")?.to_string(),
        "body":v["body"].as_str().unwrap_or_default(),"url":v["html_url"],"createdAt":v["created_at"],"author":actor(&v["user"])});
        if let Some(id)=v["node_id"].as_str() && groups[id].is_array(){row["reactions"]=groups[id].clone();}
        Ok(row)
    }).collect::<Result<Vec<_>>>()?;
    Ok(json!({"comments":comments,"nextCursor":(rows.len()==50).then(||(page+1).to_string())}))
}

async fn candidates(repo: &Repo<'_>, name: &str, input: &Value) -> Result<Value> {
    let labels = api(repo, &format!("repos/{name}/labels?per_page=100")).await?;
    let people = api(repo, &format!("repos/{name}/assignees?per_page=100")).await?;
    let labels = labels.as_array().context("Invalid labels")?;
    let people = people.as_array().context("Invalid assignees")?;
    let query = input["query"].as_str().unwrap_or_default().to_lowercase();
    let matches = |name: &Value| {
        name.as_str()
            .is_some_and(|v| v.to_lowercase().contains(&query))
    };
    let assignees = people
        .iter()
        .filter(|u| matches(&u["login"]))
        .filter_map(|v| {
            let mut person = actor(v)?;
            person["id"] = v["login"].clone();
            Some(person)
        })
        .collect::<Vec<_>>();
    Ok(
        json!({"labels":labels.iter().filter(|l|matches(&l["name"])).map(label).collect::<Vec<_>>(),
        "assignees":assignees,"assigneeSearch":false,"truncated":labels.len()==100||people.len()==100}),
    )
}

async fn search(
    repo: &Repo<'_>,
    name: &str,
    input: &Value,
    viewer: &str,
    limit: u64,
    page: u64,
) -> Result<(Vec<Value>, bool)> {
    let mut terms = vec!["is:issue".into(), format!("repo:{name}")];
    if let Some(query) = input["query"].as_str() {
        ensure!(query.len() <= 800, "Search too long");
        terms.push(query.to_owned());
    }
    match required(input, "state")? {
        "all" => {}
        "open" | "closed" => terms.push(format!("is:{}", input["state"].as_str().unwrap())),
        _ => bail!("Invalid state"),
    }
    match input["involvement"].as_str().unwrap_or("all") {
        "assigned" => terms.push(format!("assignee:{viewer}")),
        "authored" => terms.push(format!("author:{viewer}")),
        "mentioned" => terms.push(format!("mentions:{viewer}")),
        "all" => {}
        _ => bail!("Invalid involvement"),
    }
    if let Some(a) = input["assignee"].as_str() {
        terms.push(format!("assignee:{a}"))
    }
    for label in input["labels"].as_array().into_iter().flatten() {
        terms.push(format!(
            "label:\"{}\"",
            label.as_str().context("Label")?.replace('"', "")
        ));
    }
    let sort = if input["sort"] == "created" {
        "created"
    } else {
        "updated"
    };
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("q", &terms.join(" "))
        .finish();
    let data = api(
        repo,
        &format!("search/issues?{query}&sort={sort}&order=desc&per_page={limit}&page={page}"),
    )
    .await?;
    let rows = data["items"].as_array().context("Invalid search results")?;
    let hits = rows
        .iter()
        .map(|v| summary(v, name))
        .collect::<Result<Vec<_>>>()?;
    let more = page * limit < data["total_count"].as_u64().unwrap_or_default().min(1000);
    Ok((hits, more))
}

async fn list(
    git: &Git,
    projects: Vec<(String, String, PathBuf)>,
    input: &Value,
    writable: bool,
) -> Result<Value> {
    let mut entries = Vec::new();
    let mut cursors = json!({});
    let mut errors = vec![];
    let mut scopes = vec![];
    let mut viewers = json!({});
    let mut names = std::collections::HashSet::new();
    let limit = input["limit"].as_u64().unwrap_or(30).clamp(1, 100);
    for (id, title, cwd) in projects {
        if input["excludeProjectIds"]
            .as_array()
            .is_some_and(|ids| ids.iter().any(|v| v == &id))
        {
            continue;
        }
        let repo = Repo {
            git,
            cwd: &cwd,
            base: None,
        };
        let Ok(name) = repo.github_repo().await else {
            continue;
        };
        if !names.insert(name.to_lowercase()) {
            continue;
        }
        scopes.push(json!({"tracker":"github","host":"github.com","scope":name,"projectId":id}));
        let cursor = format!("github.com {name}");
        if input["cursors"]
            .as_object()
            .is_some_and(|cursors| !cursors.is_empty() && !cursors.contains_key(&cursor))
        {
            continue;
        }
        let page = input["cursors"][&cursor]
            .as_str()
            .unwrap_or("1")
            .parse::<u64>()?;
        ensure!((1..=1000).contains(&page), "Invalid cursor");
        if input["involvement"].as_str().unwrap_or("all") != "all"
            && viewers["github.com"].is_null()
        {
            viewers["github.com"] = api(&repo, "user").await?["login"].clone();
        }
        let viewer = viewers["github.com"].as_str().unwrap_or_default();
        match search(&repo,&name,input,viewer,limit,page).await{
            Err(_)=>errors.push(json!({"projectId":id,"projectTitle":title,"message":"Could not read GitHub issues."})),
            Ok((rows,more))=>{
                if more{cursors[cursor]=json!((page+1).to_string())}
                for mut row in rows {
                    row["projectId"]=json!(id);
                    row["projectTitle"]=json!(title);
                    entries.push(row);
                }
            }
        }
    }
    let sort = if input["sort"] == "created" {
        "createdAt"
    } else {
        "updatedAt"
    };
    entries.sort_by(|a, b| b[sort].as_str().cmp(&a[sort].as_str()));
    let trackers = if scopes.is_empty() {
        json!([])
    } else {
        json!([{"host":"github.com","tracker":"github",
        "projectCount":scopes.len(),"configured":git.github.is_some(),"capabilities":capabilities(writable),"detail":null}])
    };
    Ok(
        json!({"scopes":scopes,"trackers":trackers,"entries":entries,"errors":errors,"nextCursors":cursors,"viewers":viewers}),
    )
}

pub fn handles(tag: &str) -> bool {
    matches!(
        tag,
        "issueTrackers.list"
            | "issueTrackers.connect"
            | "issueTrackers.bindProject"
            | "issues.detail"
            | "issues.comments"
            | "issues.templates"
            | "issues.react"
            | "issues.list"
            | "issues.candidates"
            | "issues.summaries"
            | "issues.linkedThreads"
            | "issues.create"
            | "issues.comment"
            | "issues.update"
            | "issues.setState"
    )
}

pub async fn call(
    app: &App,
    access: auth::Permissions,
    tag: &str,
    input: &Value,
) -> Result<crate::rpc::ServiceReply, Value> {
    if tag.starts_with("issueTrackers.") {
        return trackers::call(app, access, tag, input).await;
    }
    let mutation = matches!(
        tag,
        "issues.create" | "issues.update" | "issues.comment" | "issues.setState" | "issues.react"
    );
    if mutation && !access.git_write {
        return Err(
            json!({"_tag":"EnvironmentAuthorizationError","requiredScope":auth::GIT_WRITE,"message":"Issue changes require source control access."}),
        );
    }
    let result=async{
        if tag=="issues.linkedThreads"{return links::query(app,input).await;}
        let owner=app.clone();
        let mut projects=tokio::task::spawn_blocking(move||project_paths(&owner.store)).await??;
        projects.retain(|(id,_,_)|input.get("projectId").is_none_or(|v|v==id));
        let writable=access.git_write&&app.git.as_ref().is_some_and(|g|g.issues_write);
        if tag=="issues.list"{
            let data=if let Some(git)=&app.git && input.get("host").is_none_or(|v|v=="github.com"){
                list(git,projects.clone(),input,writable).await?
            }else{
                json!({"scopes":[],"trackers":[],"entries":[],"errors":[],"nextCursors":{},"viewers":{}})
            };
            return match &app.trackers{
                Some(trackers)=>trackers.merge(&projects,input,data).await,
                None=>Ok(data)
            }
        }
        let (project,title,cwd)=projects.first().context("Missing project")?;
        ensure!(input["projectId"]==*project,"Missing project");
        if matches!(input["tracker"].as_str(),Some("linear"|"jira")){
            return app.trackers.as_ref().context("No issue trackers")?.read(project,title,tag,input).await;
        }
        let git=app.git.as_ref().context("Git disabled")?;
        ensure!(!mutation||writable,"Issue changes are disabled");
        ensure!(input.get("host").is_none_or(|v|v=="github.com"),"Unknown host");
        let repo=Repo{git,cwd,base:None};
        let name=repo.github_repo().await?;
        ensure!(name.eq_ignore_ascii_case(&scope(input)?),"Wrong repository");
        if tag=="issues.templates"{return extra::templates(&repo,&name).await;}
        if tag=="issues.candidates"{return candidates(&repo,&name,input).await;}
        if tag=="issues.summaries"{
            let mut entries=vec![];
            for field in input["keys"].as_array().filter(|a|a.len()<=64).context("Invalid keys")?{
                let id=key(&json!({"key":field}))?;
                let data=api(&repo,&format!("repos/{name}/issues/{id}")).await?;
                let row=summary(&data,&name)?;
                ensure!(row["key"]==id,"Wrong issue");
                entries.push(row);
            }
            return Ok(json!(entries));
        }
        let root=format!("repos/{name}/issues");
        if tag=="issues.create"{return write::submit(&repo,&name,&root,tag,input).await;}
        let id=key(input)?;
        let path=format!("{root}/{id}");
        let data=api(&repo,&path).await?;
        let mut entry=summary(&data,&name)?;
        ensure!(entry["key"]==id,"Mismatched issue");
        if tag=="issues.react"{return extra::react(&repo,&name,&data,input).await;}
        if mutation{return write::submit(&repo,&name,&path,tag,input).await;}
        if tag=="issues.comments"{return comments(&repo,&path,required(input,"cursor")?.parse()?).await;}
        let subjects = std::slice::from_ref(&data);
        let (groups, node) = match extra::groups(&repo,subjects,true).await {
            Ok(result) => result,
            Err(_) => extra::groups(&repo,subjects,false).await.unwrap_or_default(),
        };
        if let Some(id)=data["node_id"].as_str() && groups[id].is_array(){entry["reactions"]=groups[id].clone();}
        let (events, links) = timeline::parse(&node);
        let viewer=api(&repo,"user").await.ok().and_then(|v|v["login"].as_str().map(str::to_owned));
        let comments=if data["comments"]==0{Some(json!({"comments":[],"nextCursor":null}))}else{comments(&repo,&path,1).await.ok()};
        let unavailable=comments.is_none();
        let comments=comments.unwrap_or_else(||json!({"comments":[],"nextCursor":null}));
        let can_manage=writable && api(&repo,&format!("repos/{name}")).await.is_ok_and(|v|v["permissions"]["push"]==true||v["permissions"]["triage"]==true);
        let can_edit=can_manage||writable&&viewer.as_ref().is_some_and(|v|entry["author"]["login"]==*v);
        let fields=json!({"projectId":project,"projectTitle":title,"writable":writable,"capabilities":capabilities(writable),
            "viewerPermissions":{"setState":can_edit,"comment":writable,"edit":can_edit,"labels":can_manage,"assignees":can_manage},
            "states":[state("open"),state("completed"),state("not_planned")],"viewer":viewer,
            "body":data["body"].as_str().unwrap_or_default(),"comments":comments["comments"],"commentsCursor":comments["nextCursor"],
            "commentsUnavailable":unavailable,"events":events,"linkedPullRequests":links});
        entry.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
        Ok(entry)
    }.await;
    if result.is_err() && matches!(input["tracker"].as_str(), Some("linear" | "jira")) {
        return Err(
            json!({"_tag":"IssueOperationError","operation":tag,"detail":"Check the account and project binding. Linear and Jira issues are read-only."}),
        );
    }
    result.map(|reply|(reply,None)).map_err(|_:anyhow::Error|json!({"_tag":"IssueOperationError","operation":tag,
        "detail":"Check the registered repository and GitHub permissions. For updates, enable issue writes on the server."}))
}
