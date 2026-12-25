use super::*;
use reqwest::Method;
use std::collections::HashSet;

const LINEAR_FIELDS: &str = "identifier title url createdAt updatedAt completedAt canceledAt state {name type} team {key} creator {id name displayName avatarUrl} assignee {id name displayName avatarUrl} labels {nodes{name color}}";
const JIRA_FIELDS: &str =
    "summary,creator,reporter,assignee,labels,created,updated,status,resolutiondate,comment";
mod history;
fn caps(tracker: &str) -> Value {
    json!({"create":false,"edit":false,"comment":false,"labels":false,"assignees":false,
    "reactions":false,"templates":false,"linkedPullRequests":tracker=="linear","events":true,"search":true})
}
fn quote(text: &str) -> Result<String> {
    ensure!(
        text.len() <= 1024 && !text.contains(char::is_control),
        "Invalid query"
    );
    Ok(format!(
        "\"{}\"",
        text.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}
fn actor(v: &Value) -> Option<Value> {
    let login = string(v, "displayName")
        .or_else(|_| string(v, "accountId"))
        .or_else(|_| string(v, "id"))
        .ok()?;
    let avatar = v.get("avatarUrl").unwrap_or(&v["avatarUrls"]["48x48"]);
    Some(
        json!({"login":login,"avatarUrl":avatar,"name":v.get("name").unwrap_or(&v["displayName"]),"isBot":v["accountType"]=="app"}),
    )
}
fn iso(v: &Value) -> Result<String> {
    let text = v.as_str().context("Missing timestamp")?;
    let dt = chrono::DateTime::parse_from_rfc3339(text)
        .or_else(|_| chrono::DateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f%z"))?;
    Ok(dt
        .to_utc()
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}
fn text(doc: &Value, out: &mut String) {
    if let Some(s) = doc["text"].as_str() {
        out.push_str(s)
    }
    if let Some(children) = doc["content"].as_array() {
        for child in children {
            text(child, out);
        }
    }
    if matches!(
        doc["type"].as_str(),
        Some("paragraph" | "heading" | "hardBreak" | "codeBlock")
    ) {
        out.push('\n')
    }
}
fn body(v: &Value) -> String {
    if let Some(s) = v.as_str() {
        return s.to_owned();
    }
    let mut out = String::new();
    text(v, &mut out);
    out.trim().to_string()
}
pub(in crate::git::github::issues) fn valid_key(scope: &str, id: &str) -> bool {
    id.rsplit_once('-').is_some_and(|(team, key)| {
        team.eq_ignore_ascii_case(scope)
            && key.len() <= 16
            && !key.is_empty()
            && key.bytes().all(|c| c.is_ascii_digit())
    })
}
fn linear_filter(scope: &str, input: &Value, viewer: &str) -> Value {
    let mut filter = json!({"team":{"key":{"eq":scope}}});
    if input["state"] != "all" {
        let op = if input["state"] == "closed" {
            "in"
        } else {
            "nin"
        };
        filter["state"] = json!({"type":{(op):["completed","canceled"]}});
    }
    match input["involvement"].as_str() {
        Some("assigned") => filter["assignee"] = json!({"displayName":{"eq":viewer}}),
        Some("authored") => filter["creator"] = json!({"displayName":{"eq":viewer}}),
        Some("mentioned") => filter["subscribers"] = json!({"some":{"displayName":{"eq":viewer}}}),
        _ => {}
    }
    let mut and = vec![];
    if let Some(name) = input["assignee"].as_str() {
        and.push(json!({"assignee":{"displayName":{"eq":name}}}));
    }
    for name in input["labels"].as_array().into_iter().flatten() {
        and.push(json!({"labels":{"some":{"name":{"eq":name}}}}));
    }
    if !and.is_empty() {
        filter["and"] = json!(and)
    }
    if let Some(q) = input["query"].as_str() {
        let mut or = vec![
            json!({"title":{"containsIgnoreCase":q}}),
            json!({"description":{"containsIgnoreCase":q}}),
        ];
        let number = if valid_key(scope, q) {
            q.rsplit_once('-').unwrap().1
        } else {
            q.trim_start_matches('#')
        };
        if let Ok(n) = number.parse::<u32>() {
            or.push(json!({"number":{"eq":n}}))
        }
        filter["or"] = json!(or);
    }
    filter
}
fn jql(scope: &str, input: &Value) -> Result<String> {
    let mut clauses = vec![format!("project = {}", quote(scope)?)];
    match input["state"].as_str() {
        Some("closed") => clauses.push("statusCategory = Done".into()),
        Some("open") => clauses.push("statusCategory != Done".into()),
        _ => {}
    }
    match input["involvement"].as_str() {
        Some("assigned") => clauses.push("assignee = currentUser()".into()),
        Some("authored") => clauses.push("reporter = currentUser()".into()),
        Some("mentioned") => clauses.push("watcher = currentUser()".into()),
        _ => {}
    }
    if let Some(q) = input["query"].as_str() {
        clauses.push(if valid_key(scope, q) {
            format!("key = {}", quote(q)?)
        } else {
            format!("text ~ {}", quote(q)?)
        });
    }
    if let Some(name) = input["assignee"].as_str() {
        clauses.push(format!("assignee = {}", quote(name)?))
    }
    for name in input["labels"].as_array().into_iter().flatten() {
        clauses.push(format!(
            "labels = {}",
            quote(name.as_str().context("Invalid label")?)?
        ));
    }
    Ok(format!(
        "{} ORDER BY {} DESC",
        clauses.join(" AND "),
        if input["sort"] == "created" {
            "created"
        } else {
            "updated"
        }
    ))
}

impl Account {
    fn host(&self) -> &'static str {
        if self.tracker == "linear" {
            "linear.app"
        } else {
            "atlassian.net"
        }
    }
    fn summary(&self, scope: &str, item: &Value) -> Result<Value> {
        let linear = self.tracker == "linear";
        let f = if linear { item } else { &item["fields"] };
        let id = string(item, if linear { "identifier" } else { "key" })?;
        ensure!(valid_key(scope, id), "Wrong issue scope");
        let url = if linear {
            let link = string(item, "url")?;
            ensure!(
                item["team"]["key"] == scope && link.starts_with("https://linear.app/"),
                "Unexpected Linear team or URL"
            );
            link.to_owned()
        } else {
            format!("https://{}/browse/{id}", string(&self.fields, "site")?)
        };
        let status = &f[if linear { "state" } else { "status" }];
        let closed = if linear {
            matches!(status["type"].as_str(), Some("completed" | "canceled"))
        } else {
            status["statusCategory"]["key"] == "done"
        };
        let closed_at = if linear {
            if f["completedAt"].is_null() {
                &f["canceledAt"]
            } else {
                &f["completedAt"]
            }
        } else {
            &f["resolutiondate"]
        };
        let labels = if linear {
            &f["labels"]["nodes"]
        } else {
            &f["labels"]
        };
        let tags: Vec<Value> = labels
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| {
                let name = v.as_str().or_else(|| v["name"].as_str())?;
                Some(json!({"name":name,"color":v.get("color"),"description":null}))
            })
            .collect();
        let people: Vec<Value> = actor(&f["assignee"]).into_iter().collect();
        let author = if linear {
            actor(&f["creator"])
        } else {
            actor(&f["reporter"]).or_else(|| actor(&f["creator"]))
        };
        Ok(
            json!({"tracker":self.tracker,"host":self.host(),"scope":scope,"key":id,"displayKey":id,
            "title":string(f,if linear{"title"}else{"summary"})?,"url":url,"author":author,"assignees":people,
            "labels":tags,"commentCount":f["comment"]["total"].as_u64().unwrap_or(0),
            "state":{"name":string(status,"name")?,"category":if closed{"closed"}else{"open"}},
            "closedAt":if closed&&!closed_at.is_null(){Some(iso(closed_at)?)}else{None},
            "createdAt":iso(&f[if linear{"createdAt"}else{"created"}])?,
            "updatedAt":iso(&f[if linear{"updatedAt"}else{"updated"}])?}),
        )
    }
    async fn page(
        &self,
        http: &reqwest::Client,
        scope: &str,
        query: &Value,
        viewer: &str,
        cursor: &Value,
    ) -> Result<(Vec<Value>, Value)> {
        let limit = query["limit"].as_u64().unwrap_or(30).clamp(1, 100);
        let (data, next) = if self.tracker == "linear" {
            let q = format!(
                "query CadreIssues($first:Int!,$after:String,$filter:IssueFilter!,$order:PaginationOrderBy!) {{ issues(first:$first,after:$after,filter:$filter,orderBy:$order) {{ nodes {{ {LINEAR_FIELDS} }} pageInfo {{hasNextPage endCursor}} }} }}"
            );
            let data = self
                .query(
                    http,
                    &q,
                    json!({"first":limit,"after":cursor,"filter":linear_filter(scope,query,viewer),
                "order":if query["sort"]=="created"{"createdAt"}else{"updatedAt"}}),
                )
                .await?;
            let page = &data["issues"]["pageInfo"];
            (
                data["issues"]["nodes"].clone(),
                if page["hasNextPage"] == true {
                    page["endCursor"].clone()
                } else {
                    Value::Null
                },
            )
        } else {
            let mut request = json!({"fields":JIRA_FIELDS.split(',').collect::<Vec<_>>(),"maxResults":limit,"jql":jql(scope,query)?});
            if cursor.is_string() {
                request["nextPageToken"] = cursor.clone()
            }
            let data = net::json(
                self.jira(http, Method::POST, "search/jql").json(&request),
                4 * 1024 * 1024,
            )
            .await?;
            (data["issues"].clone(), data["nextPageToken"].clone())
        };
        let rows = data
            .as_array()
            .context("Missing issue list")?
            .iter()
            .take(limit as usize)
            .map(|item| self.summary(scope, item))
            .collect::<Result<_>>()?;
        Ok((rows, next))
    }

    async fn item(
        &self,
        http: &reqwest::Client,
        scope: &str,
        id: &str,
        detail: bool,
    ) -> Result<(Value, Value)> {
        ensure!(valid_key(scope, id), "Invalid issue key");
        let raw = if self.tracker == "linear" {
            let extra = if detail { history::LINEAR } else { "" };
            let q = format!(
                "query CadreIssue($id:String!){{issue(id:$id){{ {LINEAR_FIELDS} {extra} }} }}"
            );
            self.query(http, &q, json!({"id":id})).await?["issue"].clone()
        } else {
            let request = self.jira(http, Method::GET, &format!("issue/{id}"));
            let request = if detail {
                request.query(&[
                    ("fields", format!("{JIRA_FIELDS},description")),
                    ("expand", "changelog".into()),
                ])
            } else {
                request.query(&[("fields", JIRA_FIELDS)])
            };
            net::json(request, 4 * 1024 * 1024).await?
        };
        let mut entry = self.summary(scope, &raw)?;
        ensure!(
            string(&entry, "key")?.eq_ignore_ascii_case(id),
            "Wrong issue"
        );
        let description = if !detail {
            Value::Null
        } else if self.tracker == "linear" {
            json!(body(&raw["description"]))
        } else {
            json!(body(&raw["fields"]["description"]))
        };
        if detail {
            let (events, links) = if self.tracker == "linear" {
                history::linear(&raw)
            } else {
                (history::jira(&raw), vec![])
            };
            entry["events"] = json!(events);
            entry["linkedPullRequests"] = json!(links);
        }
        Ok((entry, description))
    }

    async fn comments(
        &self,
        http: &reqwest::Client,
        scope: &str,
        id: &str,
        cursor: Option<&str>,
    ) -> Result<Value> {
        ensure!(valid_key(scope, id), "Invalid issue key");
        let linear = self.tracker == "linear";
        let (items, next) = if linear {
            let q = "query CadreComments($id:String!,$after:String){issue(id:$id){identifier comments(first:50,after:$after){nodes{id body createdAt url user{id name displayName avatarUrl}} pageInfo{hasNextPage endCursor}}}}";
            let result = self.query(http, q, json!({"id":id,"after":cursor})).await?;
            ensure!(result["issue"]["identifier"] == id, "Wrong issue");
            let comments = &result["issue"]["comments"];
            (
                comments["nodes"].clone(),
                if comments["pageInfo"]["hasNextPage"] == true {
                    comments["pageInfo"]["endCursor"].clone()
                } else {
                    Value::Null
                },
            )
        } else {
            let offset = cursor.unwrap_or("0").parse::<u32>()?;
            let result = net::json(
                self.jira(http, Method::GET, &format!("issue/{id}/comment"))
                    .query(&[("startAt", offset), ("maxResults", 50)]),
                4 * 1024 * 1024,
            )
            .await?;
            let end = u64::from(offset) + result["comments"].as_array().map_or(0, Vec::len) as u64;
            (
                result["comments"].clone(),
                json!(
                    (end > u64::from(offset) && end < result["total"].as_u64().unwrap_or(0))
                        .then(|| end.to_string())
                ),
            )
        };
        let mut rows = vec![];
        for item in items.as_array().context("Missing comments")? {
            let mut comment = json!({"id":string(item,"id")?,"author":actor(&item[if linear{"user"}else{"author"}]),
                "createdAt":iso(&item[if linear{"createdAt"}else{"created"}])?,"body":body(&item["body"]),"url":item["url"]});
            if let Some(public) = item["jsdPublic"].as_bool() {
                comment["internal"] = json!(!public)
            }
            rows.push(comment);
        }
        Ok(json!({"comments":rows,"nextCursor":next}))
    }
}

impl Trackers {
    pub(in crate::git::github::issues) async fn merge(
        &self,
        projects: &[(String, String, PathBuf)],
        input: &Value,
        mut out: Value,
    ) -> Result<Value> {
        let vault = self.vault.lock().await.clone();
        let mut seen = HashSet::new();
        let mut totals = BTreeMap::new();
        let mut viewers = BTreeMap::new();
        let mut entries = vec![];
        for (project, title, _) in projects {
            if input["excludeProjectIds"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|id| id == project))
            {
                continue;
            }
            let Some(binding) = vault.bindings.get(project) else {
                continue;
            };
            let Some(account) = vault.accounts.iter().find(|a| a.bound(binding)) else {
                continue;
            };
            let host = account.host();
            if input.get("host").is_some_and(|v| v != host) {
                continue;
            }
            let actor_key = account
                .account_id
                .as_ref()
                .map_or_else(|| host.to_owned(), |id| format!("{host} {id}"));
            let total = totals.entry(host).or_insert((account.tracker.as_str(), 0));
            total.1 += 1;
            for scope in selected(binding) {
                let suffix = account
                    .account_id
                    .as_ref()
                    .map_or_else(String::new, |id| format!("{id}/"));
                let key = format!("{host} {suffix}{}", scope.to_ascii_lowercase());
                if !seen.insert(key.clone()) {
                    continue;
                }
                out["scopes"].as_array_mut().unwrap().push(json!({"tracker":account.tracker,"host":host,"scope":scope,"projectId":project}));
                if input.get("cursors").is_some_and(|c| c.get(&key).is_none()) {
                    continue;
                }
                if input.get("involvement").is_some_and(|v| v != "all")
                    && !viewers.contains_key(&actor_key)
                {
                    let result = account
                        .probe(&self.http)
                        .await
                        .ok()
                        .map(|v| v["account"].clone())
                        .unwrap_or_default();
                    viewers.insert(actor_key.clone(), result.clone());
                    if result.is_string() {
                        out["viewers"][&actor_key] = result
                    }
                }
                let viewer = viewers.get(&actor_key).map_or(Some(""), Value::as_str);
                let result = match viewer {
                    Some(user) => {
                        account
                            .page(&self.http, scope, input, user, &input["cursors"][&key])
                            .await
                    }
                    None => Err(anyhow::anyhow!("Could not verify the issue tracker viewer")),
                };
                match result {
                    Ok((rows, next)) => {
                        if next.is_string() {
                            out["nextCursors"][&key] = next;
                        }
                        for mut row in rows {
                            row["projectId"] = json!(project);
                            row["projectTitle"] = json!(title);
                            entries.push(row);
                        }
                    }
                    Err(_) => {
                        let message = format!("Could not read {host} issues for {scope}.");
                        out["errors"].as_array_mut().unwrap().push(
                            json!({"projectId":project,"projectTitle":title,"message":message}),
                        );
                    }
                }
            }
        }
        for (host, (tracker, count)) in totals {
            out["trackers"].as_array_mut().unwrap().push(json!({"tracker":tracker,"host":host,"projectCount":count,"configured":true,"capabilities":caps(tracker),"detail":null}))
        }
        let sort = if input["sort"] == "created" {
            "createdAt"
        } else {
            "updatedAt"
        };
        let rows = out["entries"].as_array_mut().unwrap();
        rows.extend(entries);
        rows.sort_by(|a, b| b[sort].as_str().cmp(&a[sort].as_str()));
        Ok(out)
    }
    pub(in crate::git::github::issues) async fn read(
        &self,
        project: &str,
        title: &str,
        tag: &str,
        input: &Value,
    ) -> Result<Value> {
        let vault = self.vault.lock().await;
        let binding = vault.bindings.get(project).context("Unbound project")?;
        let account = vault
            .accounts
            .iter()
            .find(|a| a.bound(binding))
            .context("Missing account")?
            .clone();
        let scope = string(input, "scope")?;
        ensure!(
            input["tracker"] == account.tracker
                && input.get("host").is_none_or(|v| v == account.host())
                && selected(binding).any(|v| v == scope),
            "Wrong tracker scope"
        );
        drop(vault);
        if tag == "issues.summaries" {
            let mut rows = vec![];
            for key in input["keys"]
                .as_array()
                .filter(|v| v.len() <= 64)
                .context("Invalid issue keys")?
            {
                let id = key.as_str().context("Invalid issue key")?;
                ensure!(valid_key(scope, id), "Invalid issue key");
                if let Ok((entry, _)) = account.item(&self.http, scope, id, false).await {
                    rows.push(entry)
                }
            }
            return Ok(json!(rows));
        }
        let id = string(input, "key")?;
        if tag == "issues.comments" {
            return account
                .comments(&self.http, scope, id, Some(string(input, "cursor")?))
                .await;
        }
        ensure!(tag == "issues.detail", "Unsupported issue operation");
        let (mut row, description) = account.item(&self.http, scope, id, true).await?;
        let comments = account.comments(&self.http, scope, id, None).await.ok();
        let page = comments
            .as_ref()
            .cloned()
            .unwrap_or_else(|| json!({"comments":[],"nextCursor":null}));
        if account.tracker == "linear" {
            row["commentCount"] = json!(page["comments"].as_array().map_or(0, Vec::len));
        }
        let fields = json!({"projectId":project,"projectTitle":title,"writable":false,"capabilities":caps(&account.tracker),
            "viewerPermissions":{"setState":false,"comment":false,"edit":false,"labels":false,"assignees":false},
            "states":[],"viewer":null,"body":description,"comments":page["comments"],"commentsCursor":page["nextCursor"],
            "commentsUnavailable":comments.is_none()});
        row.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        Ok(row)
    }
}
