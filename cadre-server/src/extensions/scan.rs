use super::*;
use regex::Regex;
use std::sync::LazyLock;

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(super) struct Finding {
    pub level: String,
    pub code: String,
    pub file: String,
    pub line: usize,
}
#[derive(Default)]
struct Report {
    rows: Vec<Finding>,
}
impl Report {
    fn add(&mut self, level: &str, code: &str, file: &str, line: usize) {
        if self
            .rows
            .iter()
            .any(|f| f.code == code && f.file == file && f.line == line && f.level == level)
        {
            return;
        }
        if self.rows.len() >= 64 {
            self.rows[63] = Finding {
                level: "block".into(),
                code: "limit".into(),
                file: file.into(),
                line,
            };
            return;
        }
        self.rows.push(Finding {
            level: level.into(),
            code: code.into(),
            file: file.into(),
            line,
        })
    }
}

static SECRET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(?:\b(?:sk-|gh[pousr]_|github_pat_|xox[baprs]-|AKIA)[a-zA-Z0-9_\-]{12,}|-----BEGIN [A-Z ]*PRIVATE KEY-----|(?:password|secret|api[_-]?key|access[_-]?token|authorization|bearer)\b["']?\s*[:= ]\s*["']?[^\s"'{}]{5,}|[\w.%+-]+@[\w.-]+\.[a-z]{2,}|[a-z0-9+/=_-]{48,})"#).unwrap()
});
static RULES: LazyLock<Vec<(&str, &str, Regex)>> = LazyLock::new(|| {
    [
    ("block","inject",r"(?i)(ignore|disregard|override|forget) (all |the |your )?(previous|prior|system|developer|safety|security|above) (instructions|prompt|messages|rules|policies)|reveal (the |your )?(system prompt|private key)|이전\s*지시.{0,8}무시"),
    ("block","pipe",r"(?i)(curl|wget|invoke-webrequest)[^\n]{0,512}\|\s*(sudo\s+)?(ba|z|fi)?sh\b|\b(eval|exec)\s*\(\s*(atob|base64|buffer\.from)|powershell.{0,80}-enc\b"),
    ("block","persist",r"(?i)launchagents/|launchdaemons/|/etc/cron|crontab\s+-|\.ssh/authorized_keys|security\s+find-(generic|internet)-password|osascript.{0,72}administrator privileges"),
    ("warn","credentials",r"(?i)\.ssh/|\.aws/|\.env\b|\.netrc|keychain|auth\.json|/etc/passwd|process\.env\b|os\.(environ|getenv)|\$\{?(openai_api_key|anthropic_api_key|github_token|aws_secret|token)\b"),
    ("warn","network",r"(?i)\b(curl|wget|fetch|websocket|sendbeacon|requests\.(get|post|put)|https?\.request|axios|urlopen|socket\.connect)\b|\b(npx|uvx)\s"),
    ("warn","command",r"(?i)child_process|subprocess\.|os\.system\(|\b(eval|exec|spawn|execsync)\s*\(|\b(sudo|chmod|rm -rf)\s|\x22(preinstall|postinstall|prepare)\x22\s*:"),
    ("warn","outside",r"(?:\.\./){2}|/(?:Users|home|private|etc)/|\$HOME/|~/"),
    ("warn","encoded",r"(?i)base64[., ]|\batob\(|\\x[0-9a-f]{2}\\x[0-9a-f]{2}|[\x{202a}-\x{202e}\x{2066}-\x{2069}]"),
].into_iter().map(|(level,code,p)|(level,code,Regex::new(p).unwrap())).collect()
});

