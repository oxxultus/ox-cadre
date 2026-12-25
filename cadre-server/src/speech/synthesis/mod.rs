mod cloud;
mod library;
mod native;
mod playback;
mod reader;
use super::*;
use anyhow::{Context, Result as AnyResult, ensure};
use std::{collections::HashMap, process::Stdio, sync::Arc};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
};

pub(super) struct Service {
    library: Arc<library::Library>,
    playback: playback::Sessions,
    reader: reader::Pool,
    tasks: Arc<Semaphore>,
}
impl Service {
    pub(super) fn new(dir: &std::path::Path) -> Self {
        Self {
            library: Arc::new(library::Library::new(dir)),
            playback: Default::default(),
            reader: Default::default(),
            tasks: Arc::new(Semaphore::new(3)),
        }
    }
}
pub(super) fn routes() -> Router<App> {
    Router::new().nest(
        "/api/voice/synthesis",
        Router::new()
            .route("/{provider}/models", get(models))
            .route("/{provider}/stream", post(start))
            .route("/timings", post(playback::timings))
            .route("/audio", get(playback::audio))
            .route("/math", post(math))
            .route("/local/prepare", post(library::prepare))
            .route("/local/models/{action}", post(library::change)),
    )
}
fn error(provider: &str, reason: &str) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({"_tag":"SpeechSynthesisError","provider":provider,"reason":reason})),
    )
        .into_response()
}
fn provider(name: &str) -> Result<(), Response> {
    if matches!(name, "local" | "xai" | "openrouter" | "elevenlabs") {
        Ok(())
    } else {
        Err(invalid("invalid_command"))
    }
}
async fn models(State(app): State<App>, headers: HeaderMap, Path(name): Path<String>) -> Reply {
    let permission = access(&app, &headers, false)?;
    provider(&name)?;
    let lib = &app.speech.synthesis.library;
    let mut catalog = if name == "local" {
        lib.catalog(permission.file_read).await
    } else {
        cloud::catalog(&app, &name).await
    };
    lib.timing_model(&mut catalog, permission.file_read).await;
    Ok(Json(catalog).into_response())
}

