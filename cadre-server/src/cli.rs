mod ssh;
use super::*;
use anyhow::bail;
use clap::Parser;
pub(super) use ssh::run as ssh_helper;
use std::{env, ffi::OsString, net::IpAddr, time::Duration};

#[derive(Parser)]
#[command(name = "cadre serve")]
pub(super) struct Serve {
    #[arg(long, alias = "home-dir", env = "CADRE_HOME", hide_env_values = true)]
    base_dir: Option<PathBuf>,
    #[arg(long, env = "CADRE_PORT", default_value_t = 4775)]
    port: u16,
    #[arg(long, env = "T3CODE_HOST", default_value = "127.0.0.1")]
    host: String,
    #[arg(long)]
    dev_url: Option<String>,
    #[arg(long)]
    web_root: Option<PathBuf>,
    #[arg(long)]
    no_browser: bool,
    #[arg(long)]
    bootstrap_stdin: bool,
    #[arg(long)]
    log_level: Option<String>,
    #[arg(long)]
    dev_auth_token: Option<String>,
    #[arg(long)]
    read_only: bool,
    workspace: Option<PathBuf>,
}

fn base_dir(home: Option<PathBuf>, dev: bool) -> Result<PathBuf> {
    if let Some(dir) = home.or_else(|| env::var_os("CADRE_RUST_HOME").map(PathBuf::from)) {
        return Ok(dir);
    }
    let home = env::home_dir().context("Set CADRE_HOME")?;
    Ok(if dev {
        home.join(".cadre/dev")
    } else {
        home.join(".cadre")
    })
}

fn installed(name: &str) -> Option<PathBuf> {
    let program = format!("{name}{}", env::consts::EXE_SUFFIX);
    env::split_paths(&env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(&program))
        .find(|p| p.is_file())
}

pub(super) struct Launch {
    pub args: Vec<OsString>,
    pub dev_origin: Option<String>,
    pub routes: Option<direct::Routes>,
    pub workspace: Option<PathBuf>,
    pub dev_token: Option<String>,
}

