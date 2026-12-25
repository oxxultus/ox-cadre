use super::*;
use std::{
    path::Path as FilePath,
    sync::{
        LazyLock,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::sync::watch;

static DEFS: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(include_str!("catalog.json")).unwrap());
fn definitions() -> &'static [Value] {
    DEFS["models"].as_array().unwrap()
}
pub(super) fn runtime() -> &'static Value {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        other => other,
    };
    &DEFS["runtime"][format!("{os}-{arch}")]
}
pub(super) fn definition(id: &str) -> Option<&'static Value> {
    if id.is_empty() {
        definitions().first()
    } else {
        definitions().iter().find(|v| v["id"] == id)
    }
}
fn files(id: &str) -> Vec<&'static Value> {
    let mut files = vec![runtime()];
    if id == "word-timing" {
        files.push(&DEFS["aligner"])
    } else if let Some(m) = definition(id) {
        files.push(&m["file"]);
        if m["espeakData"].is_object() {
            files.push(&m["espeakData"])
        }
        for voice in m["voices"].as_array().unwrap() {
            for file in [&voice["file"], &voice["clip"]["file"]] {
                if file.is_object() && !files.contains(&file) {
                    files.push(file)
                }
            }
        }
    }
    files
}
fn digest(file: &Value) -> &str {
    file["sha256"].as_str().unwrap()
}
type Links = HashMap<String, PathBuf>;
struct Transfer {
    id: String,
    cancel: watch::Sender<()>,
    bytes: Arc<AtomicU64>,
    complete: Arc<AtomicU64>,
}
pub(super) struct Library {
    root: PathBuf,
    transfer: Mutex<Option<Transfer>>,
    links: Mutex<Links>,
}
impl Library {
    pub fn new(dir: &FilePath) -> Self {
        let root = dir.join("read-aloud");
        let links = settings::read(&root.join("links.json"), json!({}))
            .ok()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        Self {
            root,
            transfer: Mutex::new(None),
            links: Mutex::new(links),
        }
    }
    fn path(&self, file: &Value, links: &Links) -> PathBuf {
        if file != runtime()
            && let Some(path) = links.get(digest(file))
        {
            return path.clone();
        }
        self.root.join(format!(
            "{}-{}",
            digest(file),
            file["filename"]
                .as_str()
                .unwrap()
                .rsplit('/')
                .next()
                .unwrap()
        ))
    }
    fn present(&self, file: &Value, links: &Links) -> bool {
        self.path(file, links)
            .metadata()
            .is_ok_and(|m| m.is_file() && file["size"] == m.len())
    }
    fn state(&self, id: &str, links: &Links, dl: &Option<Transfer>, paths: bool) -> Value {
        let list = files(id);
        let primary = list[1];
        let mut size = 0;
        let mut installed = true;
        for file in list {
            let ready = self.present(file, links);
            if file != runtime() || !ready {
                size += file["size"].as_u64().unwrap()
            }
            installed &= ready;
        }
        let mut state = json!({"state":if installed{"installed"}else{"downloadable"},"size":size});
        if let Some(task) = dl.as_ref().filter(|d| d.id == id) {
            state["state"] = json!("downloading");
            state["downloaded"] =
                json!(task.complete.load(Ordering::Relaxed) + task.bytes.load(Ordering::Relaxed));
        }
        if paths && let Some(path) = links.get(digest(primary)) {
            state["linkedFrom"] = json!(path)
        }
        state
    }
    pub async fn timing_model(&self, catalog: &mut Value, paths: bool) {
        if catalog["wordTimings"].is_null() && runtime().is_object() {
            let transfer = self.transfer.lock().await;
            let links = self.links.lock().await;
            let state = self.state("word-timing", &links, &transfer, paths);
            if state["state"] == "installed" {
                catalog["wordTimings"] = json!("provider")
            }
            catalog["wordTimingModel"] = state;
        }
    }
    pub async fn catalog(&self, paths: bool) -> Value {
        let mut catalog = json!({
            "defaultModel": definitions()[0]["id"],
            "apiKeyProvider":null,
            "supportsModelSelection":true,
            "supportsVoiceSelection":true,
            "speedAppliedByProvider":true,
            "models":[]
        });
        if runtime().is_null() {
            catalog["error"] = json!("Unsupported speech runtime");
            return catalog;
        }
        let transfer = self.transfer.lock().await;
        let links = self.links.lock().await;
        let models = definitions()
            .iter()
            .map(|m| {
                let voices = m["voices"].as_array().unwrap();
                let names = voices
                    .iter()
                    .filter_map(|v| Some((v["id"].as_str()?, v["name"].as_str()?)))
                    .collect::<HashMap<_, _>>();
                let mut row = json!({
                    "id":m["id"], "name":m["name"],
                    "voices":voices.iter().map(|v|&v["id"]).collect::<Vec<_>>(),
                    "install":self.state(m["id"].as_str().unwrap(),&links,&transfer,paths),
                    "speedAppliedByProvider":m["appliesSpeed"]
                });
                for k in ["languages", "description", "recommended"] {
                    if !m[k].is_null() {
                        row[k] = m[k].clone()
                    }
                }
                if !names.is_empty() {
                    row["voiceNames"] = json!(names)
                }
                row
            })
            .collect::<Vec<_>>();
        catalog["models"] = json!(models);
        catalog
    }
    pub async fn job(&self, input: &Input) -> Result<Value, Response> {
        let m = definition(&input.model).ok_or_else(|| error("local", "model-unavailable"))?;
        if runtime().is_null() {
            return Err(error("local", "unavailable"));
        }
        let links = self.links.lock().await;
        let paths = files(&input.model)
            .into_iter()
            .map(|file| {
                if !self.present(file, &links) {
                    return Err(error("local", "missing-model"));
                }
                Ok((digest(file), self.path(file, &links)))
            })
            .collect::<Result<HashMap<_, _>, Response>>()?;
        Ok(json!({"input":input,"model":m["id"],"paths":paths}))
    }
    pub async fn aligner(&self) -> Option<Value> {
        if runtime().is_null() {
            return None;
        }
        let links = self.links.lock().await;
        let model = &DEFS["aligner"];
        (self.present(model, &links) && self.present(runtime(), &links))
            .then(|| json!({"model":self.path(model,&links),"runtime":self.path(runtime(),&links)}))
    }
    async fn install(self: &Arc<Self>, id: &str) -> Result<(), Response> {
        let mut transfer = self.transfer.lock().await;
        if transfer.is_some() {
            return Err(invalid("speech_busy"));
        }
        let (cancel, mut signal) = watch::channel(());
        let bytes = Arc::new(AtomicU64::new(0));
        let complete = Arc::new(AtomicU64::new(0));
        *transfer = Some(Transfer {
            id: id.into(),
            cancel,
            bytes: bytes.clone(),
            complete: complete.clone(),
        });
        drop(transfer);
        let list = files(id);
        let lib = self.clone();
        tokio::spawn(async move {
            let run = async {
                let mut links = lib.links.lock().await.clone();
                for file in list {
                    let path = lib.path(file, &links);
                    if lib.present(file, &links)
                        && tokio::task::spawn_blocking(move || local::verify(file, &path))
                            .await?
                            .is_ok()
                    {
                        continue;
                    }
                    if links.remove(digest(file)).is_some() {
                        lib.persist(links.clone()).await?
                    }
                    local::fetch(&lib.root, lib.path(file, &links), file, &bytes).await?;
                    complete.fetch_add(bytes.swap(0, Ordering::Relaxed), Ordering::Relaxed);
                }
                Ok::<_, anyhow::Error>(())
            };
            let result =
                tokio::select! {_=signal.changed()=>Ok(()),v=run=>v.map_err(|_|internal())};
            *lib.transfer.lock().await = None;
            result
        })
        .await
        .map_err(|_| internal())?
    }
    async fn persist(&self, links: Links) -> AnyResult<()> {
        std::fs::create_dir_all(&self.root)?;
        settings::save(&self.root.join("links.json"), &json!(links))?;
        *self.links.lock().await = links;
        Ok(())
    }
    async fn remove(&self, id: &str) -> AnyResult<()> {
        let mut links = self.links.lock().await.clone();
        let retained = definitions()
            .iter()
            .filter(|m| m["id"] != id && self.present(&m["file"], &links))
            .flat_map(|m| files(m["id"].as_str().unwrap()))
            .map(digest)
            .collect::<std::collections::HashSet<_>>();
        for file in files(id) {
            if file == runtime() || retained.contains(digest(file)) {
                continue;
            }
            links.remove(digest(file));
            let path = self.path(file, &Links::new());
            if path.try_exists()? {
                std::fs::remove_file(path)?
            }
        }
        self.persist(links).await
    }
}
pub(super) fn aligner_file() -> &'static Value {
    &DEFS["aligner"]
}

