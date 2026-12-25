use super::*;

const ACTIVITY: &str = r#"query Activity($owner:String!,$name:String!,$n:Int!){
 viewer{login}
 repository(owner:$owner,name:$name){pullRequest(number:$n){
   author{login avatarUrl} ...Reactions
   commits(last:100){nodes{commit{oid messageHeadline committedDate}}}
   comments(last:100){totalCount pageInfo{hasPreviousPage} nodes{
     id author{login avatarUrl} createdAt lastEditedAt body url viewerCanUpdate isMinimized ...Reactions}}
   reviews(last:100){totalCount pageInfo{hasPreviousPage} nodes{
     id author{login avatarUrl} submittedAt lastEditedAt body url state isMinimized}}
   reviewThreads(first:100){pageInfo{hasNextPage} nodes{
     id path line diffSide isResolved isOutdated viewerCanResolve viewerCanUnresolve
     comments(first:10){totalCount pageInfo{hasNextPage endCursor} nodes{
       id author{login avatarUrl} createdAt lastEditedAt body url viewerCanUpdate isMinimized pullRequestReview{url}
     }}
   }}
 }}
}
fragment Reactions on Reactable {reactionGroups{content viewerHasReacted reactors{totalCount}}}"#;

const THREAD: &str = r#"query Thread($owner:String!,$name:String!,$n:Int!,$id:ID!,$after:String!){
 repository(owner:$owner,name:$name){pullRequest(number:$n){id}}
 node(id:$id){... on PullRequestReviewThread{pullRequest{id}
   comments(first:100,after:$after){pageInfo{hasNextPage endCursor} nodes{
     id author{login avatarUrl} createdAt lastEditedAt body url viewerCanUpdate isMinimized pullRequestReview{url}
   }}
 }}
}"#;

fn reactions(row: &Value) -> Vec<Value> {
    row["reactionGroups"].as_array().into_iter().flatten().filter_map(|r|{
        let count=r["reactors"]["totalCount"].as_u64().filter(|n|*n>0)?;
        let kind=match r["content"].as_str()?{
            "THUMBS_UP"=>"thumbs-up","THUMBS_DOWN"=>"thumbs-down","LAUGH"=>"laugh","HOORAY"=>"hooray",
            "CONFUSED"=>"confused","HEART"=>"heart","ROCKET"=>"rocket","EYES"=>"eyes",_=>return None,
        };
        Some(json!({"content":kind,"count":count,"actors":[],"viewerHasReacted":r["viewerHasReacted"]==true}))
    }).collect()
}

fn comment(row: &Value, kind: &str, writable: bool) -> Option<Value> {
    if row["isMinimized"] == true || row["state"] == "PENDING" {
        return None;
    }
    let created = if kind == "review" {
        row["submittedAt"].as_str()?
    } else {
        row["createdAt"].as_str()?
    };
    let mut note = json!({"id":row["id"],"body":row["body"],"author":read::actor(&row["author"]),
        "url":row["url"],"createdAt":created,"editedAt":row["lastEditedAt"],
        "canEdit":writable && row["viewerCanUpdate"]==true});
    if kind == "review-comment" {
        note["reviewUrl"] = row["pullRequestReview"]["url"].clone();
    } else {
        note["kind"] = json!(kind);
        note["path"] = Value::Null;
        note["reviewState"] = row["state"].clone();
    }
    if row["reactionGroups"].is_array() {
        note["reactions"] = json!(reactions(row));
    }
    Some(note)
}

fn page(data: &Value, writable: bool) -> Result<Value> {
    let rows = nodes(data)?;
    let notes = rows
        .iter()
        .filter_map(|r| comment(r, "review-comment", writable))
        .collect::<Vec<_>>();
    let next = if data["pageInfo"]["hasNextPage"] == true {
        Some(required(&data["pageInfo"], "endCursor")?)
    } else {
        None
    };
    Ok(json!({"comments":notes,"nextCursor":next,"hiddenCount":rows.len()-notes.len()}))
}

impl Pull<'_> {
    pub(super) async fn thread(&self, input: &Value, writable: bool) -> Result<Value> {
        let data = self
            .query(
                THREAD,
                json!({"id":required(input,"threadId")?,"after":required(input,"cursor")?}),
            )
            .await?;
        let id = required(&data["repository"]["pullRequest"], "id")?;
        ensure!(
            data["node"]["pullRequest"]["id"] == id,
            "Thread belongs to another pull request"
        );
        page(&data["node"]["comments"], writable)
    }

    pub(super) async fn activity(&self, writable: bool) -> Result<Value> {
        let data = self.query(ACTIVITY, json!({})).await?;
        let pr = &data["repository"]["pullRequest"];
        let mut comments = vec![];
        let mut total = 0;
        let mut truncated = false;
        for (key, kind) in [("comments", "issue-comment"), ("reviews", "review")] {
            let list = &pr[key];
            let rows = nodes(list)?;
            comments.extend(rows.iter().filter_map(|row| comment(row, kind, writable)));
            total += list["totalCount"].as_u64().unwrap_or(rows.len() as u64);
            truncated |= list["pageInfo"]["hasPreviousPage"] == true;
        }
        comments.sort_by(|a, b| a["createdAt"].as_str().cmp(&b["createdAt"].as_str()));
        let commits = nodes(&pr["commits"])?
            .iter()
            .map(|v| &v["commit"])
            .collect::<Vec<_>>();
        let mut threads = vec![];
        for thread in nodes(&pr["reviewThreads"])? {
            let notes = page(&thread["comments"], writable)?;
            let resolved = thread["isResolved"] == true;
            let can_resolve = if resolved {
                "viewerCanUnresolve"
            } else {
                "viewerCanResolve"
            };
            let mut item = json!({"id":thread["id"],"path":thread["path"],"line":thread["line"],
                "side":if thread["diffSide"]=="LEFT" {"left"} else {"right"},
                "comments":notes["comments"],"isResolved":resolved,"isOutdated":thread["isOutdated"]==true,
                "commentCount":thread["comments"]["totalCount"],"canResolve":writable && thread[can_resolve]==true});
            if notes["nextCursor"].is_string() {
                item["nextCommentsCursor"] = notes["nextCursor"].clone();
            }
            threads.push(item);
        }
        Ok(
            json!({"comments":comments,"commentCount":total,"commentsTruncated":truncated,
            "reviewThreadsTruncated":pr["reviewThreads"]["pageInfo"]["hasNextPage"]==true,"reviewThreads":threads,
            "author":read::actor(&pr["author"]),"commits":commits,"reactions":reactions(pr)}),
        )
    }
}
