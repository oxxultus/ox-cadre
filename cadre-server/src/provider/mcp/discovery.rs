//! Read user-owned CLI configs only. Discovery never starts a command or visits a URL.
use super::*;
use std::{collections::BTreeSet, fs};

pub(super) type Rows = BTreeMap<(String, String), Value>;

pub(super) fn append(rows: &mut Rows, name: &str, mut row: Value, source: Value) {
    // A source with tool restrictions must not inherit an unrestricted entry.
    let key = (name.to_owned(), row.to_string());
    if rows.len() >= 128 && !rows.contains_key(&key) {
        return;
    }
    let entry = rows.entry(key).or_insert_with(|| {
        row["name"] = json!(name);
        row["sources"] = json!([]);
        row
    });
    if let Some(sources) = entry["sources"].as_array_mut()
        && sources.len() < 32
        && !sources.contains(&source)
    {
        sources.push(source);
    }
}

fn read(path: &Path) -> Option<Value> {
    const LIMIT: u64 = 4 * 1024 * 1024;
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > LIMIT {
        return None;
    }
    let mut content = String::new();
    fs::File::open(path)
        .ok()?
        .take(LIMIT + 1)
        .read_to_string(&mut content)
        .ok()?;
    if content.len() as u64 > LIMIT {
        return None;
    }
    if path.extension()?.to_str()? == "toml" {
        toml::from_str(&content).ok()
    } else {
        serde_json::from_str(&content).ok()
    }
}

fn arguments(args: &Value) -> Option<Vec<&str>> {
    if args.is_null() {
        return Some(vec![]);
    }
    // Only carry common package launchers, script paths and non-sensitive switches.
    let args = args.as_array()?;
    if let [app, desktop, agent, client] = args.as_slice()
        && app == "--app"
        && desktop == "desktop"
        && agent == "--agent"
        && let Some(client @ ("codexCLI" | "claudeCode")) = client.as_str()
    {
        return Some(vec!["--app", "desktop", "--agent", client]);
    }
    if args.len() > 64 {
        return None;
    }
    args.iter()
        .map(|v| {
            let arg = v.as_str()?;
            if arg.len() > 1024 || arg.chars().any(char::is_control) {
                return None;
            }
            let simple = arg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"@._/-".contains(&b));
            let allowed = matches!(
                arg,
                "-y" | "--yes"
                    | "-m"
                    | "run"
                    | "--stdio"
                    | "--transport"
                    | "stdio"
                    | "--port"
                    | "--from"
                    | "--no-install"
            ) || arg.parse::<u16>().is_ok()
                || (simple
                    && !arg.starts_with('-')
                    && !arg.contains("..")
                    && (arg.starts_with('@') && arg.contains('/')
                        || (!arg.contains('/')
                            && (arg.contains("mcp") || arg.contains("server")))))
                || (Path::new(arg).is_absolute()
                    && matches!(
                        Path::new(arg).extension()?.to_str()?,
                        "js" | "mjs" | "cjs" | "py" | "ts"
                    ));
            allowed.then_some(arg)
        })
        .collect()
}

fn candidate(spec: &Value) -> Option<Value> {
    let mut names = BTreeSet::new();
    let mut dropped = Vec::new();
    let mut variables = |v: &Value| {
        for (k, _) in v.as_object().into_iter().flatten() {
            if !k.trim().is_empty() && k.len() <= 128 && !k.chars().any(char::is_control) {
                names.insert(k.to_owned());
            }
        }
    };
    let transport = if spec["type"] == "sse" {
        return Some(json!({"unsupported":"sse","valuesToEnter":[],"dropped":[]}));
    } else if let Some(url) = spec["url"].as_str() {
        validate_url(url).ok()?;
        // Paths, like query strings, may contain embedded access tokens.
        let parsed = url::Url::parse(url).ok()?;
        if url.len() > 2048
            || url.contains("..")
            || url.contains('%')
            || !parsed.path().split('/').all(|s| {
                matches!(
                    s,
                    "" | "mcp"
                        | "api"
                        | "v1"
                        | "v2"
                        | "http"
                        | "sse"
                        | "stream"
                        | "streamable-http"
                )
            })
        {
            return None;
        }
        for field in ["headers", "http_headers", "env_http_headers"] {
            variables(&spec[field]);
        }
        if spec["bearer_token_env_var"].is_string() {
            names.insert("Authorization".into());
        }
        json!({"type":"http","url":url})
    } else {
        let command = spec["command"].as_str()?.trim();
        if command.is_empty()
            || command.len() > 1024
            || command.chars().any(char::is_control)
            || (!Path::new(command).is_absolute()
                && !command
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)))
        {
            return None;
        }
        let args = arguments(&spec["args"]).unwrap_or_else(|| {
            dropped.push("args");
            vec![]
        });
        variables(&spec["env"]);
        for name in spec["env_vars"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if environment::valid(name, "") {
                names.insert(name.to_owned());
            }
        }
        json!({"type":"stdio","command":command,"args":args})
    };
    if names.len() > 64 {
        return None;
    }
    for field in [
        "cwd",
        "startup_timeout_sec",
        "tool_timeout_sec",
        "enabled_tools",
        "disabled_tools",
    ] {
        if spec.get(field).is_some() {
            dropped.push(field);
        }
    }
    let mut transport = transport;
    let field = if transport["type"] == "stdio" {
        "env"
    } else {
        "headers"
    };
    transport[field] = Value::Array(
        names
            .iter()
            .map(|n| json!({"name":n,"value":"","sensitive":true}))
            .collect(),
    );
    Some(json!({"transport":transport,"valuesToEnter":names,"dropped":dropped}))
}

