use super::{native, *};
use anyhow::{Context, Result as AnyResult, ensure};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    io::Read,
    path::Path,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::io::AsyncWriteExt;

const DEFAULT: &str = "handy-computer/parakeet-unified-en-0.6b-gguf";
static CATALOG: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(include_str!("catalog.json")).unwrap());
fn models() -> &'static [Value] {
    CATALOG["models"].as_array().unwrap()
}
pub(super) fn model(id: &str) -> Option<&'static Value> {
    models().iter().find(|m| m["id"] == id)
}
pub(super) fn verify(model: &Value, file: &Path) -> AnyResult<()> {
    let mut input = fs::File::open(file)?;
    let metadata = input.metadata()?;
    ensure!(
        metadata.is_file() && Some(metadata.len()) == model["size"].as_u64(),
        "Wrong speech model size"
    );
    let mut hash = Sha256::new();
    let mut block = vec![0; 256 * 1024];
    loop {
        let read = input.read(&mut block)?;
        if read == 0 {
            break;
        }
        hash.update(&block[..read]);
    }
    ensure!(
        format!("{:x}", hash.finalize()) == model["sha256"],
        "Unexpected speech model digest"
    );
    Ok(())
}

#[derive(serde::Serialize, serde::Deserialize, Clone)]
pub(super) struct Config {
    id: String,
    links: HashMap<String, PathBuf>,
    pub acceleration: String,
    pub timeout: String,
}
impl Config {
    pub(super) fn active(&self) -> &'static Value {
        model(&self.id).unwrap_or_else(|| model(DEFAULT).unwrap())
    }
}
struct Download {
    id: String,
    received: Arc<AtomicU64>,
    cancel: tokio::sync::watch::Sender<bool>,
}
pub(super) struct Local {
    root: PathBuf,
    config: Mutex<Config>,
    download: Mutex<Option<Download>>,
    pub worker: super::worker::Engine,
}
impl Local {
    pub(super) fn new(dir: &Path) -> Arc<Self> {
        let root = dir.join("speech");
        let config = settings::read(&root.join("settings.json"), Value::Null)
            .ok()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_else(|| Config {
                id: DEFAULT.into(),
                links: HashMap::new(),
                acceleration: "auto".into(),
                timeout: "min_15".into(),
            });
        Arc::new(Self {
            root,
            config: Mutex::new(config),
            download: Mutex::default(),
            worker: Default::default(),
        })
    }
    fn owned(&self, model: &Value) -> PathBuf {
        self.root
            .join(format!("{}.gguf", model["sha256"].as_str().unwrap()))
    }
    fn file(&self, cfg: &Config, model: &Value) -> Option<PathBuf> {
        let source = cfg
            .links
            .get(model["id"].as_str()?)
            .cloned()
            .unwrap_or_else(|| self.owned(model));
        let info = source.symlink_metadata().ok()?;
        (info.is_file() && Some(info.len()) == model["size"].as_u64()).then_some(source)
    }
    pub(super) async fn selection(&self) -> Option<(Config, PathBuf)> {
        let cfg = self.config.lock().await;
        Some((cfg.clone(), self.file(&cfg, cfg.active())?))
    }
    pub(super) async fn change(
        &self,
        edit: impl FnOnce(&mut Config) -> Result<(), Response>,
    ) -> Result<(), Response> {
        let mut cfg = self.config.lock().await;
        let mut next = cfg.clone();
        edit(&mut next)?;
        fs::create_dir_all(&self.root).map_err(|_| internal())?;
        settings::save(
            &self.root.join("settings.json"),
            &serde_json::to_value(&next).map_err(|_| internal())?,
        )
        .map_err(|_| internal())?;
        *cfg = next;
        drop(cfg);
        self.worker.stop().await;
        Ok(())
    }
    async fn status(&self) -> Value {
        if native::library().is_none() {
            return json!({"supported":false,"reason":"Install the Cadre desktop build for this platform."});
        }
        let cfg = self.config.lock().await;
        let active = cfg.active();
        let ready = self.file(&cfg, active).is_some();
        let state = self.worker.state();
        let gpu = cfg!(all(target_os = "macos", target_arch = "aarch64"));
        json!({"supported":true,"state":if !ready{"missing-model"}else if state=="busy"{"transcribing"}else{"ready"},
            "modelId":active["id"],"model":active["name"],"size":active["size"],"languages":active["languages"],
            "supportsLanguageDetection":active["supportsLanguageDetection"],"supportsTranslation":active["supportsTranslation"],
            "supportsStreaming":false,"supportsBufferedStreaming":true,"supportsModelLinking":true,"supportsStreamPcm16":true,
            "acceleration":cfg.acceleration,"modelLoadState":state,"modelUnloadTimeout":cfg.timeout,
            "gpuDevices":if gpu{json!([{"id":"metal","name":"Apple Metal"}])}else{json!([])},
            "benchmarkTier":if gpu&&cfg.acceleration!="cpu"{"accelerated"}else{"cpu"}})
    }
    async fn list(&self, files: bool) -> Value {
        let dl = self.download.lock().await;
        let cfg = self.config.lock().await;
        let rows = models()
            .iter()
            .map(|m| {
                let mut row = m.clone();
                let id = m["id"].as_str().unwrap();
                let ready = self.file(&cfg, m).is_some();
                let updating = dl.as_ref().filter(|d| d.id == id);
                row["state"] = if let Some(task) = updating {
                    let n = task.received.load(Ordering::Relaxed);
                    row["downloaded"] = json!(n);
                    if m["size"] == n {
                        json!("verifying")
                    } else {
                        json!("downloading")
                    }
                } else if ready {
                    json!("installed")
                } else {
                    json!("downloadable")
                };
                row["active"] = json!(ready && cfg.id == id);
                row["accuracy"] = json!(0);
                row["speed"] = json!(0);
                if files
                    && ready
                    && let Some(path) = cfg.links.get(id)
                {
                    row["linkedFrom"] = json!(path)
                }
                for key in ["sha256", "revision", "filename", "license"] {
                    row.as_object_mut().unwrap().remove(key);
                }
                row
            })
            .collect::<Vec<_>>();
        json!({"models":rows})
    }
    async fn fetch(&self, m: &Value, received: &AtomicU64) -> AnyResult<()> {
        fetch(&self.root, self.owned(m), m, received).await
    }
    async fn install(self: &Arc<Self>, m: &'static Value) -> Result<bool, Response> {
        let mut current = self.download.lock().await;
        if current.is_some() {
            return Err(invalid("speech_busy"));
        }
        let (cancel, mut stopped) = tokio::sync::watch::channel(false);
        let id = m["id"].as_str().unwrap().to_owned();
        let received = Arc::new(AtomicU64::new(0));
        *current = Some(Download {
            id: id.clone(),
            received: received.clone(),
            cancel,
        });
        drop(current);
        let local = self.clone();
        tokio::spawn(async move {
            let result = tokio::select! {biased;
                _=stopped.changed()=>Ok(true),
                result=local.fetch(m,&received)=>result.map(|_|false).map_err(|_|internal()),
            };
            let result = if matches!(result, Ok(false)) {
                local
                    .change(|cfg| {
                        cfg.links.remove(&id);
                        cfg.id = id;
                        Ok(())
                    })
                    .await
                    .map(|_| false)
            } else {
                result
            };
            *local.download.lock().await = None;
            result
        })
        .await
        .map_err(|_| internal())?
    }
}