fn dev_origin(raw: &str) -> Result<String> {
    let url = url::Url::parse(raw)?;
    ensure!(
        url.username().is_empty()
            && url.password().is_none()
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none()
            && (url.scheme() == "https"
                || (url.scheme() == "http"
                    && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")))),
        "Expected an exact loopback or HTTPS development origin"
    );
    Ok(url.origin().ascii_serialization())
}

pub(super) fn launch(dev: bool) -> Result<Launch> {
    let input = Serve::parse_from(env::args_os().skip(1));
    let home = base_dir(input.base_dir, dev)?;
    let built = env::var("T3CODE_BUILT_DEV").as_deref() == Ok("1");
    let web = input
        .dev_url
        .or_else(|| dev.then(|| env::var("VITE_DEV_SERVER_URL").ok()).flatten());
    let dev_origin = web.as_deref().map(dev_origin).transpose()?;
    let mut args: Vec<OsString> = vec![
        "cadre".into(),
        "--home-dir".into(),
        home.clone().into(),
        if input.bootstrap_stdin {
            "--bootstrap-stdin"
        } else {
            "--pair"
        }
        .into(),
        "--port".into(),
        input.port.to_string().into(),
    ];
    let packaged = env::current_exe()?
        .parent()
        .context("Missing executable directory")?
        .to_owned();
    let source = Path::new(env!("CARGO_MANIFEST_DIR"));
    let web_dir = input.web_root.or_else(|| {
        if dev && !built {
            return None;
        }
        let local = packaged.join("client");
        if local.is_dir() {
            return Some(local);
        }
        let asar = packaged.join("app.asar");
        let unpacked = packaged.join("app.asar.unpacked/cadre-desktop/web/dist");
        if unpacked.is_dir() {
            return Some(unpacked);
        }
        if asar.is_file() {
            return Some(asar);
        }
        let web = source.join("../cadre-desktop/web/dist");
        (cfg!(debug_assertions) && web.is_dir()).then_some(web)
    });
    if let Some(dir) = web_dir {
        args.extend(["--web-root".into(), dir.canonicalize()?.into()]);
    }
    if !input.read_only {
        args.extend(
            [
                "--editable",
                "--files",
                "--file-write",
                "--manage-providers",
                "--issue-trackers",
                "--manage-relay-client",
                "--connect-host",
            ]
            .map(OsString::from),
        );
        let agents = home.join("agents.json");
        let replay = source.join("scripts/dev-replay-agent.ts");
        if agents.is_file() {
            args.extend(["--acp-config".into(), agents.canonicalize()?.into()]);
        } else if dev
            && cfg!(debug_assertions)
            && replay.is_file()
            && let Some(node) = installed("node")
        {
            args.extend([
                "--acp-command".into(),
                node.into(),
                "--acp-arg".into(),
                replay.into(),
                "--acp-instance".into(),
                "devReplay".into(),
            ]);
            for model in [
                "multi-turn",
                "showcase",
                "question",
                "todo-list",
                "approval",
                "command-output",
                "bench-heavy",
                "bench-stream",
                "subagents",
                "background-shell",
            ] {
                args.extend(["--acp-model".into(), model.into()]);
            }
        } else {
            args.push("--discover-codex".into());
        }
        if let Some(git) = installed("git") {
            args.extend([
                "--git-command".into(),
                git.into(),
                "--git-write".into(),
                "--git-publish".into(),
                "--checkpoints".into(),
            ]);
            if let Some(gh) = installed("gh") {
                args.extend([
                    "--github-cli".into(),
                    gh.into(),
                    "--github-issues-write".into(),
                    "--github-reviews-write".into(),
                    "--github-repositories-write".into(),
                ]);
            }
        }
        let shell = env::var_os(if cfg!(windows) { "COMSPEC" } else { "SHELL" })
            .map(PathBuf::from)
            .filter(|p| p.is_absolute() && p.is_file())
            .or_else(|| installed("sh"));
        if let Some(shell) = shell {
            args.extend([
                "--terminal-shell".into(),
                shell.into(),
                "--preview-tunnel".into(),
            ]);
        }
    }
    let routes = match input.host.as_str() {
        "127.0.0.1" | "localhost" | "::1" | "[::1]" => None,
        host => {
            let all = matches!(host, "0.0.0.0" | "::" | "[::]");
            let networks = sysinfo::Networks::new_with_refreshed_list();
            let addresses: Vec<_> = networks
                .values()
                .flat_map(|net| net.ip_networks())
                .filter_map(|network| {
                    let IpAddr::V4(ip) = network.addr else {
                        return None;
                    };
                    (all || ip.to_string() == host).then_some(ip)
                })
                .collect();
            Some(direct::Routes::private(addresses, all)?)
        }
    };
    let dev_token = if dev && routes.is_none() {
        input
            .dev_auth_token
            .or_else(|| env::var("T3CODE_DEV_AUTH_TOKEN").ok())
            .filter(|v| v.len() >= 32)
    } else {
        None
    };
    Ok(Launch {
        args,
        dev_origin,
        routes,
        workspace: input.workspace,
        dev_token,
    })
}

#[derive(Parser)]
#[command(name = "cadre migrate-dev-db")]
struct Import {
    #[arg(long, alias = "home-dir", env = "CADRE_HOME")]
    base_dir: Option<PathBuf>,
    #[arg(long)]
    source: PathBuf,
}

pub(super) fn import() -> Result<()> {
    let input = Import::parse_from(env::args_os().skip(1));
    let dir = base_dir(input.base_dir, true)?.join("data");
    fs::create_dir_all(&dir)?;
    ensure!(
        dir.symlink_metadata()?.is_dir(),
        "Expected a dedicated directory"
    );
    let lock = fs::File::options()
        .create(true)
        .append(true)
        .open(dir.join("server.lock"))?;
    lock.try_lock()
        .context("Stop the destination server before importing")?;
    let source = rusqlite::Connection::open_with_flags(
        input.source,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let temp = tempfile::tempdir_in(&dir)?;
    let path = temp.path().join("statev2.sqlite");
    source.backup(rusqlite::MAIN_DB, &path, None)?;
    store::Store::import(&dir, &path)?;
    println!("Imported workspace into {}", dir.display());
    Ok(())
}

#[derive(Parser)]
#[command(name = "cadre")]
struct Request {
    #[arg(
        long,
        alias = "home-dir",
        env = "CADRE_HOME",
        global = true,
        hide_env_values = true
    )]
    base_dir: Option<PathBuf>,
    #[arg(long, global = true)]
    json: bool,
    #[arg(long, global = true)]
    token_only: bool,
    #[arg(long, global = true)]
    label: Option<String>,
    #[arg(long, global = true)]
    base_url: Option<String>,
    #[arg(long, global = true, default_value = "5m")]
    ttl: String,
    #[arg(long, global = true)]
    no_browser: bool,
    #[arg(long)]
    provider: Option<String>,
    #[arg(long)]
    model: Option<String>,
    #[arg(long)]
    title: Option<String>,
    #[arg(long)]
    worktree: Option<String>,
    #[arg(long)]
    wait: bool,
    action: Vec<String>,
}

fn duration(value: &str) -> Result<i64> {
    let (n, unit) = if let Some(n) = value.strip_suffix('m') {
        (n, 60)
    } else if let Some(n) = value.strip_suffix('h') {
        (n, 3600)
    } else {
        (value.trim_end_matches('s'), 1)
    };
    let secs = n.parse::<i64>()?.checked_mul(unit).context("Invalid TTL")?;
    ensure!(
        (1..=86400).contains(&secs),
        "Expected a TTL between 1 second and 24 hours"
    );
    Ok(secs)
}

pub(super) struct Runtime(PathBuf);
impl Drop for Runtime {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub(super) fn publish(dir: &Path, app: &App, origin: &str) -> Result<Runtime> {
    use std::io::Write;
    let path = dir.join("server-runtime.json");
    let mut f = tempfile::NamedTempFile::new_in(dir)?;
    writeln!(
        f,
        "{}",
        json!({"hostname":sysinfo::System::host_name(),"serverVersion":env!("CARGO_PKG_VERSION"), "pid":std::process::id(),"port":app.port,"origin":origin,"startedAt":app.started,"environmentId":app.config["environment"]["environmentId"],"key":app.cli_key})
    )?;
    f.persist(&path)?;
    Ok(Runtime(path))
}

pub(super) async fn request() -> Result<()> {
    let command = Request::parse();
    let home = base_dir(command.base_dir, false)?;
    let runtime: Value = serde_json::from_slice(
        &fs::read(home.join("data/server-runtime.json"))
            .context("Start Cadre before issuing commands")?,
    )?;
    let port = runtime["port"].as_u64().context("Invalid Cadre runtime")?;
    let cmd = command
        .action
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>();
    let action = match cmd.as_slice() {
        ["auth", "session", "issue"] => "session",
        ["auth", "pairing", "create"] | ["pair"] => "pair",
        ["doctor"] => "doctor",
        ["workflow", "list"] => "workflow.list",
        ["workflow", "start", _] => "workflow.start",
        ["workflow", "show", _] => "workflow.show",
        ["workflow", "resume", _] => "workflow.resume",
        ["workflow", "cancel", _] => "workflow.cancel",
        ["project", "add", _] => "project.add",
        ["thread", "start", _, _] => "thread.start",
        ["thread", "send", _, _] => "thread.send",
        ["thread", "show", _] => "thread.show",
        _ => bail!(
            "Expected pair, auth pairing create, auth session issue, project add, thread start/send/show, workflow list/start/show/cancel/resume or doctor"
        ),
    };
    let mut target = cmd.get(2).map(|x| x.to_string());
    if matches!(action, "project.add" | "thread.start")
        && let Some(value) = target.as_mut()
    {
        let path = Path::new(value);
        if path.is_dir() || action == "project.add" {
            *value = path
                .canonicalize()?
                .to_str()
                .context("Expected a UTF-8 path")?
                .to_owned();
        }
    }
    let origin = command
        .base_url
        .as_deref()
        .or_else(|| runtime["origin"].as_str())
        .context("Missing server address")?;
    let url = url::Url::parse(origin)?;
    ensure!(
        matches!(url.scheme(), "https" | "http")
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && url.path() == "/",
        "Invalid pairing address"
    );
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(if command.wait { 3600 } else { 30 }))
        .build()?;
    let response = client
        .post(format!("http://127.0.0.1:{port}/.well-known/cadre/cli"))
        .bearer_auth(runtime["key"].as_str().context("No local CLI configured")?)
        .json(
            &json!({"action":action,"label":command.label,"seconds":duration(&command.ttl)?,
            "target":target,"message":cmd.get(3),"title":command.title,"provider":command.provider,
            "model":command.model,"worktree":command.worktree,"wait":command.wait}),
        )
        .send()
        .await?;
    let status = response.status();
    let mut result: Value = response.json().await?;
    ensure!(
        status.is_success(),
        "{}",
        result["error"].as_str().unwrap_or("Local command rejected")
    );
    if action == "pair" {
        let token = result["credential"]
            .as_str()
            .context("Missing credential")?;
        let link = format!("{}/pair#token={token}", url.origin().ascii_serialization());
        if command.token_only {
            println!("{token}");
            return Ok(());
        }
        if !command.json {
            println!("Pair URL: {link}");
            return Ok(());
        }
        result["pairUrl"] = json!(link);
    } else if action == "session" {
        let token = result["access_token"]
            .as_str()
            .context("Missing session token")?;
        if !command.json || command.token_only {
            println!("{token}");
            return Ok(());
        }
        result["token"] = json!(token);
    }
    println!("{result}");
    if command.wait && !result["pendingRuntimeRequest"].is_null() {
        std::process::exit(2);
    }
    Ok(())
}
