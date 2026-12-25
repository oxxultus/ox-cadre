use super::{
    local::Local,
    upload::{Options, Recording},
    *,
};
use anyhow::{Context, Result as AnyResult, ensure};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use std::{process::Stdio, sync::Arc};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
};

struct Worker {
    process: Child,
    writer: ChildStdin,
    reader: BufReader<ChildStdout>,
    key: Value,
    used: Instant,
}
impl Worker {
    async fn line(&mut self) -> AnyResult<String> {
        let mut line = String::new();
        ensure!(
            self.reader.read_line(&mut line).await? > 0,
            "Speech process closed"
        );
        Ok(line)
    }
    async fn open(key: Value) -> AnyResult<Self> {
        let mut process = Command::new(std::env::current_exe()?)
            .arg("__speech-worker")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let mut writer = process.stdin.take().context("Missing speech input")?;
        let reader = BufReader::new(process.stdout.take().context("Missing speech output")?);
        writer.write_all(format!("{key}\n").as_bytes()).await?;
        let mut worker = Self {
            process,
            reader,
            writer,
            key,
            used: Instant::now(),
        };
        ensure!(
            worker.line().await?.trim() == "ready",
            "Speech engine unavailable"
        );
        Ok(worker)
    }
    async fn batch(&mut self, options: &Options, pcm: &[u8]) -> AnyResult<String> {
        let spec = json!({"language":options.speech_language,"bytes":pcm.len(),"translate":options.translate});
        self.writer
            .write_all(format!("{spec}\n").as_bytes())
            .await?;
        self.writer.write_all(pcm).await?;
        let value: Value = serde_json::from_str(&self.line().await?)?;
        Ok(value["text"]
            .as_str()
            .context("Invalid transcript")?
            .to_owned())
    }
    async fn feed(&mut self, pcm: &[u8]) -> AnyResult<Value> {
        self.writer.write_u32_le(pcm.len() as u32).await?;
        self.writer.write_all(pcm).await?;
        Ok(serde_json::from_str(&self.line().await?)?)
    }
    async fn live(
        &mut self,
        ws: &mut WebSocket,
        options: Options,
        width: usize,
        partial: bool,
    ) -> AnyResult<String> {
        let spec =
            json!({"language":options.speech_language,"stream":true,"translate":options.translate});
        self.writer
            .write_all(format!("{spec}\n").as_bytes())
            .await?;
        let streaming: bool = serde_json::from_str(&self.line().await?)?;
        let mut bytes = 0;
        let mut revision = 0;
        let mut pending = Vec::new();
        let mut committed = String::new();
        let mut silence = 0;
        post_frame(ws, json!({"type":"ready"})).await?;
        loop {
            let message = tokio::time::timeout(Duration::from_secs(120), ws.recv())
                .await?
                .context("Voice stream closed")??;
            match message {
                Message::Text(raw) => {
                    let command: Value = serde_json::from_str(&raw)?;
                    ensure!(command["type"] == "finish", "Unexpected command");
                    if streaming {
                        let full = self.feed(&[]).await?;
                        return Ok(options.clean(full.as_str().context("Invalid result")?));
                    }
                    if !pending.is_empty() {
                        append(&mut committed, self.batch(&options, &pending).await?);
                    }
                    return Ok(options.clean(&committed));
                }
                Message::Binary(chunk) => {
                    bytes += chunk.len();
                    ensure!(
                        !chunk.is_empty()
                            && chunk.len().is_multiple_of(width)
                            && chunk.len() <= 64000
                            && bytes <= 64 * 1024 * 1024,
                        "Invalid speech chunk"
                    );
                    let audio = upload::wav(chunk, width == 2).context("Invalid PCM")?;
                    let pcm = &audio[44..];
                    let mut text = Value::Null;
                    if streaming {
                        let mut preview = self.feed(pcm).await?;
                        if partial && preview.is_object() {
                            for key in ["committed", "tentative"] {
                                preview[key] =
                                    json!(options.clean(preview[key].as_str().unwrap_or_default()));
                            }
                            text = preview;
                        }
                    } else {
                        // For offline models, decode each phrase once. Bound the buffer even without pauses.
                        for s in pcm.chunks_exact(2) {
                            if i16::from_le_bytes([s[0], s[1]]).unsigned_abs() < 140 {
                                silence += 1
                            } else {
                                silence = 0
                            }
                        }
                        pending.extend_from_slice(pcm);
                        if pending.len() >= 30 * 32000
                            || (pending.len() >= 32000 && silence >= 6400)
                        {
                            let before = committed.len();
                            append(&mut committed, self.batch(&options, &pending).await?);
                            pending.clear();
                            silence = 0;
                            if partial && committed.len() > before {
                                text = json!({"committed":options.clean(&committed),"tentative":""})
                            }
                        }
                    }
                    revision += 1;
                    post_frame(ws, json!({"type":"update","revision":revision,"text":text}))
                        .await?;
                }
                Message::Ping(_) | Message::Pong(_) => {}
                _ => anyhow::bail!("Voice stream closed"),
            }
        }
    }
}
fn append(committed: &mut String, phrase: String) {
    if phrase.trim().is_empty() {
        return;
    }
    if !committed.is_empty() {
        committed.push(' ')
    }
    committed.push_str(phrase.trim());
}
pub(super) enum Work<'a> {
    Prepare,
    Batch(Recording),
    Live(&'a mut WebSocket, Options, usize, bool),
}
#[derive(Default)]
pub(super) struct Engine(Mutex<Option<Worker>>);
impl Engine {
    pub fn state(&self) -> &'static str {
        match self.0.try_lock() {
            Err(_) => "busy",
            Ok(slot) if slot.is_some() => "loaded",
            _ => "unloaded",
        }
    }
    pub async fn stop(&self) {
        self.0.lock().await.take();
    }
    pub async fn run(&self, local: &Arc<Local>, work: Work<'_>) -> Result<String, Response> {
        let timeout = if matches!(work, Work::Live(..)) {
            2400
        } else {
            300
        };
        if matches!(&work,Work::Batch(r) if r.format!="wav") {
            return Err(invalid("invalid_audio"));
        }
        let mut slot = self.0.try_lock().map_err(|_| invalid("speech_busy"))?;
        let (cfg, file) = local
            .selection()
            .await
            .ok_or_else(|| invalid("speech_unavailable"))?;
        let key = json!({"id":cfg.active()["id"],"file":file,"acceleration":cfg.acceleration});
        let operation = async {
            // Keep the child out of the cache until a complete reply. Cancelling a request
            // must discard unread bytes instead of passing a transcript to the next caller.
            let mut child = match slot.take() {
                Some(w) if w.key == key && w.process.id().is_some() => w,
                _ => Worker::open(key).await?,
            };
            let text = match work {
                Work::Prepare => String::new(),
                Work::Batch(r) => r
                    .options
                    .clean(&child.batch(&r.options, &r.bytes[44..]).await?),
                Work::Live(ws, opts, width, partial) => {
                    child.live(ws, opts, width, partial).await?
                }
            };
            let used = Instant::now();
            child.used = used;
            let mins = match cfg.timeout.as_str() {
                "min_2" => 2,
                "min_5" => 5,
                "min_10" => 10,
                "min_15" => 15,
                "hour_1" => 60,
                _ => 0,
            };
            if mins != 0 || cfg.timeout == "never" {
                *slot = Some(child);
                if mins != 0 {
                    let weak = Arc::downgrade(local);
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_secs(mins * 60)).await;
                        if let Some(local) = weak.upgrade() {
                            let mut slot = local.worker.0.lock().await;
                            if slot.as_ref().is_some_and(|w| w.used == used) {
                                slot.take();
                            }
                        }
                    });
                }
            }
            Ok::<_, anyhow::Error>(text)
        };
        tokio::time::timeout(Duration::from_secs(timeout), operation)
            .await
            .ok()
            .and_then(Result::ok)
            .ok_or_else(internal)
    }
}
pub(super) async fn transcribe(State(app): State<App>, headers: HeaderMap, body: Body) -> Reply {
    let (p, until, mut closed) = app.auth.media(&headers, None).ok_or_else(auth::invalid)?;
    if !p.editable {
        return Err(auth::scope_required("orchestration:operate"));
    }
    let _slot = app
        .speech
        .uploads
        .try_acquire()
        .map_err(|_| invalid("speech_busy"))?;
    let operation = async {
        let bytes = axum::body::to_bytes(body, 64 * 1024 * 1024)
            .await
            .map_err(|_| invalid("invalid_audio"))?;
        let audio = Recording::decode(bytes).ok_or_else(|| invalid("invalid_audio"))?;
        let local = &app.speech.local;
        let text = local.worker.run(local, Work::Batch(audio)).await?;
        Ok(Json(json!({"text":text})).into_response())
    };
    tokio::select! {biased;
        _=closed.changed()=>Err(auth::invalid()),
        _=tokio::time::sleep((until-chrono::Utc::now()).to_std().unwrap_or_default())=>Err(auth::invalid()),
        result=operation=>result
    }
}

