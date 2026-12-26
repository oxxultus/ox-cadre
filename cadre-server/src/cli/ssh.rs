use super::*;
use clap::Subcommand;
use std::{
    net::{SocketAddr, TcpStream},
    time::Instant,
};

#[derive(Parser)]
struct Ssh {
    #[command(subcommand)]
    task: Task,
}

#[derive(Subcommand)]
enum Task {
    PickPort {
        file: PathBuf,
        default_port: u16,
        window: u16,
    },
    WaitReady {
        port: u16,
        timeout: u64,
        probe: u64,
        #[arg(default_value = "127.0.0.1")]
        host: IpAddr,
    },
    RuntimePort {
        file: PathBuf,
    },
    KeepServer {
        file: PathBuf,
        pid: u32,
    },
    HomeOwned {
        home: PathBuf,
    },
    OwnerElsewhere {
        home: PathBuf,
    },
    UpdateRemaining {
        file: PathBuf,
    },
}

fn json_file(path: &Path) -> Result<Value> {
    ensure!(path.metadata()?.len() < 16384, "Invalid runtime record");
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn locked(dir: &Path) -> Result<bool> {
    let file = fs::File::open(dir.join("server.lock"))?;
    match file.try_lock_shared() {
        Ok(()) => Ok(false),
        Err(fs::TryLockError::WouldBlock) => Ok(true),
        Err(fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

pub(crate) async fn run() -> Result<()> {
    match Ssh::parse_from(env::args_os().skip(1)).task {
        Task::PickPort {
            file,
            default_port,
            window,
        } => {
            let start = fs::read_to_string(file)
                .ok()
                .and_then(|s| s.trim().parse().ok())
                .filter(|p| *p > 0)
                .unwrap_or(default_port);
            for port in (start..=u16::MAX).take(window.into()) {
                let addr = SocketAddr::from(([127, 0, 0, 1], port));
                if port > 0
                    && std::net::TcpListener::bind(addr).is_ok()
                    && TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_err()
                {
                    println!("{port}");
                    return Ok(());
                }
            }
            bail!("No available loopback port")
        }
        Task::WaitReady {
            port,
            timeout,
            probe,
            host,
        } => {
            ensure!(host.is_loopback(), "Expected a loopback host");
            let url = format!(
                "http://{}/.well-known/t3/environment",
                SocketAddr::new(host, port)
            );
            let client = reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()?;
            let start = Instant::now();
            let mut refused = true;
            let limit = Duration::from_millis(timeout);
            while start.elapsed() < limit {
                let remaining = limit.saturating_sub(start.elapsed());
                match client
                    .get(&url)
                    .timeout(remaining.min(Duration::from_millis(probe.max(1))))
                    .send()
                    .await
                {
                    Ok(mut response) if response.status().is_success() => {
                        // An interrupted desktop restart can close the socket after the headers.
                        while let Ok(chunk) = response.chunk().await {
                            if chunk.is_none() {
                                return Ok(());
                            }
                        }
                        refused = false;
                    }
                    Err(e) if e.is_connect() && !e.is_timeout() => {}
                    _ => refused = false,
                }
                tokio::time::sleep(Duration::from_millis(100).min(remaining)).await;
            }
            std::process::exit(if refused { 2 } else { 1 })
        }
        Task::RuntimePort { file } => {
            let data = json_file(&file)?;
            let pid = data["pid"]
                .as_u64()
                .filter(|p| *p > 0 && *p <= u32::MAX as u64)
                .context("Invalid PID")?;
            let port = data["port"]
                .as_u64()
                .filter(|p| (1..=65535).contains(p))
                .context("Invalid port")?;
            let url = url::Url::parse(data["origin"].as_str().context("No origin")?)?;
            ensure!(
                url.scheme() == "http"
                    && url.port_or_known_default() == Some(port as u16)
                    && locked(file.parent().context("Invalid runtime")?)?,
                "Inactive server"
            );
            let host = match url.host_str() {
                Some("127.0.0.1" | "localhost") => "127.0.0.1",
                Some("[::1]") => "::1",
                _ => bail!("Invalid origin"),
            };
            println!("{pid} {port} {host}");
        }
        Task::KeepServer { file, pid } => {
            let data = json_file(&file)?;
            let version = semver::Version::parse(
                data["serverVersion"]
                    .as_str()
                    .context("Unknown server version")?,
            )?;
            ensure!(
                pid > 0
                    && data["pid"] == pid
                    && version >= semver::Version::parse(env!("CARGO_PKG_VERSION"))?,
                "Server has changed"
            );
        }
        Task::HomeOwned { home } => {
            ensure!(locked(&home.join("data"))?, "Home is available")
        }
        Task::OwnerElsewhere { home } => {
            let dir = home.join("data");
            ensure!(locked(&dir)?, "Home is available");
            let data = json_file(&dir.join("server-runtime.json"))?;
            let name = data["hostname"].as_str().context("No hostname")?;
            ensure!(
                !name.is_empty()
                    && !name.contains(char::is_control)
                    && sysinfo::System::host_name().as_deref() != Some(name),
                "Local server"
            );
            println!("{name}");
        }
        Task::UpdateRemaining { file } => {
            if let Ok(data) = json_file(&file)
                && let (Some(start), Some(end)) =
                    (data["startedAt"].as_i64(), data["expiresAt"].as_i64())
            {
                let now = chrono::Utc::now().timestamp_millis();
                if start <= now && end > now {
                    println!("{}", (end - now).min(60000));
                }
            }
        }
    }
    Ok(())
}
