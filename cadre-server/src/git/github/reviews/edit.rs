use super::*;

const TARGET: &str = r#"query Target($owner:String!,$name:String!,$n:Int!,$id:ID!){
 repository(owner:$owner,name:$name){pullRequest(number:$n){id headRefOid}}
 node(id:$id){__typename id
   ... on IssueComment{issuePr:pullRequest{id}}
   ... on PullRequestReviewComment{reviewPr:pullRequest{id}}
   ... on PullRequestReview{verdictPr:pullRequest{id}}
   ... on PullRequestReviewThread{threadPr:pullRequest{id}}
 }
}"#;
const PULL: &str = r#"query Pull($owner:String!,$name:String!,$n:Int!){
 repository(owner:$owner,name:$name){pullRequest(number:$n){id headRefOid}}
}"#;

fn boolean(v: &Value, key: &str) -> Result<bool> {
    v[key].as_bool().context("Expected boolean")
}
fn body(v: &Value, empty: bool) -> Result<&str> {
    let s = v["body"].as_str().context("Expected body")?;
    ensure!(
        (empty || !s.trim().is_empty()) && s.encode_utf16().count() <= 65536,
        "Invalid body"
    );
    Ok(s)
}
fn batch<'a>(v: &'a Value, key: &str) -> Result<&'a [Value]> {
    Ok(v[key]
        .as_array()
        .filter(|rows| (1..=25).contains(&rows.len()))
        .context("Expected 1-25 changes")?)
}
fn position(p: &Value) -> Result<(&'static str, u64)> {
    let left = match required(p, "kind")? {
        "added" => false,
        "deleted" => true,
        "context" => match required(p, "side")? {
            "left" => true,
            "right" => false,
            _ => bail!("Invalid side"),
        },
        _ => bail!("Invalid review position"),
    };
    let line = p[if left { "oldLine" } else { "newLine" }]
        .as_u64()
        .filter(|i| *i > 0)
        .context("Invalid line")?;
    Ok((if left { "LEFT" } else { "RIGHT" }, line))
}

fn submission(input: &Value, head: &str) -> Result<Value> {
    ensure!(
        input.get("expectedHeadSha").is_none_or(|v| v == head),
        "Pull request changed"
    );
    let event = match required(input, "verdict")? {
        "approve" => "APPROVE",
        "comment" => "COMMENT",
        "request-changes" => "REQUEST_CHANGES",
        _ => bail!("Unknown verdict"),
    };
    let mut comments = vec![];
    for note in input["comments"]
        .as_array()
        .context("Missing review comments")?
    {
        let (side, line) = position(&note["position"])?;
        let mut item =
            json!({"body":body(note,false)?,"path":required(note,"path")?,"line":line,"side":side});
        if let Some(start) = note.get("startPosition") {
            let (first, number) = position(start)?;
            ensure!(first == side && number <= line, "Invalid review range");
            if number < line {
                item["start_side"] = json!(first);
                item["start_line"] = json!(number);
            }
        }
        comments.push(item)
    }
    let text = body(input, true)?;
    ensure!(
        event == "APPROVE"
            || !text.trim().is_empty()
            || (event == "COMMENT" && !comments.is_empty()),
        "Missing review message"
    );
    Ok(json!({"event":event,"commit_id":head,"body":text,"comments":comments}))
}

