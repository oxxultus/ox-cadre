//! Project access is independent of the provider's installation. A grant pins the
//! reviewed transport, never a live pointer to an arbitrary replacement command.
use super::*;
use std::collections::BTreeSet;

struct Tool {
    name: String,
    source: String,
    summary: String,
    digest: String,
    reason: Option<&'static str>,
    local: Option<Value>,
}

type Catalog = BTreeMap<String, Tool>;

fn hash(v: &Value) -> String {
    format!("{:x}", Sha256::digest(v.to_string()))
}

fn server_name(name: &str) -> String {
    let name: String = name
        .to_ascii_lowercase()
        .chars()
        .skip_while(|c| !c.is_ascii_lowercase())
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(48)
        .collect();
    if valid_name(&name) {
        name
    } else {
        "server".into()
    }
}

pub(crate) fn reservations(
    providers: Arc<crate::provider::Instances>,
    settings: Arc<crate::settings::Settings>,
) -> impl Fn(&str, &str, &str) -> bool {
    move |project, agent, name| {
        providers.get(agent).is_some_and(|p| {
            [None, Some(project)].into_iter().any(|scope| {
                p.mcp
                    .entries(scope)
                    .is_some_and(|entries| entries.contains_key(name))
            })
        }) || settings
            .agent_servers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reserves(project, agent, name)
    }
}

fn local_rows() -> discovery::Rows {
    let mut rows = discovery::Rows::new();
    discovery::local(&mut rows);
    rows
}

fn catalog(snapshot: &managed::Snapshot, rows: discovery::Rows) -> Catalog {
    let mut tools = Catalog::new();
    for (name, entry) in snapshot.entries.as_object().into_iter().flatten() {
        if entry.get("url").is_none() && entry.get("command").is_none() {
            continue;
        }
        let summary = entry["url"]
            .as_str()
            .unwrap_or_else(|| entry["command"].as_str().unwrap_or_default());
        tools.insert(
            format!("cadre:{name}"),
            Tool {
                name: name.clone(),
                source: "Cadre".into(),
                summary: summary.into(),
                digest: hash(&json!([name, summary, entry["args"], entry["enabled"]])),
                reason: (entry["enabled"] == false).then_some("disabled"),
                local: None,
            },
        );
    }
    for row in rows.into_values() {
        let Some(original) = row["name"].as_str() else {
            continue;
        };
        let name = server_name(original);
        let Some(sources) = row["sources"].as_array() else {
            continue;
        };
        let transport = &row["transport"];
        let source = sources
            .iter()
            .filter_map(|s| s["agent"].as_str())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
            .join(" · ");
        let mut entry = json!({"enabled":true});
        let summary = if let Some(url) = transport["url"].as_str() {
            entry["url"] = json!(url);
            url.to_owned()
        } else if let Some(cmd) = transport["command"].as_str() {
            entry["command"] = json!(cmd);
            entry["args"] = transport["args"].clone();
            std::iter::once(cmd)
                .chain(
                    transport["args"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str),
                )
                .collect::<Vec<_>>()
                .join(" ")
        } else {
            String::new()
        };
        let own = &snapshot.entries[&name];
        if own.is_object()
            && (own["url"].is_string() && own["url"] == entry["url"]
                || own["command"].is_string()
                    && own["command"] == entry["command"]
                    && own["args"] == entry["args"])
        {
            continue;
        }
        let reason = if sources.iter().all(|s| s["disabled"] == true) {
            Some("disabled")
        } else if transport.is_null() {
            Some("unsupported")
        } else if own.is_object() {
            Some("conflict")
        } else if row["valuesToEnter"] != json!([]) || row["dropped"] != json!([]) {
            Some("setup")
        } else if managed::server(&name, &entry).is_err() {
            Some("unavailable")
        } else {
            None
        };
        let origin = sources
            .iter()
            .map(|s| json!([s["driver"], s["file"], s["project"]]))
            .collect::<Vec<_>>();
        let key = hash(&json!([original, origin]));
        tools.insert(
            key,
            Tool {
                name,
                source,
                summary,
                digest: hash(&row),
                reason,
                local: Some(entry),
            },
        );
    }
    tools
}

fn allowed(tool: &Tool, rule: &Value) -> bool {
    tool.reason.is_none()
        && if tool.local.is_some() {
            rule["digest"] == tool.digest
        } else {
            rule != false
        }
}

fn apply(snapshot: &mut managed::Snapshot, agent: &str, rows: discovery::Rows) -> Vec<String> {
    let mut versions = vec![];
    let tools = catalog(snapshot, rows);
    for (id, rule) in snapshot.access[agent].as_object().into_iter().flatten() {
        let Some(tool) = tools.get(id) else { continue };
        if let Some(entry) = &tool.local {
            if allowed(tool, rule) && snapshot.entries.get(&tool.name).is_none() {
                snapshot.entries[&tool.name] = entry.clone();
                versions.push(format!("mcp:{id}:{}", tool.digest));
            }
        } else if rule == false {
            snapshot.excluded.insert(tool.name.clone());
        }
    }
    versions
}