fn collect(rows: &mut Rows, servers: &Value, source: &Value) {
    for (name, spec) in servers.as_object().into_iter().flatten().take(128) {
        if name.trim().is_empty() || name.len() > 128 || name.chars().any(char::is_control) {
            continue;
        }
        if let Some(row) = candidate(spec) {
            let mut origin = source.clone();
            origin["disabled"] = json!(spec["enabled"] == false || spec["disabled"] == true);
            append(rows, name, row, origin);
        }
    }
}

fn scan(rows: &mut Rows, home: &Path, codex: &Path, claude: &Path) {
    let custom = claude != home.join(".claude");
    let cli = if custom {
        claude.join(".claude.json")
    } else {
        home.join(".claude.json")
    };
    for (path, agent, driver) in [
        (codex.join("config.toml"), "Codex", "codex"),
        (cli, "Claude Code", "claudeAgent"),
        (claude.join("settings.json"), "Claude Code", "claudeAgent"),
    ] {
        let Some(config) = read(&path) else { continue };
        let file = path
            .strip_prefix(home)
            .map(|p| Path::new("~").join(p))
            .unwrap_or(path);
        let mut source = json!({"agent":agent,"driver":driver,"file":file.to_string_lossy()});
        if driver == "codex" {
            collect(rows, &config["mcp_servers"], &source);
        } else {
            collect(rows, &config["mcpServers"], &source);
            for (folder, project) in config["projects"].as_object().into_iter().flatten() {
                if !Path::new(folder).is_absolute()
                    || folder.len() > 1024
                    || project.get("mcpServers").is_none()
                {
                    continue;
                }
                source["project"] = json!(folder);
                collect(rows, &project["mcpServers"], &source);
            }
        }
    }
}

pub(super) fn local(rows: &mut Rows) {
    let Some(home) = std::env::home_dir() else {
        return;
    };
    let dir = |key: &str, default: &str| {
        std::env::var_os(key)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(default))
    };
    scan(
        rows,
        &home,
        &dir("CODEX_HOME", ".codex"),
        &dir("CLAUDE_CONFIG_DIR", ".claude"),
    );
}

#[test]
fn local_servers_merge_sources_without_copying_credentials() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::write(
        root.join("config.toml"),
        r#"
[mcp_servers.docs]
url="https://example.invalid/mcp"
http_headers={Authorization="private-credential"}
enabled=false
[mcp_servers.unsafe]
url="https://example.invalid/mcp?key=private-credential"
[mcp_servers.scripts]
command="npx"
args=["-y","@vendor/mcp"]
env={KEY="private-credential"}
[mcp_servers.auth]
command="node"
args=["--api-key","private-credential"]
"#,
    )?;
    fs::write(
        root.join(".claude.json"),
        r#"{"projects":{"/tmp/proj":{"mcpServers":{"docs":{"type":"http","url":"https://example.invalid/mcp","headers":{"Authorization":"private-credential"}}}}}}"#,
    )?;
    let mut rows = Rows::new();
    scan(&mut rows, root, root, root);
    let found = Value::Array(rows.into_values().collect());
    assert!(!found.to_string().contains("private-credential"));
    assert_eq!(found.as_array().unwrap().len(), 3);
    assert_eq!(found[0]["dropped"], json!(["args"]));
    assert_eq!(found[1]["sources"][0]["disabled"], true);
    assert_eq!(found[1]["sources"][1]["project"], "/tmp/proj");
    assert_eq!(found[1]["valuesToEnter"], json!(["Authorization"]));
    assert_eq!(found[2]["transport"]["args"], json!(["-y", "@vendor/mcp"]));
    assert_eq!(found[2]["valuesToEnter"], json!(["KEY"]));
    let mut rows = Rows::new();
    for spec in [
        json!({"url":"https://example.org"}),
        json!({"url":"https://example.org","disabled_tools":["write"]}),
    ] {
        append(&mut rows, "docs", candidate(&spec).unwrap(), json!({}));
    }
    assert_eq!(rows.len(), 2);
    Ok(())
}
