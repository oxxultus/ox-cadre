use super::*;

pub(super) const LINEAR: &str = "description
  attachments(first:50){nodes{url title metadata}}
  history(first:100,orderBy:createdAt){nodes{
    id createdAt actor{id name displayName avatarUrl} botActor{name userDisplayName avatarUrl}
    fromState{id type} toState{id name type}
    fromAssignee{id name displayName} toAssignee{id name displayName}
    addedLabels{id name} removedLabels{id name} fromTitle toTitle
  }}";

fn rows(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

fn change<'a>(
    out: &'a mut Vec<Value>,
    entry: &Value,
    linear: bool,
) -> Option<impl FnMut(&str, Option<&str>, &str) + 'a> {
    let id = string(entry, "id").ok()?.to_owned();
    let date = iso(&entry[if linear { "createdAt" } else { "created" }]).ok()?;
    let actor = if linear {
        actor(&entry["actor"]).or_else(|| {
            let bot = &entry["botActor"];
            let login = string(bot, "userDisplayName")
                .or_else(|_| string(bot, "name"))
                .ok()?;
            Some(
                json!({"login":login,"name":bot["name"],"avatarUrl":bot["avatarUrl"],"isBot":true}),
            )
        })
    } else {
        actor(&entry["author"])
    };
    Some(move |kind: &str, detail: Option<&str>, suffix: &str| {
        let detail = detail.map(str::trim).filter(|s| !s.is_empty());
        out.push(json!({"id":format!("{id}:{suffix}"),"kind":kind,"actor":actor,"createdAt":date,"detail":detail}));
    })
}

pub(super) fn jira(issue: &Value) -> Vec<Value> {
    let mut events = vec![];
    for entry in rows(&issue["changelog"]["histories"]) {
        let Some(mut add) = change(&mut events, entry, false) else {
            continue;
        };
        let resolution = rows(&entry["items"]).find(|i| i["field"] == "resolution");
        for (idx, item) in rows(&entry["items"]).enumerate() {
            let from = string(item, "fromString").ok();
            let to = string(item, "toString").ok();
            match item["field"].as_str() {
                Some("status") => add(
                    match resolution {
                        None => "state-changed",
                        Some(row) if row["toString"].is_null() => "reopened",
                        _ => "closed",
                    },
                    to,
                    &format!("status{idx}"),
                ),
                Some("labels") => {
                    let before = from.unwrap_or("").split_whitespace().collect::<Vec<_>>();
                    let after = to.unwrap_or("").split_whitespace().collect::<Vec<_>>();
                    for label in after.iter().filter(|s| !before.contains(s)) {
                        add("labeled", Some(label), &format!("label+{label}"));
                    }
                    for label in before.iter().filter(|s| !after.contains(s)) {
                        add("unlabeled", Some(label), &format!("label-{label}"));
                    }
                }
                Some("assignee") => {
                    if from.is_some() {
                        add("unassigned", from, &format!("unassigned{idx}"));
                    }
                    if to.is_some() {
                        add("assigned", to, &format!("assigned{idx}"));
                    }
                }
                Some("summary") if to.is_some() => add("renamed", to, &format!("summary{idx}")),
                _ => {}
            }
        }
    }
    events
}

fn linked(item: &Value) -> Option<Value> {
    let url = string(item, "url").ok()?;
    let parsed = url::Url::parse(url).ok()?;
    if parsed.scheme() != "https"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.port().is_some()
    {
        return None;
    }
    let path = parsed.path().trim_matches('/');
    let (repository, n) = match parsed.host_str()? {
        "github.com" => path
            .rsplit_once("/pull/")
            .filter(|(repo, _)| repo.split('/').count() == 2)?,
        "gitlab.com" => path.rsplit_once("/-/merge_requests/")?,
        _ => return None,
    };
    if repository.split('/').count() < 2 || repository.split('/').any(str::is_empty) {
        return None;
    }
    let number = n.parse::<u32>().ok().filter(|n| *n > 0)?;
    let meta = &item["metadata"];
    let state = match meta["status"].as_str() {
        Some("merged") => "merged",
        Some("closed") => "closed",
        _ => "open",
    };
    Some(
        json!({"number":number,"repository":repository,"url":url,"title":string(item,"title").unwrap_or(url),
        "state":state,"isDraft":meta["status"]=="draft"||meta["draft"]==true,"closesIssue":false}),
    )
}

pub(super) fn linear(issue: &Value) -> (Vec<Value>, Vec<Value>) {
    let mut events = vec![];
    let closed = |state: &Value| {
        matches!(
            state["type"].as_str(),
            Some("completed" | "canceled" | "duplicate")
        )
    };
    for entry in rows(&issue["history"]["nodes"]) {
        let Some(mut add) = change(&mut events, entry, true) else {
            continue;
        };
        let (from, to) = (&entry["fromState"], &entry["toState"]);
        if !to.is_null() && from["id"] != to["id"] {
            let kind = match (closed(from), closed(to)) {
                (false, true) => "closed",
                (true, false) => "reopened",
                _ => "state-changed",
            };
            add(kind, string(to, "name").ok(), "state");
        }
        for (field, kind, sign) in [
            ("addedLabels", "labeled", "+"),
            ("removedLabels", "unlabeled", "-"),
        ] {
            for label in rows(&entry[field]) {
                if let Ok(id) = string(label, "id") {
                    add(
                        kind,
                        string(label, "name").ok(),
                        &format!("label{sign}{id}"),
                    );
                }
            }
        }
        let (from, to) = (&entry["fromAssignee"], &entry["toAssignee"]);
        if from["id"] != to["id"] {
            for (user, kind) in [(from, "unassigned"), (to, "assigned")] {
                if !user.is_null() {
                    add(
                        kind,
                        string(user, "displayName")
                            .or_else(|_| string(user, "name"))
                            .ok(),
                        kind,
                    );
                }
            }
        }
        if entry["fromTitle"] != entry["toTitle"]
            && let Ok(title) = string(entry, "toTitle")
        {
            add("renamed", Some(title), "title");
        }
    }
    let mut seen = HashSet::new();
    let links = rows(&issue["attachments"]["nodes"])
        .filter_map(linked)
        .filter(|v| seen.insert(v["url"].clone()))
        .collect();
    (events, links)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn issue_transitions_and_external_changes() {
        let pr = json!({"url":"https://gitlab.com/team/sub/app/-/merge_requests/3","metadata":{"status":"merged"}});
        let (events, links) = linear(
            &json!({"history":{"nodes":[{"id":"e","createdAt":"2026-01-01T00:00:00Z",
            "fromState":{"type":"completed","id":"a"},"toState":{"type":"started","id":"b","name":"In progress"}}]},
            "attachments":{"nodes":[pr,pr,{"url":"https://other.example/test/pull/5"}]}}),
        );
        assert_eq!(events[0]["kind"], "reopened");
        assert_eq!(links.len(), 1);
        assert_eq!(links[0]["repository"], "team/sub/app");
        let jira = jira(
            &json!({"changelog":{"histories":[{"id":"h","created":"2026-01-01T01:00:00.000+0100",
            "items":[{"field":"resolution","toString":"Fixed"},{"field":"status","toString":"Done"},
            {"field":"labels","fromString":"test old","toString":"test new"}]}]}}),
        );
        assert_eq!(
            jira.iter()
                .map(|v| v["kind"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["closed", "labeled", "unlabeled"]
        );
    }
}