// A mailbox is never granted by a project's default provider list.
fn mail_defaults(access: &mut Value, entries: &Value, agent: &str) {
    for (name, entry) in entries.as_object().into_iter().flatten() {
        if entry["url"].as_str().is_some_and(chat::gmail) {
            let id = format!("cadre:{name}");
            if access[agent][&id].is_null() {
                access[agent][id] = json!(false);
            }
        }
    }
}

// Apply project defaults to Cadre-managed servers only. Imported commands require a pinned grant.
fn inherit_managed(
    access: &mut Value,
    names: impl Iterator<Item = String>,
    agent: &str,
    defaults: Option<&BTreeSet<String>>,
) {
    if defaults.is_some_and(|ids| !ids.contains(agent)) {
        for name in names {
            let key = format!("cadre:{name}");
            if access[agent][&key].is_null() {
                access[agent][key] = json!(false);
            }
        }
    }
}

pub(crate) fn resolve(app: &App, project: &str, agent: &str) -> (managed::Snapshot, Vec<String>) {
    let mut snapshot = managed(app, project);
    if project.is_empty() {
        snapshot.access = Value::Null;
    }
    mail_defaults(&mut snapshot.access, &snapshot.entries, agent);
    let defaults = app
        .extensions
        .project_agents(project)
        .unwrap_or_else(|_| Some(BTreeSet::new()));
    inherit_managed(
        &mut snapshot.access,
        snapshot
            .entries
            .as_object()
            .into_iter()
            .flat_map(|obj| obj.keys().cloned()),
        agent,
        defaults.as_ref(),
    );
    let rules = snapshot.access[agent].as_object();
    let versions = if let Some(rules) = rules.filter(|r| !r.is_empty()) {
        let rows = if rules.values().any(Value::is_object) {
            local_rows()
        } else {
            discovery::Rows::new()
        };
        apply(&mut snapshot, agent, rows)
    } else {
        vec![]
    };
    (snapshot, versions)
}

fn render(tools: &Catalog, access: &Value, agents: &[String]) -> Vec<Value> {
    let mut rows = Vec::new();
    for (id, tool) in tools {
        let assigned = agents
            .iter()
            .filter(|a| allowed(tool, &access[a.as_str()][id]))
            .collect::<Vec<_>>();
        let stale = agents
            .iter()
            .filter(|a| {
                access[a.as_str()][id].is_object() && !allowed(tool, &access[a.as_str()][id])
            })
            .collect::<Vec<_>>();
        rows.push(json!({"id":id,"name":tool.name,"source":tool.source,"summary":tool.summary,
            "digest":tool.digest,"assigned":assigned,"stale":stale,"reason":tool.reason,"managed":tool.local.is_none()}));
    }
    let mut missing = BTreeSet::new();
    for agent in agents {
        for (id, rule) in access[agent].as_object().into_iter().flatten() {
            if rule.is_object() && !tools.contains_key(id) && missing.insert(id) {
                let stale = agents
                    .iter()
                    .filter(|a| access[a.as_str()][id].is_object())
                    .collect::<Vec<_>>();
                rows.push(json!({"id":id,"name":rule["name"],"source":rule["source"],"digest":rule["digest"],
                    "summary":"","reason":"missing","managed":false,"assigned":[],"stale":stale}));
            }
        }
    }
    rows.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    rows
}

fn change(access: &mut Value, tools: &Catalog, input: &Value) -> Result<()> {
    let agent = required(input, "agent")?;
    let id = required(input, "id")?;
    let digest = required(input, "digest")?;
    let enabled = input["enabled"]
        .as_bool()
        .context("Missing assignment switch")?;
    let rules = &mut access[agent];
    if !enabled && rules[id].is_object() {
        ensure!(
            rules[id]["digest"] == digest
                || tools
                    .get(id)
                    .is_none_or(|tool| tool.digest == digest && !allowed(tool, &rules[id])),
            "Refresh the MCP list"
        );
        rules.as_object_mut().unwrap().remove(id);
        return Ok(());
    }
    let tool = tools.get(id).context("Refresh the MCP list")?;
    ensure!(
        tool.digest == digest && tool.reason.is_none(),
        "Refresh the MCP list"
    );
    if tool.local.is_none() {
        if enabled {
            if let Some(obj) = rules.as_object_mut() {
                obj.remove(id);
            }
        } else {
            rules[id] = json!(false);
        }
    } else {
        ensure!(enabled && input["consent"] == true, "Confirm MCP access");
        for (key, grant) in rules.as_object().into_iter().flatten() {
            if key != id
                && grant["name"] == tool.name
                && tools.get(key).is_some_and(|other| allowed(other, grant))
            {
                anyhow::bail!("Conflicting MCP server name");
            }
        }
        rules[id] = json!({"name":tool.name,"source":tool.source,"digest":tool.digest});
    }
    Ok(())
}