fn discover(source: &Path) -> AnyResult<Vec<(String, PathBuf)>> {
    ensure!(source.is_absolute(), "Expected an absolute model path");
    let mut found = vec![];
    let root = source.canonicalize()?;
    let mut remaining = 64;
    for entry in walkdir::WalkDir::new(root)
        .max_depth(3)
        .into_iter()
        .take(4096)
        .flatten()
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let size = entry.metadata()?.len();
        for m in models().iter().filter(|m| m["size"] == size) {
            if remaining == 0 {
                return Ok(found);
            }
            remaining -= 1;
            if verify(m, entry.path()).is_ok() {
                found.push((
                    m["id"].as_str().context("Missing model ID")?.into(),
                    entry.path().into(),
                ));
                break;
            }
        }
    }
    Ok(found)
}
pub(super) fn routes() -> Router<App> {
    Router::new()
        .route("/api/voice/status", get(status))
        .route("/api/voice/models", get(list))
        .route("/api/voice/models/{action}", post(update))
        .route("/api/voice/acceleration", post(acceleration))
        .route("/api/voice/model-unload-timeout", post(timeout))
        .route("/api/voice/transcribe", post(super::worker::transcribe))
        .route("/ws/voice", get(super::worker::stream))
}
async fn status(State(app): State<App>, headers: HeaderMap) -> Reply {
    access(&app, &headers, false)?;
    Ok(Json(app.speech.local.status().await).into_response())
}
async fn list(State(app): State<App>, headers: HeaderMap) -> Reply {
    let p = access(&app, &headers, false)?;
    Ok(Json(app.speech.local.list(p.file_read).await).into_response())
}
async fn acceleration(
    State(app): State<App>,
    headers: HeaderMap,
    Json(data): Json<Value>,
) -> Reply {
    access(&app, &headers, true)?;
    let local = &app.speech.local;
    let value = data["acceleration"]
        .as_str()
        .filter(|s| {
            matches!(*s, "auto" | "cpu")
                || (*s == "gpu:metal" && cfg!(all(target_os = "macos", target_arch = "aarch64")))
        })
        .ok_or_else(|| invalid("invalid_command"))?;
    local
        .change(|c| {
            c.acceleration = value.into();
            Ok(())
        })
        .await?;
    Ok(Json(local.status().await).into_response())
}
async fn timeout(State(app): State<App>, headers: HeaderMap, Json(data): Json<Value>) -> Reply {
    access(&app, &headers, true)?;
    let local = &app.speech.local;
    let value = data["timeout"]
        .as_str()
        .filter(|s| {
            matches!(
                *s,
                "immediately" | "never" | "min_2" | "min_5" | "min_10" | "min_15" | "hour_1"
            )
        })
        .ok_or_else(|| invalid("invalid_command"))?;
    local
        .change(|c| {
            c.timeout = value.into();
            Ok(())
        })
        .await?;
    Ok(Json(local.status().await).into_response())
}
async fn update(
    State(app): State<App>,
    headers: HeaderMap,
    axum::extract::Path(action): axum::extract::Path<String>,
    body: Body,
) -> Reply {
    let p = access(&app, &headers, action != "prepare")?;
    let local = &app.speech.local;
    if action == "prepare" {
        local.worker.run(local, worker::Work::Prepare).await?;
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    if action == "unload" {
        local.worker.stop().await;
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    let bytes = axum::body::to_bytes(body, 16384)
        .await
        .map_err(|_| invalid("invalid_command"))?;
    let data: Value = serde_json::from_slice(&bytes).map_err(|_| invalid("invalid_command"))?;
    if action == "link" {
        if !p.file_read {
            return Err(auth::scope_required(auth::FILE_READ));
        }
        let path = PathBuf::from(
            data["path"]
                .as_str()
                .filter(|s| s.len() <= 4096)
                .ok_or_else(|| invalid("invalid_command"))?,
        );
        let _permit = app
            .readers
            .clone()
            .try_acquire_owned()
            .map_err(|_| invalid("speech_busy"))?;
        let links = tokio::task::spawn_blocking(move || discover(&path))
            .await
            .ok()
            .and_then(Result::ok)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| invalid("speech_model_unmatched"))?;
        local
            .change(|cfg| {
                cfg.id = links[0].0.clone();
                cfg.links.extend(links);
                Ok(())
            })
            .await?;
        return Ok(Json(local.list(p.file_read).await).into_response());
    }
    let id = data["modelId"].as_str().unwrap_or_default();
    let m = model(id).ok_or_else(|| invalid("invalid_command"))?;
    let mut cancelled = false;
    match action.as_str() {
        "download" => cancelled = local.install(m).await?,
        "cancel" => {
            if let Some(task) = local.download.lock().await.as_ref().filter(|t| t.id == id) {
                task.cancel.send_replace(true);
            }
        }
        "select" => {
            local
                .change(|cfg| {
                    if local.file(cfg, m).is_none() {
                        return Err(invalid("speech_unavailable"));
                    }
                    cfg.id = id.to_owned();
                    Ok(())
                })
                .await?
        }
        "remove" => {
            let dl = local.download.lock().await;
            if dl.as_ref().is_some_and(|d| d.id == id) {
                return Err(invalid("speech_busy"));
            }
            local
                .change(|cfg| {
                    if cfg.links.remove(id).is_none() {
                        let path = local.owned(m);
                        if path.try_exists().map_err(|_| internal())? {
                            fs::remove_file(path).map_err(|_| internal())?;
                        }
                    }
                    if cfg.id == id {
                        cfg.id = models()
                            .iter()
                            .find(|m| local.file(cfg, m).is_some())
                            .and_then(|m| m["id"].as_str())
                            .unwrap_or(DEFAULT)
                            .into();
                    }
                    Ok(())
                })
                .await?;
        }
        _ => return Err(invalid("invalid_command")),
    }
    let mut list = local.list(p.file_read).await;
    if action == "download" {
        list["cancelled"] = json!(cancelled)
    }
    Ok(Json(list).into_response())
}

pub(super) async fn fetch(
    root: &Path,
    destination: PathBuf,
    m: &Value,
    received: &AtomicU64,
) -> AnyResult<()> {
    let text = |key: &str| m[key].as_str().unwrap();
    let url = m["url"].as_str().map(str::to_owned).unwrap_or_else(|| {
        format!(
            "https://huggingface.co/{}/resolve/{}/{}",
            text("id"),
            text("revision"),
            text("filename")
        )
    });
    let size = m["size"].as_u64().unwrap();
    let client = reqwest::Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(60))
        .build()?;
    let mut response = client.get(url).send().await?.error_for_status()?;
    ensure!(
        response.content_length().is_none_or(|n| n == size),
        "Unexpected download size"
    );
    tokio::fs::create_dir_all(root).await?;
    let temp = settings::private_file(root, ".part")?;
    let mut output = tokio::fs::File::from_std(temp.reopen()?);
    let mut digest = Sha256::new();
    let mut count = 0u64;
    while let Some(bytes) = response.chunk().await? {
        count += bytes.len() as u64;
        ensure!(count <= size, "Download exceeded model size");
        digest.update(&bytes);
        output.write_all(&bytes).await?;
        received.store(count, Ordering::Relaxed)
    }
    ensure!(
        size == count && format!("{:x}", digest.finalize()) == text("sha256"),
        "Wrong model digest"
    );
    output.flush().await?;
    output.sync_all().await?;
    drop(output);
    temp.persist(destination)?;
    Ok(())
}