pub(super) async fn prepare(
    State(app): State<App>,
    headers: HeaderMap,
    Json(data): Json<Value>,
) -> Reply {
    access(&app, &headers, false)?;
    let service = &app.speech.synthesis;
    let _slot = service
        .tasks
        .try_acquire()
        .map_err(|_| invalid("speech_busy"))?;
    let model = data["model"]
        .as_str()
        .filter(|s| definition(s).is_some())
        .ok_or_else(|| invalid("invalid_command"))?;
    let input = Input {
        text: String::new(),
        model: model.to_string(),
        voice: String::new(),
        language: "auto".into(),
        speed: 1.,
        from: 0,
    };
    let job = service
        .library
        .job(&input)
        .await
        .map_err(|_| invalid("invalid_command"))?;
    service
        .reader
        .open(job)
        .await
        .map_err(|_| invalid("speech_unavailable"))?
        .release();
    Ok(StatusCode::NO_CONTENT.into_response())
}
pub(super) async fn change(
    State(app): State<App>,
    headers: HeaderMap,
    Path(action): Path<String>,
    Json(data): Json<Value>,
) -> Reply {
    let p = access(&app, &headers, true)?;
    let lib = &app.speech.synthesis.library;
    if runtime().is_null() {
        return Err(invalid("speech_unavailable"));
    }
    let bad = || invalid("invalid_command");
    let id = data["modelId"].as_str().unwrap_or_default();
    if action != "link" && (id.is_empty() || (id != "word-timing" && definition(id).is_none())) {
        return Err(bad());
    }
    match action.as_str() {
        "download" => lib.install(id).await?,
        "cancel" => {
            if let Some(t) = lib.transfer.lock().await.as_ref().filter(|t| t.id == id) {
                t.cancel.send_replace(());
            }
        }
        "remove" | "link" => {
            let transfer = lib.transfer.lock().await;
            if transfer.is_some() {
                return Err(invalid("speech_busy"));
            }
            if action == "remove" {
                app.speech.synthesis.reader.reset().await;
                lib.remove(id).await.map_err(|_| internal())?
            } else {
                if !p.file_read {
                    return Err(auth::scope_required(auth::FILE_READ));
                }
                let root = PathBuf::from(data["path"].as_str().ok_or_else(bad)?);
                if !root.is_absolute() {
                    return Err(bad());
                }
                let found = tokio::task::spawn_blocking(move || {
                    let mut found = Links::new();
                    let mut attempts = 0;
                    for entry in walkdir::WalkDir::new(root)
                        .max_depth(3)
                        .into_iter()
                        .take(4096)
                        .flatten()
                        .filter(|e| e.file_type().is_file())
                    {
                        let Ok(meta) = entry.metadata() else { continue };
                        for file in definitions()
                            .iter()
                            .map(|m| &m["file"])
                            .chain([aligner_file()])
                            .filter(|f| f["size"] == meta.len())
                        {
                            attempts += 1;
                            if attempts > 64 {
                                return found;
                            }
                            if local::verify(file, entry.path()).is_ok() {
                                found.insert(digest(file).into(), entry.path().to_owned());
                                break;
                            }
                        }
                    }
                    found
                })
                .await
                .map_err(|_| internal())?;
                if found.is_empty() {
                    return Err(invalid("speech_model_unmatched"));
                }
                let mut links = lib.links.lock().await.clone();
                links.extend(found);
                lib.persist(links).await.map_err(|_| internal())?;
            }
        }
        _ => return Err(bad()),
    }
    let mut result = lib.catalog(p.file_read).await;
    lib.timing_model(&mut result, p.file_read).await;
    Ok(Json(result).into_response())
}
