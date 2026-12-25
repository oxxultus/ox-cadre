use super::*;
mod activity;
mod diff;
mod edit;

pub(in crate::git) fn writes(tag: &str) -> bool {
    matches!(
        tag,
        "pullRequests.runAction"
            | "pullRequests.comment"
            | "pullRequests.update"
            | "pullRequests.updateComment"
            | "pullRequests.submitReview"
            | "pullRequests.replyToThread"
            | "pullRequests.setThreadResolution"
            | "pullRequests.setReaction"
            | "pullRequests.setFilesViewed"
            | "pullRequests.requestReviewers"
            | "pullRequests.setLabels"
    )
}
pub(in crate::git) fn handles(tag: &str) -> bool {
    writes(tag)
        || matches!(
            tag,
            "pullRequests.activity"
                | "pullRequests.filesViewed"
                | "pullRequests.diffFileContents"
                | "pullRequests.diff"
                | "pullRequests.threadComments"
                | "pullRequests.reviewerCandidates"
        )
}

struct Pull<'a> {
    repo: &'a Repo<'a>,
    name: &'a str,
    n: u64,
}

impl Pull<'_> {
    async fn graphql(&self, query: &str, variables: Value) -> Result<Value> {
        let bytes = post(
            self.repo,
            "graphql",
            "POST",
            &json!({"query":query,"variables":variables}),
        )
        .await?;
        let mut result: Value = serde_json::from_slice(&bytes)?;
        ensure!(
            result.get("errors").is_none() && result["data"].is_object(),
            "Invalid GitHub response"
        );
        Ok(result["data"].take())
    }

    async fn query(&self, query: &str, mut vars: Value) -> Result<Value> {
        let (owner, name) = self.name.split_once('/').context("Invalid repository")?;
        vars["owner"] = json!(owner);
        vars["name"] = json!(name);
        vars["n"] = json!(self.n);
        let data = self.graphql(query, vars).await?;
        ensure!(
            data["repository"]["pullRequest"].is_object(),
            "Missing pull request"
        );
        Ok(data)
    }
    async fn mutate(&self, query: &str, vars: Value) -> Result<()> {
        let data = self.graphql(query, vars).await?;
        ensure!(data["result"].is_object(), "Missing mutation result");
        Ok(())
    }

    async fn files(&self) -> Result<Value> {
        let mut files = vec![];
        let mut cursor = Value::Null;
        for _ in 0..30 {
            let data=self.query(r#"query Viewed($owner:String!,$name:String!,$n:Int!,$after:String) {
              repository(owner:$owner,name:$name){pullRequest(number:$n){
                files(first:100,after:$after){pageInfo{hasNextPage endCursor} nodes{path viewerViewedState}}
              }}}"#,json!({"after":cursor})).await?;
            let page = &data["repository"]["pullRequest"]["files"];
            for file in nodes(page)? {
                let state = match file["viewerViewedState"].as_str() {
                    Some("VIEWED") => "viewed",
                    Some("DISMISSED") => "dismissed",
                    Some("UNVIEWED") => "unviewed",
                    _ => continue,
                };
                files.push(json!({"path":file["path"],"state":state}));
            }
            if page["pageInfo"]["hasNextPage"] != true {
                return Ok(json!({"files":files,"truncated":false}));
            }
            cursor = json!(required(&page["pageInfo"], "endCursor")?);
        }
        Ok(json!({"files":files,"truncated":true}))
    }

    async fn candidates(&self, input: &Value) -> Result<Value> {
        let data=self.query(r#"query Candidates($owner:String!,$name:String!,$n:Int!,$search:String){
          repository(owner:$owner,name:$name){
            assignableUsers(first:100,query:$search){pageInfo{hasNextPage} nodes{login name avatarUrl}}
            pullRequest(number:$n){author{login} reviewRequests(first:100){nodes{requestedReviewer{... on User{login}}}}}
          }}"#,json!({"search":input["query"]})).await?;
        let repo = &data["repository"];
        let pr = &repo["pullRequest"];
        let users = &repo["assignableUsers"];
        let requests = nodes(&pr["reviewRequests"])?;
        let candidates = nodes(users)?
            .iter()
            .filter(|u| u["login"] != pr["author"]["login"])
            .filter_map(|u| {
                let mut candidate = read::actor(u)?;
                candidate["id"] = u["login"].clone();
                candidate["kind"] = json!("user");
                candidate["isRequested"] = json!(
                    requests
                        .iter()
                        .any(|r| r["requestedReviewer"]["login"] == u["login"])
                );
                Some(candidate)
            })
            .collect::<Vec<_>>();
        Ok(json!({"candidates":candidates,"truncated":users["pageInfo"]["hasNextPage"]==true}))
    }
}