#[derive(serde::Deserialize)]
pub(super) struct Ticket {
    #[serde(rename = "wsTicket")]
    ticket: Option<String>,
}
pub(super) async fn stream(
    State(app): State<App>,
    headers: HeaderMap,
    Query(q): Query<Ticket>,
    upgrade: WebSocketUpgrade,
) -> Reply {
    let (p, expires, mut cancelled) = app
        .auth
        .media(&headers, q.ticket.as_deref())
        .ok_or_else(auth::invalid)?;
    if !p.editable {
        return Err(auth::scope_required("orchestration:operate"));
    }
    Ok(upgrade.max_message_size(300_000).on_upgrade(move|mut ws|async move{
        tokio::select!{biased;
            _=cancelled.changed()=>{},
            _=tokio::time::sleep((expires-chrono::Utc::now()).to_std().unwrap_or_default())=>{},
            result=record(&app,&mut ws)=>if result.is_err(){
                let _=post_frame(&mut ws,json!({"type":"error","message":"Dictation failed. Check the selected model and microphone input."})).await;
            }
        }
    }))
}
async fn post_frame(ws: &mut WebSocket, value: Value) -> AnyResult<()> {
    ws.send(Message::Text(value.to_string().into())).await?;
    Ok(())
}
async fn record(app: &App, ws: &mut WebSocket) -> AnyResult<()> {
    let _slot = app.speech.uploads.try_acquire()?;
    let local = &app.speech.local;
    let Message::Text(raw) = tokio::time::timeout(Duration::from_secs(30), ws.recv())
        .await?
        .context("Missing voice start")??
    else {
        anyhow::bail!("Expected speech options")
    };
    let command: Value = serde_json::from_str(&raw)?;
    let opts: Options = serde_json::from_value(command["options"].clone())?;
    ensure!(
        command["type"] == "start" && opts.valid(),
        "Invalid speech request"
    );
    let width = match command.get("audioEncoding") {
        None => 4,
        Some(v) if v == "float32" => 4,
        Some(v) if v == "pcm16" => 2,
        _ => anyhow::bail!("Invalid encoding"),
    };
    let partial = command
        .get("partialText")
        .map(|v| v.as_bool().context("Invalid option"))
        .transpose()?
        .unwrap_or(true);
    let text = local
        .worker
        .run(local, Work::Live(ws, opts, width, partial))
        .await
        .map_err(|_| anyhow::anyhow!("Cannot transcribe"))?;
    post_frame(ws, json!({"type":"finished","text":text})).await
}
