use super::*;

const TEMPLATES: &str = "query=query($owner:String!,$name:String!){repository(owner:$owner,name:$name){issueTemplates{filename name about title body assignees(first:25){nodes{login}} labels(first:50){nodes{name}}} templateDirectory:object(expression:\"HEAD:.github/ISSUE_TEMPLATE\"){...on Tree{entries{name object{...on Blob{text isTruncated}}}}}}}";

pub(super) async fn templates(repo: &Repo<'_>, name: &str) -> Result<Value> {
    let (owner, project) = name.split_once('/').context("Missing repository")?;
    let data = repo
        .gh(&[
            "api",
            "--hostname",
            "github.com",
            "graphql",
            "-f",
            TEMPLATES,
            "-f",
            &format!("owner={owner}"),
            "-f",
            &format!("name={project}"),
        ])
        .await?;
    let repo = &data["data"]["repository"];
    ensure!(repo.is_object(), "Unknown repository");
    let mut templates = vec![];
    for template in repo["issueTemplates"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| !t.is_null())
    {
        let strings = |key: &str, field: &str| {
            template[key]["nodes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|node| node[field].as_str())
                .collect::<Vec<_>>()
        };
        templates.push(json!({"key":required(template,"filename")?,"name":required(template,"name")?,
         "about":template["about"].as_str().unwrap_or_default(),"title":template["title"].as_str().unwrap_or_default(),
         "body":template["body"].as_str().unwrap_or_default(),"labels":strings("labels","name"),"assignees":strings("assignees","login")}));
    }
    let mut blank = true;
    let mut external = vec![];
    for row in repo["templateDirectory"]["entries"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let file = required(row, "name")?;
        if !file.ends_with(".yml") && !file.ends_with(".yaml") {
            continue;
        }
        let source = row["object"]["text"].as_str().unwrap_or_default();
        let scalar = |key: &str| {
            source
                .lines()
                .find_map(|line| line.strip_prefix(key))
                .map(|s| s.trim().trim_matches(['\'', '"']))
                .filter(|s| !s.is_empty())
        };
        if matches!(file, "config.yml" | "config.yaml") {
            blank = scalar("blank_issues_enabled:")
                .is_none_or(|s| s.split('#').next().unwrap_or("").trim() != "false");
            continue;
        }
        if templates.iter().any(|t| t["key"] == file) {
            continue;
        }
        let mut url = url::Url::parse(&format!("https://github.com/{name}/issues/new"))?;
        url.query_pairs_mut().append_pair("template", file);
        external.push(json!({"name":scalar("name:").unwrap_or(file),"about":scalar("description:").unwrap_or_default(),"url":url.as_str()}));
    }
    Ok(json!({"templates":templates,"externalTemplates":external,"blankIssuesEnabled":blank}))
}

const REACTIONS: [(&str, &str); 8] = [
    ("thumbs-up", "THUMBS_UP"),
    ("thumbs-down", "THUMBS_DOWN"),
    ("laugh", "LAUGH"),
    ("hooray", "HOORAY"),
    ("confused", "CONFUSED"),
    ("heart", "HEART"),
    ("rocket", "ROCKET"),
    ("eyes", "EYES"),
];

pub(super) async fn groups(
    repo: &Repo<'_>,
    rows: &[Value],
    detail: bool,
) -> Result<(Value, Value)> {
    let ids: Vec<_> = rows
        .iter()
        .filter_map(|row| row["node_id"].as_str())
        .collect();
    if ids.is_empty() {
        return Ok((json!({}), Value::Null));
    }
    ensure!(ids.len() <= 51, "Too many reaction subjects");
    let query = format!(
        "query=query{{viewer{{login}} nodes(ids:{}){{id {fields} ...on Reactable{{reactionGroups{{content viewerHasReacted reactors(first:10){{totalCount nodes{{...on User{{login}}}}}}}}}}}}}}",
        serde_json::to_string(&ids)?,
        fields = if detail { timeline::FIELDS } else { "" }
    );
    let mut data = repo
        .gh(&["api", "--hostname", "github.com", "graphql", "-f", &query])
        .await?;
    let viewer = &data["data"]["viewer"]["login"];
    let mut result = json!({});
    for node in data["data"]["nodes"]
        .as_array()
        .context("Missing reactions")?
        .iter()
        .filter(|n| !n.is_null())
    {
        let groups=node["reactionGroups"].as_array().into_iter().flatten().filter_map(|row|{
            let (key,_)=REACTIONS.iter().find(|(_,name)|row["content"]==*name)?;
            let count=row["reactors"]["totalCount"].as_u64().filter(|n|*n>0)?;
            let actors:Vec<_>=row["reactors"]["nodes"].as_array().into_iter().flatten().filter(|u|u["login"]!=*viewer).filter_map(|u|u["login"].as_str()).collect();
            Some(json!({"content":key,"count":count,"viewerHasReacted":row["viewerHasReacted"]==true,"actors":actors}))
        }).collect::<Vec<_>>();
        result[required(node, "id")?] = json!(groups);
    }
    let issue = if detail && data["data"]["nodes"][0]["id"] == ids[0] {
        let mut issue = data["data"]["nodes"][0].take();
        if timeline::load_closing_pages(repo, &mut issue)
            .await
            .is_err()
        {
            eprintln!("Could not load all closing pull requests. Showing available results.");
        }
        issue
    } else {
        Value::Null
    };
    Ok((result, issue))
}

pub(super) async fn react(
    repo: &Repo<'_>,
    name: &str,
    issue: &Value,
    input: &Value,
) -> Result<Value> {
    let subject = if let Some(id) = input.get("subjectId") {
        let id = id.as_str().context("Invalid comment")?.parse::<u64>()?;
        let comment = api(repo, &format!("repos/{name}/issues/comments/{id}")).await?;
        ensure!(
            comment["id"] == id
                && required(&comment, "issue_url")?.eq_ignore_ascii_case(&format!(
                    "https://api.github.com/repos/{name}/issues/{}",
                    key(input)?
                )),
            "Comment does not belong to this issue"
        );
        required(&comment, "node_id")?.to_owned()
    } else {
        required(issue, "node_id")?.to_owned()
    };
    let (_, content) = REACTIONS
        .iter()
        .find(|(key, _)| input["content"] == *key)
        .context("Unknown reaction")?;
    let add = input["reacted"].as_bool().context("Missing state")?;
    let action = if add { "addReaction" } else { "removeReaction" };
    let query = format!(
        "query=mutation($id:ID!){{{action}(input:{{subjectId:$id,content:{content}}}){{subject{{id}}}}}}"
    );
    let data = repo
        .gh(&[
            "api",
            "--hostname",
            "github.com",
            "graphql",
            "-f",
            &query,
            "-f",
            &format!("id={subject}"),
        ])
        .await?;
    ensure!(
        data["data"][action]["subject"]["id"] == subject,
        "Reaction unsuccessful"
    );
    Ok(Value::Null)
}
