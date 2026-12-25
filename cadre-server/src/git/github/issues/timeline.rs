use super::*;
use std::collections::HashSet;

pub(super) const FIELDS: &str = r#"... on Issue {
  closedByPullRequestsReferences(first:100,includeClosedPrs:true) {
    pageInfo { hasNextPage endCursor }
    nodes { number title url state isDraft repository { nameWithOwner } }
  }
  timelineItems(last:100,itemTypes:[CLOSED_EVENT REOPENED_EVENT LABELED_EVENT UNLABELED_EVENT
    ASSIGNED_EVENT UNASSIGNED_EVENT RENAMED_TITLE_EVENT CROSS_REFERENCED_EVENT]) {
    nodes {
      __typename
      ... on ClosedEvent { id createdAt actor { login avatarUrl } }
      ... on ReopenedEvent { id createdAt actor { login avatarUrl } }
      ... on LabeledEvent { id createdAt actor { login avatarUrl } label { name } }
      ... on UnlabeledEvent { id createdAt actor { login avatarUrl } label { name } }
      ... on AssignedEvent { id createdAt actor { login avatarUrl } assignee { ...on User { login } ...on Bot { login } } }
      ... on UnassignedEvent { id createdAt actor { login avatarUrl } assignee { ...on User { login } ...on Bot { login } } }
      ... on RenamedTitleEvent { id createdAt actor { login avatarUrl } currentTitle }
      ... on CrossReferencedEvent {
        id createdAt actor { login avatarUrl }
        source {
          __typename
          ...on Issue { number url repository { nameWithOwner } }
          ...on PullRequest { number title url state isDraft repository { nameWithOwner } }
        }
      }
    }
  }
}"#;

// An old closing reference can fall outside the latest timeline events.
pub(super) async fn load_closing_pages(repo: &Repo<'_>, issue: &mut Value) -> Result<()> {
    let id = required(issue, "id")?.to_owned();
    let mut seen = HashSet::new();
    let connection = &mut issue["closedByPullRequestsReferences"];
    while connection["pageInfo"]["hasNextPage"] == true {
        let cursor = required(&connection["pageInfo"], "endCursor")?.to_owned();
        ensure!(seen.insert(cursor.clone()), "Repeated closing PR cursor");
        let query = "query=query($id: ID!, $cursor: String!){ node(id:$id){ ... on Issue {
            closedByPullRequestsReferences(first:100,after:$cursor,includeClosedPrs:true) {
                pageInfo { hasNextPage endCursor }
                nodes { number title url state isDraft repository { nameWithOwner } }
            }
        } } }";
        let mut response = repo
            .gh(&[
                "api",
                "--hostname",
                "github.com",
                "graphql",
                "-f",
                query,
                "-f",
                &format!("id={id}"),
                "-f",
                &format!("cursor={cursor}"),
            ])
            .await?;
        let page = &mut response["data"]["node"]["closedByPullRequestsReferences"];
        let rows = page["nodes"]
            .as_array_mut()
            .context("Missing closing pull requests")?;
        connection["nodes"]
            .as_array_mut()
            .context("Missing closing pull requests")?
            .append(rows);
        connection["pageInfo"] = page["pageInfo"].take();
    }
    Ok(())
}

fn text(v: &Value) -> Option<&str> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn reference(raw: &Value) -> Option<(&str, u64, &str)> {
    let repo = text(&raw["repository"]["nameWithOwner"])?;
    let number = raw["number"].as_u64().filter(|n| *n > 0)?;
    let url = text(&raw["url"])?.strip_prefix("https://github.com/")?;
    let path = url.split(['?', '#']).next()?;
    if !["pull", "issues"]
        .iter()
        .any(|kind| path.eq_ignore_ascii_case(&format!("{repo}/{kind}/{number}")))
    {
        return None;
    }
    Some((repo, number, raw["url"].as_str()?))
}

pub(super) fn parse(node: &Value) -> (Vec<Value>, Vec<Value>) {
    let mut links = Vec::new();
    let mut seen = HashSet::new();
    let mut link = |pr: &Value, closes: bool| -> Option<()> {
        let (repo, number, url) = reference(pr)?;
        let title = text(&pr["title"])?;
        let state = match pr["state"].as_str()? {
            "MERGED" => "merged",
            "CLOSED" => "closed",
            "OPEN" => "open",
            _ => return None,
        };
        if seen.insert((repo.to_ascii_lowercase(), number)) {
            links.push(
                json!({"repository":repo,"number":number,"title":title,"url":url,
                "state":state,"isDraft":pr["isDraft"]==true,"closesIssue":closes}),
            );
        }
        Some(())
    };
    for pr in node["closedByPullRequestsReferences"]["nodes"]
        .as_array()
        .into_iter()
        .flatten()
    {
        link(pr, true);
    }
    let events = node["timelineItems"]["nodes"].as_array().into_iter().flatten().filter_map(|row|{
        let source=&row["source"];
        let mut target=None;
        let (kind,detail)=match row["__typename"].as_str()? {
            "ClosedEvent"=>("closed",None),
            "ReopenedEvent"=>("reopened",None),
            "LabeledEvent"=>("labeled",text(&row["label"]["name"]).map(str::to_owned)),
            "UnlabeledEvent"=>("unlabeled",text(&row["label"]["name"]).map(str::to_owned)),
            "AssignedEvent"=>("assigned",text(&row["assignee"]["login"]).map(str::to_owned)),
            "UnassignedEvent"=>("unassigned",text(&row["assignee"]["login"]).map(str::to_owned)),
            "RenamedTitleEvent"=>("renamed",text(&row["currentTitle"]).map(str::to_owned)),
            "CrossReferencedEvent"=>{
                let pr=source["__typename"]=="PullRequest";
                if pr {link(source,false);}
                let detail=reference(source).map(|(repo,number,url)|{
                    target=Some(json!({"repository":repo,"number":number,"url":url,"kind":if pr {"pull-request"} else {"issue"}}));
                    format!("{repo}#{number}")
                });
                ("referenced",detail)
            }
            _=>return None,
        };
        let id = text(&row["id"])?;
        let date = text(&row["createdAt"])?;
        chrono::DateTime::parse_from_rfc3339(date).ok()?;
        let actor=text(&row["actor"]["login"]).map(|login|json!({"login":login,"name":null,"avatarUrl":text(&row["actor"]["avatarUrl"])}));
        let mut event=json!({"id":id,"actor":actor,"createdAt":date,"detail":detail,"kind":kind});
        if let Some(target)=target {event["reference"]=target;}
        Some(event)
    }).collect();
    (events, links)
}