#[derive(serde::Deserialize, serde::Serialize)]
struct Input {
    text: String,
    model: String,
    voice: String,
    speed: f64,
    language: String,
    #[serde(default)]
    from: usize,
}
impl Input {
    fn valid(&self) -> bool {
        let size = self.text.encode_utf16().count();
        (1..=32000).contains(&size)
            && self.from <= size
            && !self.text.contains('\0')
            && [self.model.as_str(), self.voice.as_str()]
                .iter()
                .all(|s| s.encode_utf16().count() <= 160 && !s.contains(char::is_control))
            && (0.7..=1.5).contains(&self.speed)
            && valid_language(&self.language)
    }
}
fn valid_language(language: &str) -> bool {
    (2..=16).contains(&language.len())
        && language
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

async fn start(
    State(app): State<App>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(mut input): Json<Input>,
) -> Reply {
    let (p, expires, mut revoked) = app.auth.media(&headers, None).ok_or_else(auth::invalid)?;
    if !p.editable {
        return Err(auth::scope_required("orchestration:operate"));
    }
    provider(&name)?;
    if !input.valid() {
        return Err(invalid("invalid_command"));
    }
    let service = &app.speech.synthesis;
    let permit = service
        .tasks
        .clone()
        .try_acquire_owned()
        .map_err(|_| error(&name, "rate-limit"))?;
    // Offsets from the JS clients count UTF-16 code units, including surrogate pairs.
    if input.from != 0 {
        let text: Vec<_> = input.text.encode_utf16().collect();
        input.text =
            String::from_utf16(&text[input.from..]).map_err(|_| invalid("invalid_command"))?;
        if input.text.trim().is_empty() {
            return Err(invalid("invalid_command"));
        }
    }
    let deadline = tokio::time::sleep((expires - chrono::Utc::now()).to_std().unwrap_or_default());
    tokio::pin!(deadline);
    let open = async {
        if name == "local" {
            let job = service.library.job(&input).await?;
            Ok(playback::Source::Local(
                service
                    .reader
                    .open(job)
                    .await
                    .map_err(|_| error("local", "unavailable"))?,
            ))
        } else {
            cloud::request(&app, &name, &input).await
        }
    };
    let source = tokio::select! {biased;
        _=revoked.changed()=>return Err(auth::invalid()),
        _=&mut deadline=>return Err(auth::invalid()),
        source=open=>source?
    };
    let token = service
        .playback
        .start(
            source,
            input,
            revoked,
            expires,
            permit,
            service.library.aligner().await,
        )
        .await
        .map_err(|_| error(&name, "unavailable"))?;
    Ok(Json(json!({"token":token})).into_response())
}
async fn spawn(job: &Value) -> AnyResult<Child> {
    spawn_in(job, None).await
}
async fn spawn_in(job: &Value, directory: Option<&std::path::Path>) -> AnyResult<Child> {
    let mut command = Command::new(std::env::current_exe()?);
    if let Some(m) = job["model"].as_str().and_then(library::definition)
        && let Some(sha) = m["espeakData"]["sha256"].as_str()
        && let Some(path) = job["paths"][sha].as_str()
    {
        command.env("AUDIOCPP_ESPEAK_DATA", path);
        if let Some(dir) = std::path::Path::new(path).parent() {
            command.env("AUDIOCPP_ESPEAK_CACHE", dir.join("espeak-cache"));
        }
    }
    if let Some(dir) = directory {
        command.env("TMPDIR", dir).env("TEMP", dir).env("TMP", dir);
    }
    let mut child = command
        .arg("__read-worker")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut pipe = child.stdin.take().context("Worker pipe unavailable")?;
    pipe.write_all(&serde_json::to_vec(job)?).await?;
    pipe.write_all(b"\n").await?;
    if directory.is_some() {
        child.stdin = Some(pipe)
    } else {
        pipe.shutdown().await?
    }
    Ok(child)
}
async fn math(State(app): State<App>, headers: HeaderMap, Json(data): Json<Value>) -> Reply {
    access(&app, &headers, false)?;
    let _permit = app
        .speech
        .synthesis
        .tasks
        .try_acquire()
        .map_err(|_| invalid("speech_busy"))?;
    let bad = || invalid("invalid_command");
    let formulas = data["formulas"].as_array().ok_or_else(bad)?;
    if !data["language"].as_str().is_some_and(valid_language)
        || formulas.len() > 1000
        || formulas.iter().any(|f| {
            !f["display"].is_boolean()
                || f["tex"]
                    .as_str()
                    .is_none_or(|s| s.encode_utf16().count() > 32000)
        })
    {
        return Err(bad());
    }
    let mut child = spawn(&json!({"math":data})).await.map_err(|_| internal())?;
    let mut lines = BufReader::new(child.stdout.take().ok_or_else(internal)?).lines();
    let mut words = vec![];
    let _ = tokio::time::timeout(Duration::from_secs(15), async {
        while let Ok(Some(line)) = lines.next_line().await {
            if let Ok(word) = serde_json::from_str::<Option<String>>(&line) {
                words.push(word);
            }
        }
    })
    .await;
    words.resize(formulas.len(), None);
    Ok(Json(json!({"words":words})).into_response())
}
pub(crate) fn worker() -> AnyResult<()> {
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    let task: Value = serde_json::from_str(&line)?;
    let data = &task["math"];
    if data.is_null() {
        return native::run(&task);
    }
    libmathcat::set_rules_dir("Rules")?;
    let lang = data["language"]
        .as_str()
        .context("Missing language")?
        .split(['-', '_'])
        .next()
        .unwrap_or("en");
    if libmathcat::set_preference("Language", lang).is_err() {
        libmathcat::set_preference("Language", "en")?
    }
    for formula in data["formulas"].as_array().context("Missing formulas")? {
        let tex = formula["tex"].as_str().context("Missing TeX")?;
        let style = if formula["display"] == true {
            latex2mathml::DisplayStyle::Block
        } else {
            latex2mathml::DisplayStyle::Inline
        };
        let words = std::panic::catch_unwind(|| {
            let xml = latex2mathml::latex_to_mathml(tex, style).ok()?;
            libmathcat::set_mathml(xml).ok()?;
            libmathcat::get_spoken_text()
                .ok()
                .filter(|s| s.len() <= 64000)
        })
        .ok()
        .flatten();
        println!("{}", serde_json::to_string(&words)?);
    }
    Ok(())
}