fn nodes(page: &Value) -> Result<&[Value]> {
    Ok(page["nodes"].as_array().context("Missing nodes")?)
}

pub(super) async fn capabilities(
    repo: &Repo<'_>,
    name: &str,
    n: u64,
    pr: &mut Value,
    writable: bool,
) {
    let pull = Pull { repo, name, n };
    let permissions = if writable {
        pull.query(
            r#"query Permissions($owner:String!,$name:String!,$n:Int!){
      viewer{login} repository(owner:$owner,name:$name){viewerPermission
      pullRequest(number:$n){viewerCanUpdate viewerCanLabel viewerCanClose viewerCanReopen locked viewerDidAuthor}}}"#,
            json!({}),
        )
        .await
        .ok()
    } else {
        None
    };
    let data = permissions.as_ref().unwrap_or(&Value::Null);
    let info = &data["repository"]["pullRequest"];
    if data["viewer"]["login"].is_string() {
        pr["viewer"] = data["viewer"]["login"].clone();
    }
    let comment = info["locked"] == false || info["viewerCanUpdate"] == true;
    let update = info["viewerCanUpdate"] == true;
    let write = matches!(
        data["repository"]["viewerPermission"].as_str(),
        Some("ADMIN" | "MAINTAIN" | "WRITE")
    );
    let open = pr["state"] == "open";
    let verdicts = if !comment || !open {
        json!([])
    } else if info["viewerDidAuthor"] == true {
        json!(["comment"])
    } else {
        json!(["comment", "approve", "request-changes"])
    };
    let mut actions = Vec::new();
    if open && info["viewerCanClose"] == true {
        actions.push("close");
    }
    if pr["state"] == "closed" && info["viewerCanReopen"] == true {
        actions.push("reopen");
    }
    if open && (update || write) {
        actions.push(if pr["isDraft"] == true {
            "ready"
        } else {
            "draft"
        });
    }
    let supported = if writable {
        json!(["close", "reopen", "draft", "ready"])
    } else {
        json!([])
    };
    let mut features = json!({"diff":true,"comment":writable,"actions":supported,"mergeMethods":[],"search":true,
        "review":{"inlineComment":writable,"rangeComment":writable,"reply":writable,"resolve":writable,"verdicts":verdicts},
        "reviewers":{"request":writable,"listCandidates":true,"searchCandidates":true},
        "reactions":writable,"labels":writable,"edit":{"changeRequest":writable,"comment":writable}});
    if writable {
        features["viewedFiles"] = json!("host");
    }
    pr["capabilities"] = features;
    pr["viewerPermissions"] = json!({"actions":actions,"comment":comment,"resolve":update || write,
      "verdicts":verdicts,"requestReviewers":open && (update||write),"labels":info["viewerCanLabel"]==true,"editChangeRequest":update});
}

pub(super) async fn request(
    repo: &Repo<'_>,
    name: &str,
    n: u64,
    tag: &str,
    input: &Value,
    writable: bool,
) -> Result<Value> {
    let pull = Pull { repo, name, n };
    match tag {
        "pullRequests.diff" => pull.diff(input).await,
        "pullRequests.diffFileContents" => pull.contents(input).await,
        "pullRequests.activity" => pull.activity(writable).await,
        "pullRequests.threadComments" => pull.thread(input, writable).await,
        "pullRequests.reviewerCandidates" => pull.candidates(input).await,
        "pullRequests.filesViewed" => pull.files().await,
        "pullRequests.runAction" if writable => pull.action(input).await,
        _ if writable && writes(tag) => {
            pull.edit(tag, input).await?;
            Ok(Value::Null)
        }
        _ => bail!("Unsupported PR operation"),
    }
}