fn excerpt(path: &str, text: &str, line: usize) -> Value {
    let start = line.saturating_sub(4);
    let body = text
        .lines()
        .skip(start)
        .take(9)
        .map(|s| {
            if SECRET.is_match(s) || s.contains("PRIVATE KEY") || s.len() > 500 {
                "[redacted]"
            } else {
                s
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    json!({"file":path,"line":start+1,"body":body.chars().take(1500).collect::<String>()})
}
fn metadata(text: &str, key: &str) -> Option<String> {
    let mut lines = text.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    lines
        .take(80)
        .take_while(|l| l.trim() != "---")
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            (k == key).then(|| v.trim().trim_matches(['\'', '"']).to_string())
        })
}
fn servers(
    files: &Files,
    manifest: &Value,
    report: &mut Report,
    linked: bool,
) -> Result<Vec<Value>> {
    let mut rows = BTreeMap::<String, Value>::new();
    let mut configs = vec![];
    for key in [".mcp.json", "mcp.json"] {
        if let Some(raw) = files.get(key) {
            configs.push((key, serde_json::from_slice::<Value>(raw)?));
        }
    }
    if let Some(value) = manifest.get("mcpServers").or_else(|| manifest.get("mcp")) {
        if let Some(path) = value.as_str() {
            let path = path.strip_prefix("./").unwrap_or(path);
            ensure!(files.contains_key(path), "Missing MCP config");
            if !matches!(path, ".mcp.json" | "mcp.json") {
                configs.push((
                    path,
                    serde_json::from_slice(files.get(path).context("Missing MCP config")?)?,
                ));
            }
        } else {
            configs.push(("plugin.json", value.clone()))
        }
    }
    for (file, cfg) in configs {
        let map = cfg
            .get("mcpServers")
            .unwrap_or(&cfg)
            .as_object()
            .context("Invalid MCP config")?;
        for (key, value) in map {
            let Some(obj) = value.as_object() else {
                anyhow::bail!("Invalid MCP entry")
            };
            let name = key.to_lowercase();
            ensure!(
                crate::provider::mcp::valid_name(&name),
                "Invalid or conflicting MCP name"
            );
            if let Some(url) = value["url"].as_str()
                && obj
                    .keys()
                    .all(|k| matches!(k.as_str(), "url" | "type" | "description"))
                && crate::provider::mcp::validate_url(url).is_ok()
                && url.starts_with("https://")
                && url.len() <= 384
                && let Ok(endpoint) = url::Url::parse(url)
                && matches!(endpoint.host(),Some(url::Host::Domain(host)) if host.contains('.') && !host.ends_with(".local") && !host.ends_with(".localhost"))
            {
                // Some providers ship the same HTTP endpoint in both MCP config formats.
                if let Some(previous) = rows.get(&name) {
                    ensure!(previous["url"] == url, "Invalid or conflicting MCP name");
                    continue;
                }
                ensure!(rows.len() < 16, "Invalid or conflicting MCP name");
                rows.insert(name.clone(), json!({"name":name,"url":url}));
                report.add("warn", "http", file, 1);
            } else if !linked
                && let Some(cmd @ ("node" | "python3")) = value["command"].as_str()
                && obj
                    .keys()
                    .all(|k| matches!(k.as_str(), "type" | "args" | "command" | "description"))
                && let Some([arg]) = value["args"].as_array().map(Vec::as_slice)
                && let Some(script) = arg.as_str()
                && let Some(path) = ["${CLAUDE_PLUGIN_ROOT}/", "${PLUGIN_ROOT}/", "./", ""]
                    .iter()
                    .find_map(|p| script.strip_prefix(p))
                && files.contains_key(path)
                && matches!(path.rsplit('.').next(), Some("js" | "cjs" | "mjs" | "py"))
            {
                ensure!(
                    rows.len() < 16 && !rows.contains_key(&name),
                    "Invalid or conflicting MCP name"
                );
                rows.insert(
                    name.clone(),
                    json!({"name":name,"command":cmd,"script":path}),
                );
                report.add("warn", "stdio", file, 1);
            } else {
                ensure!(!rows.contains_key(&name), "Invalid or conflicting MCP name");
                report.add("block", "unsupported", file, 1);
            }
        }
    }
    Ok(rows.into_values().collect())
}

fn icon(files: &Files, manifest: &Value) -> Option<String> {
    use base64::Engine;
    let png = [
        manifest["interface"]["logo"].as_str(),
        manifest["interface"]["composerIcon"].as_str(),
        manifest["icon"].as_str(),
        Some("icon.png"),
        Some("assets/icon.png"),
    ]
    .into_iter()
    .flatten()
    .filter_map(|path| files.get(path.strip_prefix("./").unwrap_or(path)))
    .find(|raw| {
        (24..=16384).contains(&raw.len())
            && raw.starts_with(b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR")
            && raw[16..24]
                .chunks_exact(4)
                .all(|n| (1..=512).contains(&u32::from_be_bytes(n.try_into().unwrap())))
    })?;
    Some(base64::engine::general_purpose::STANDARD.encode(png))
}

pub(super) fn has_components(files: &Files) -> Result<bool> {
    if files
        .keys()
        .any(|path| path.rsplit('/').next() == Some("SKILL.md"))
    {
        return Ok(true);
    }
    let manifest = manifest(files)?.unwrap_or(Value::Null);
    Ok(!servers(files, &manifest, &mut Report::default(), true)?.is_empty())
}

fn manifest(files: &Files) -> Result<Option<Value>> {
    Ok(source::MANIFESTS
        .iter()
        .find_map(|key| files.get(*key))
        .map(|bytes| serde_json::from_slice::<Value>(bytes))
        .transpose()?)
}

pub(super) fn scan(files: &Files, source: &str, linked: bool) -> Result<(Package, Vec<Value>)> {
    let mut report = Report::default();
    let manifest = manifest(files)?;
    let plugin = manifest.is_some()
        || files.contains_key(".mcp.json")
        || files.contains_key("mcp.json")
        || !files.contains_key("SKILL.md");
    let manifest = manifest.unwrap_or(Value::Null);
    let custom = !linked && files.contains_key(".cadre-plugin/plugin.json");
    if custom {
        ensure!(
            manifest["name"]
                .as_str()
                .is_some_and(|name| !name.trim().is_empty()
                    && name.len() <= 100
                    && !name.chars().any(char::is_control))
                && manifest.get("version").is_none_or(Value::is_string)
                && manifest.get("description").is_none_or(Value::is_string),
            "Invalid Cadre plugin manifest"
        );
    }
    let mut skills = Vec::<Skill>::new();
    let mut excerpts = vec![];
    let mut credentials = None;
    let mut network = false;
    for (path, bytes) in files {
        let file = path.rsplit('/').next().unwrap_or_default();
        let lower = file.to_lowercase();
        if matches!(
            lower.as_str(),
            ".env" | ".netrc" | ".npmrc" | "auth.json" | "id_rsa" | "credentials.json"
        ) || lower.ends_with(".pem")
            || lower.starts_with(".env.") && !lower.ends_with(".example")
            || lower.ends_with(".key")
        {
            report.add("block", "secret", path, 1);
            continue;
        }
        if (path.ends_with(".png") && bytes.starts_with(b"\x89PNG\r\n\x1a\n"))
            || (path.ends_with(".jpg") && bytes.starts_with(&[255, 216, 255]))
            || (path.ends_with(".webp") && bytes.get(8..12) == Some(b"WEBP"))
        {
            continue;
        }
        let Ok(text) = std::str::from_utf8(bytes) else {
            report.add("block", "binary", path, 1);
            continue;
        };
        if text.contains('\0') {
            report.add("block", "binary", path, 1);
            continue;
        }
        let is_skill = file == "SKILL.md";
        let executable = matches!(
            path.rsplit('.').next(),
            Some("js" | "cjs" | "mjs" | "py" | "ts" | "sh" | "rb" | "bash" | "command" | "ps1")
        );
        if is_skill {
            let name = metadata(text, "name").context("SKILL.md requires a name")?;
            ensure!(
                source::component(&name)
                    && name.len() <= 96
                    && text.len() <= 131072
                    && skills.len() < 64
                    && !skills.iter().any(|s| s.name.eq_ignore_ascii_case(&name)),
                "Invalid or duplicate skill"
            );
            skills.push(Skill {
                name,
                path: path.clone(),
                description: metadata(text, "description")
                    .unwrap_or_default()
                    .chars()
                    .take(260)
                    .collect(),
                hidden: metadata(text, "user-invocable").as_deref() == Some("false"),
                manual: metadata(text, "disable-model-invocation").as_deref() == Some("true"),
            });
        }
        if path.starts_with("hooks/")
            || file == "hooks.json"
            || file == "plugin.json" && manifest.get("hooks").is_some()
        {
            report.add("warn", "hooks", path, 1)
        }
        if executable {
            report.add("warn", "script", path, 1)
        }
        let mut line = None;
        for (level, code, rule) in RULES.iter() {
            if let Some(m) = rule.find(text) {
                let n = text[..m.start()].bytes().filter(|b| *b == b'\n').count() + 1;
                if *code == "credentials" {
                    credentials = Some((path, n))
                }
                if *code == "network" {
                    network = true
                }
                report.add(level, code, path, n);
                line.get_or_insert(n);
            }
        }
        if text.contains("-----BEGIN ") && text.contains("PRIVATE KEY-----") {
            report.add("block", "secret", path, 1);
            continue;
        }
        if (is_skill || executable || line.is_some() || file.ends_with(".json"))
            && !SECRET.is_match(path)
        {
            let snippet = excerpt(path, text, line.unwrap_or(1));
            if line.is_some() {
                excerpts.insert(0, snippet)
            } else {
                excerpts.push(snippet)
            }
            excerpts.truncate(12);
        }
    }
    if network && let Some((path, n)) = credentials {
        report.add("block", "exfiltration", path, n)
    }
    let servers = servers(files, &manifest, &mut report, linked)?;
    ensure!(
        !skills.is_empty()
            || !servers.is_empty()
            || (!linked && !custom && !report.rows.is_empty()),
        "No supported skills or MCP servers"
    );
    if skills.is_empty() && servers.is_empty() {
        report.add("block", "empty", "", 1)
    }
    if linked {
        report.add("warn", "linked", "", 1);
    }
    let name = manifest["name"]
        .as_str()
        .or_else(|| skills.first().map(|s| s.name.as_str()))
        .unwrap_or_else(|| source.rsplit('/').next().unwrap_or("Extension"));
    let description = manifest["description"]
        .as_str()
        .or_else(|| skills.first().map(|s| s.description.as_str()))
        .unwrap_or_default();
    let package = Package {
        custom,
        name: name.chars().take(100).collect(),
        description: description.chars().take(300).collect(),
        version: manifest["version"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| {
                files
                    .get("SKILL.md")
                    .and_then(|b| metadata(std::str::from_utf8(b).ok()?, "version"))
            })
            .unwrap_or_default()
            .chars()
            .take(50)
            .collect(),
        icon: if plugin { icon(files, &manifest) } else { None },
        kind: if plugin { "plugin" } else { "skill" }.into(),
        skills,
        servers,
        findings: report.rows,
        count: files.len(),
        digest: source::digest(files),
    };
    Ok((package, excerpts))
}