pub(crate) fn request(app: &App, input: &Value) -> Result<Value> {
    let batch = input["action"] == "setMcpAgents";
    let write = batch || input["action"] == "assignMcp";
    let defaults = input["newProjects"] == true;
    ensure!(!batch || !defaults, "Choose a project");
    let project = if defaults {
        ensure!(
            input["project"].is_null(),
            "Choose either a project or new project defaults"
        );
        ""
    } else if write {
        required(input, "project")?
    } else {
        input["project"].as_str().unwrap_or("")
    };
    let agents = app
        .providers
        .iter()
        .map(|p| p.instance.clone())
        .collect::<Vec<_>>();
    let snapshot = managed(app, project);
    let mut tools = catalog(&snapshot, local_rows());
    if defaults {
        tools.retain(|_, tool| tool.local.is_some());
    }
    let mut access = if defaults || !project.is_empty() {
        snapshot.access
    } else {
        Value::Null
    };
    let project_agents = app.extensions.project_agents(project)?;
    if batch {
        app.store.connection()?.query_row(
            "SELECT 1 FROM projection_projects WHERE project_id=?1 AND deleted_at IS NULL AND archived_at IS NULL",
            [project],|_|Ok(())
        )?;
        let available = crate::extensions::default_agents(&app.providers.snapshot())?;
        let selected = crate::extensions::selected_agents(input, &available)?;
        let id = required(input, "id")?;
        let tool = tools.get(id).context("Refresh the MCP list")?;
        ensure!(
            tool.local.is_none()
                && tool.reason.is_none()
                && tool.digest == required(input, "digest")?,
            "Refresh the MCP list"
        );
        for agent in &agents {
            let inherit = input["inherit"] == true;
            let enabled = if inherit {
                project_agents
                    .as_ref()
                    .is_none_or(|ids| ids.contains(agent))
            } else {
                selected.contains(agent)
            };
            if enabled && !allowed(tool, &access[agent][id]) {
                ensure!(
                    !app.extensions
                        .tools(project, agent)?
                        .1
                        .iter()
                        .any(|s| s["name"] == tool.name),
                    "Conflicting MCP server name"
                );
            }
            if inherit {
                if let Some(rules) = access[agent].as_object_mut() {
                    rules.remove(id);
                }
            } else {
                access[agent][id] = json!(selected.contains(agent));
            }
        }
    } else if write {
        let agent = required(input, "agent")?;
        let instance = super::super::find(app, agent).context("Unknown agent")?;
        if !defaults {
            app.store.connection()?.query_row(
            "SELECT 1 FROM projection_projects WHERE project_id=?1 AND deleted_at IS NULL AND archived_at IS NULL",
            [project],|_|Ok(())
            )?;
        }
        if input["enabled"] == true {
            let tool = tools
                .get(required(input, "id")?)
                .context("Refresh the MCP list")?;
            ensure!(
                (defaults
                    || !app
                        .extensions
                        .tools(project, agent)?
                        .1
                        .iter()
                        .any(|s| s["name"] == tool.name))
                    && (tool.local.is_none()
                        || !instance
                            .mcp
                            .resolve(project, &Value::Null)
                            .iter()
                            .any(|s| s.name == tool.name)),
                "Conflicting MCP server name"
            );
        }
        change(&mut access, &tools, input)?;
        if input["enabled"] == true
            && input["id"]
                .as_str()
                .is_some_and(|id| tools[id].local.is_none())
        {
            access[agent][required(input, "id")?] = json!(true);
        }
    }
    if write {
        let mut state = managed::state(app);
        ensure!(state.revision == snapshot.revision, "Refresh the MCP list");
        state.set_access(project, access.clone())?;
    }
    for agent in &agents {
        mail_defaults(&mut access, &snapshot.entries, agent);
    }
    let customized = tools
        .iter()
        .filter(|(id, t)| t.local.is_none() && agents.iter().any(|a| access[a][*id].is_boolean()))
        .map(|(id, _)| id)
        .collect::<Vec<_>>();
    for agent in &agents {
        inherit_managed(
            &mut access,
            tools
                .values()
                .filter(|t| t.local.is_none())
                .map(|t| t.name.clone()),
            agent,
            project_agents.as_ref(),
        );
    }
    let mut result =
        json!({"project":project,"servers":render(&tools,&access,&agents),"customMcp":customized});
    if let Some(ids) = project_agents {
        result["defaultAgents"] = json!(ids);
    }
    Ok(json!({"mcp":result}))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn snapshot(access: Value) -> managed::Snapshot {
        managed::Snapshot {
            revision: 0,
            entries: json!({"docs":{"url":"https://example.org/mcp","enabled":true}}),
            clients: Default::default(),
            access,
            excluded: Default::default(),
        }
    }

    fn rows(host: &str) -> discovery::Rows {
        let mut rows = discovery::Rows::new();
        discovery::append(
            &mut rows,
            "DevDocs",
            json!({"transport":{"type":"http","url":format!("https://{host}/mcp")},"valuesToEnter":[],"dropped":[]}),
            json!({"agent":"Codex","file":"~/.codex/config.toml","driver":"codex"}),
        );
        rows
    }

    #[test]
    fn mail_access_is_not_inherited_by_project_agents() {
        let entries = json!({"mail":{"url":"https://gmailmcp.googleapis.com/mcp/v1self"},"docs":{"url":"https://example.org/mcp"}});
        let mut access = json!({"explicit":{"cadre:mail":true}});
        mail_defaults(&mut access, &entries, "explicit");
        mail_defaults(&mut access, &entries, "default");
        assert_eq!(access["explicit"]["cadre:mail"], true);
        assert_eq!(access["default"]["cadre:mail"], false);
        assert!(access["default"]["cadre:docs"].is_null());
    }

    #[test]
    fn project_defaults_exclude_managed_servers_without_approving_local_commands() {
        let mut view = snapshot(json!({"b":{"cadre:pinned":true}}));
        let defaults = BTreeSet::from(["a".into()]);
        inherit_managed(
            &mut view.access,
            ["docs".into(), "pinned".into()].into_iter(),
            "b",
            Some(&defaults),
        );
        assert_eq!(view.access["b"]["cadre:pinned"], true);
        assert!(view.access["a"].is_null());
        assert!(apply(&mut view, "b", rows("example.org")).is_empty());
        assert!(view.excluded.contains("docs"));
    }

    #[test]
    fn new_project_grants_are_snapshots_and_never_restore_revoked_access() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut state = managed::Managed::load(root.path())?;
        let tools = catalog(&snapshot(Value::Null), rows("example.com"));
        let (id, tool) = tools.iter().find(|(_, t)| t.local.is_some()).unwrap();
        let mut defaults = Value::Null;
        change(
            &mut defaults,
            &tools,
            &json!({"id":id,"digest":tool.digest,"agent":"claude","enabled":true,"consent":true}),
        )?;
        state.set_access("", defaults)?;
        state.initialize_project("first")?;
        state.initialize_project("second")?;
        state.set_access("first", json!({"claude":{}}))?;
        state.initialize_project("first")?;
        state.set_access("", json!({}))?;
        state.initialize_project("third")?;
        let state = managed::Managed::load(root.path())?;
        assert!(!state.reserves("first", "claude", &tool.name));
        assert!(state.reserves("second", "claude", &tool.name));
        assert!(!state.reserves("second", "codex", &tool.name));
        assert!(!state.reserves("third", "claude", &tool.name));
        Ok(())
    }

    #[test]
    fn assignments_pin_sources_and_revoke_independently() -> Result<()> {
        let mut access = Value::Null;
        let tools = catalog(&snapshot(Value::Null), rows("example.com"));
        let (id, t) = tools.iter().find(|(_, t)| t.local.is_some()).unwrap();
        let mut input = json!({"id":id,"digest":t.digest,"agent":"claude","enabled":true});
        assert!(change(&mut access, &tools, &input).is_err());
        input["consent"] = json!(true);
        change(&mut access, &tools, &input)?;
        let mut view = snapshot(access.clone());
        assert!(apply(&mut view, "codex", rows("example.com")).is_empty());
        assert!(apply(&mut view, "claude", rows("changed.example.com")).is_empty());
        assert!(apply(&mut view, "claude", Default::default()).is_empty());
        assert!(view.entries.get("devdocs").is_none());
        assert_eq!(apply(&mut view, "claude", rows("example.com")).len(), 1);
        assert_eq!(view.entries["devdocs"]["url"], "https://example.com/mcp");
        input["enabled"] = json!(false);
        change(&mut access, &tools, &input)?;
        change(
            &mut access,
            &tools,
            &json!({"agent":"claude","id":"cadre:docs","digest":tools["cadre:docs"].digest,"enabled":false}),
        )?;
        let mut view = snapshot(access);
        assert!(apply(&mut view, "claude", rows("example.com")).is_empty());
        assert!(view.excluded.contains("docs"));
        Ok(())
    }
}