impl Pull<'_> {
    async fn target(&self, tag: &str, input: &Value) -> Result<Value> {
        let kind = match tag {
            "pullRequests.replyToThread" | "pullRequests.setThreadResolution" => {
                Some(("threadId", "PullRequestReviewThread"))
            }
            "pullRequests.updateComment" => Some((
                "commentId",
                match required(input, "kind")? {
                    "issue-comment" => "IssueComment",
                    "review-comment" => "PullRequestReviewComment",
                    _ => bail!("Invalid comment kind"),
                },
            )),
            "pullRequests.setReaction" if input.get("subjectId").is_some() => {
                Some(("subjectId", ""))
            }
            _ => None,
        };
        let Some((field, expected)) = kind else {
            return Ok(self.query(PULL, json!({})).await?["repository"]["pullRequest"].take());
        };
        // Global node IDs are not scoped to the registered checkout.
        let target = required(input, field)?;
        let result = self.query(TARGET, json!({"id":target})).await?;
        let pr = &result["repository"]["pullRequest"];
        let node = &result["node"];
        let typename = required(node, "__typename")?;
        ensure!(
            node["id"] == target && (expected.is_empty() || typename == expected),
            "Invalid target"
        );
        let owner = match typename {
            "IssueComment" => &node["issuePr"],
            "PullRequestReviewComment" => &node["reviewPr"],
            "PullRequestReview" => &node["verdictPr"],
            "PullRequestReviewThread" if !expected.is_empty() => &node["threadPr"],
            "PullRequest" => node,
            _ => bail!("Unsupported target"),
        };
        ensure!(
            owner["id"] == required(pr, "id")?,
            "Target belongs to another PR"
        );
        Ok(pr.clone())
    }

    async fn labels(&self, id: &str, input: &Value) -> Result<()> {
        let labels = batch(input, "labels")?;
        let (owner, name) = self.name.split_once('/').context("Repository")?;
        let mut vars = json!({"owner":owner,"name":name});
        let mut params = String::new();
        let mut fields = String::new();
        for (idx, label) in labels.iter().enumerate() {
            ensure!(
                label.as_str().is_some_and(|s| !s.trim().is_empty()),
                "Invalid label"
            );
            vars[format!("v{idx}")] = label.clone();
            params.push_str(&format!(",$v{idx}:String!"));
            fields.push_str(&format!("l{idx}:label(name:$v{idx}){{id}} "));
        }
        let lookup = format!(
            "query Labels($owner:String!,$name:String!{params}){{ repository(owner:$owner,name:$name){{{fields}}}}}"
        );
        let result = self.graphql(&lookup, vars).await?;
        let ids = (0..labels.len())
            .map(|i| required(&result["repository"][format!("l{i}")], "id"))
            .collect::<Result<Vec<_>>>()?;
        let query = if boolean(input, "applied")? {
            "mutation Apply($id:ID!,$ids:[ID!]!){result:addLabelsToLabelable(input:{labelableId:$id,labelIds:$ids}){clientMutationId}}"
        } else {
            "mutation Remove($id:ID!,$ids:[ID!]!){result:removeLabelsFromLabelable(input:{labelableId:$id,labelIds:$ids}){clientMutationId}}"
        };
        self.mutate(query, json!({"id":id,"ids":ids})).await
    }

    async fn set_files(&self, id: &str, input: &Value) -> Result<()> {
        let files = input["files"]
            .as_array()
            .filter(|f| f.len() <= 500)
            .context("Invalid files")?;
        if files.is_empty() {
            return Ok(());
        }
        let mut params = String::new();
        let mut fields = String::new();
        let mut vars = json!({"id":id});
        for (index, item) in files.iter().enumerate() {
            let path = item["path"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 4096)
                .context("Invalid path")?;
            let op = if boolean(item, "viewed")? {
                "markFileAsViewed"
            } else {
                "unmarkFileAsViewed"
            };
            params.push_str(&format!(",$f{index}:String!"));
            fields.push_str(&format!(
                "f{index}:{op}(input:{{pullRequestId:$id,path:$f{index}}}){{clientMutationId}} "
            ));
            vars[format!("f{index}")] = json!(path);
        }
        let query = format!("mutation ViewedFiles($id:ID!{params}){{{fields}}}");
        let result = self.graphql(&query, vars).await?;
        ensure!(
            (0..files.len()).all(|i| result[format!("f{i}")].is_object()),
            "Incomplete viewed file updates"
        );
        Ok(())
    }

    pub(super) async fn action(&self, input: &Value) -> Result<Value> {
        ensure!(
            [
                "stackNumber",
                "expectedStackHeads",
                "mergeMethod",
                "updateMethod"
            ]
            .iter()
            .all(|k| input.get(k).is_none()),
            "Invalid action parameters"
        );
        let field = match required(input, "action")? {
            "close" => "closePullRequest",
            "reopen" => "reopenPullRequest",
            "ready" => "markPullRequestReadyForReview",
            "draft" => "convertPullRequestToDraft",
            _ => bail!("Unsupported PR action"),
        };
        let current = self.target("pullRequests.runAction", input).await?;
        ensure!(
            input
                .get("expectedHeadSha")
                .is_none_or(|v| v.is_string() && v == &current["headRefOid"]),
            "PR head changed"
        );
        let query = format!(
            "mutation State($id:ID!){{result:{field}(input:{{pullRequestId:$id}}){{pullRequest{{number title url state isDraft headRefName baseRefName headRefOid updatedAt closedAt mergedAt}}}}}}"
        );
        let data = self
            .graphql(&query, json!({"id":required(&current,"id")?}))
            .await?;
        let pr = &data["result"]["pullRequest"];
        ensure!(pr["number"] == self.n, "Unexpected PR");
        if input["replyWithSummary"] != true {
            return Ok(Value::Null);
        }
        let mut entry = summary(pr, self.name)?;
        for key in ["updatedAt", "closedAt", "mergedAt", "isDraft"] {
            entry[key] = pr[key].clone();
        }
        entry["projectId"] = input["projectId"].clone();
        entry["provider"] = json!("github");
        entry["repository"] = json!(self.name);
        entry["headSha"] = pr["headRefOid"].clone();
        Ok(entry)
    }

    pub(super) async fn edit(&self, tag: &str, input: &Value) -> Result<()> {
        let pr = self.target(tag, input).await?;
        let id = required(&pr, "id")?;
        match tag {
            "pullRequests.comment"=>self.mutate(
                "mutation Comment($id:ID!,$body:String!){result:addComment(input:{subjectId:$id,body:$body}){clientMutationId}}",
                json!({"id":id,"body":body(input,false)?})).await?,
            "pullRequests.update"=>{
                let mut patch=json!({"pullRequestId":id});
                if input.get("title").is_some() {
                    let title=required(input,"title")?;
                    ensure!(title.encode_utf16().count()<=1024,"Title too long");
                    patch["title"]=json!(title);
                }
                if input.get("body").is_some(){patch["body"]=json!(body(input,true)?);}
                if input.get("maintainerCanModify").is_some(){patch["maintainerCanModify"]=json!(boolean(input,"maintainerCanModify")?);}
                ensure!(patch.as_object().is_some_and(|fields|fields.len()>1),"Empty update");
                self.mutate("mutation Update($patch:UpdatePullRequestInput!){result:updatePullRequest(input:$patch){pullRequest{id}}}",json!({"patch":patch})).await?
            }
            "pullRequests.updateComment"=>{
                let query=if input["kind"]=="issue-comment"{
                    "mutation EditNote($id:ID!,$body:String!){result:updateIssueComment(input:{id:$id,body:$body}){issueComment{id}}}"
                }else{
                    "mutation EditReview($id:ID!,$body:String!){result:updatePullRequestReviewComment(input:{pullRequestReviewCommentId:$id,body:$body}){pullRequestReviewComment{id}}}"
                };
                self.mutate(query,json!({"id":input["commentId"],"body":body(input,false)?})).await?
            }
            "pullRequests.submitReview"=>{
                let payload=submission(input,required(&pr,"headRefOid")?)?;
                post(self.repo,&format!("repos/{}/pulls/{}/reviews",self.name,self.n),"POST",&payload).await?;
            }
            "pullRequests.requestReviewers"=>{
                let method=if boolean(input,"requested")?{"POST"}else{"DELETE"};
                let mut users=Vec::new();
                let mut teams=Vec::new();
                for r in batch(input,"reviewers")?{
                    let reviewers=match required(r,"kind")?{"team"=>&mut teams,"user"=>&mut users,_=>bail!("Invalid reviewer")};
                    reviewers.push(required(r,"id")?);
                }
                post(self.repo,&format!("repos/{}/pulls/{}/requested_reviewers",self.name,self.n),method,
                    &json!({"reviewers":users,"team_reviewers":teams})).await?;
            }
            "pullRequests.replyToThread"=>self.mutate(
                "mutation Reply($id:ID!,$body:String!){result:addPullRequestReviewThreadReply(input:{pullRequestReviewThreadId:$id,body:$body}){comment{id}}}",
                json!({"id":input["threadId"],"body":body(input,false)?})).await?,
            "pullRequests.setThreadResolution"=>{
                let query=if boolean(input,"resolved")?{
                    "mutation Resolve($id:ID!){result:resolveReviewThread(input:{threadId:$id}){thread{isResolved}}}"
                }else{
                    "mutation Unresolve($id:ID!){result:unresolveReviewThread(input:{threadId:$id}){thread{isResolved}}}"
                };
                self.mutate(query,json!({"id":input["threadId"]})).await?
            }
            "pullRequests.setReaction"=>{
                let query=if boolean(input,"reacted")?{
                    "mutation React($id:ID!,$kind:ReactionContent!){result:addReaction(input:{subjectId:$id,content:$kind}){reaction{content}}}"
                }else{
                    "mutation Unreact($id:ID!,$kind:ReactionContent!){result:removeReaction(input:{subjectId:$id,content:$kind}){reaction{content}}}"
                };
                let content=required(input,"content")?;
                ensure!(matches!(content,"thumbs-up"|"thumbs-down"|"heart"|"hooray"|"rocket"|"laugh"|"eyes"|"confused"),"Invalid reaction");
                self.mutate(query,json!({"id":input["subjectId"].as_str().unwrap_or(id),"kind":content.to_ascii_uppercase().replace('-',"_")})).await?
            }
            "pullRequests.setFilesViewed"=>self.set_files(id,input).await?,
            "pullRequests.setLabels"=>self.labels(id,input).await?,
            _=>bail!("Unsupported action")
        };
        Ok(())
    }
}
