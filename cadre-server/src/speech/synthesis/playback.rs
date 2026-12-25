use super::*;
use axum::body::Bytes;
use base64::Engine as _;
use tokio::{
    io::AsyncReadExt,
    sync::{OwnedSemaphorePermit, watch},
};
use unicode_segmentation::UnicodeSegmentation;

pub(super) enum Source {
    Local(reader::Reader),
    Cloud(reqwest::Response, bool),
}
#[derive(Default)]
pub(super) struct Sessions(Arc<Mutex<HashMap<String, Arc<Session>>>>);
#[derive(Default)]
struct Audio {
    frames: Vec<(f64, Bytes)>,
    words: Vec<Value>,
    levels: Vec<Value>,
    seconds: f64,
    done: bool,
    revoked: bool,
    played: bool,
}
struct Session {
    audio: Mutex<Audio>,
    update: watch::Sender<()>,
    listeners: watch::Sender<usize>,
}
struct Listener(Arc<Session>);
impl Drop for Listener {
    fn drop(&mut self) {
        self.0.listeners.send_modify(|n| *n -= 1);
    }
}
impl Session {
    async fn idle(&self) {
        let mut changes = self.listeners.subscribe();
        let mut started = self.update.subscribe();
        loop {
            let active = *changes.borrow_and_update();
            if active > 0 {
                if changes.changed().await.is_err() {
                    return;
                }
                continue;
            }
            let audio = self.audio.lock().await;
            let ready = !audio.frames.is_empty();
            let done = audio.done;
            drop(audio);
            if !ready {
                if done || started.changed().await.is_err() {
                    return;
                }
                continue;
            }
            let grace = if done {
                120
            } else if self.audio.lock().await.played {
                5
            } else {
                30
            };
            if !matches!(
                tokio::time::timeout(Duration::from_secs(grace), changes.changed()).await,
                Ok(Ok(()))
            ) {
                return;
            }
        }
    }
}
impl Sessions {
    pub async fn start(
        &self,
        source: Source,
        input: Input,
        mut revoked: watch::Receiver<()>,
        expires: chrono::DateTime<chrono::Utc>,
        permit: OwnedSemaphorePermit,
        align: Option<Value>,
    ) -> AnyResult<String> {
        let token = auth::random_token();
        let session = Arc::new(Session {
            audio: Mutex::default(),
            update: watch::channel(()).0,
            listeners: watch::channel(0).0,
        });
        let id = token.clone();
        let sessions = self.0.clone();
        let mut guard = sessions.lock().await;
        if guard.len() >= 8 {
            let mut remove = None;
            for (key, s) in guard.iter() {
                if s.audio.lock().await.done && *s.listeners.borrow() == 0 {
                    remove = Some(key.clone());
                    break;
                }
            }
            guard.remove(&remove.context("Too many streams")?);
        }
        guard.insert(id, session.clone());
        drop(guard);
        let id = token.clone();
        let mut update = session.update.subscribe();
        let pending = session.clone();
        let (accepted, waiting) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let alive = async {
                let _ = tokio::time::timeout(
                    Duration::from_secs(300),
                    produce(source, &input, &session, align),
                )
                .await;
                drop(permit);
                {
                    let mut data = session.audio.lock().await;
                    data.done = true;
                    session.update.send_replace(());
                    session.listeners.send_modify(|_| {});
                }
                std::future::pending::<()>().await;
            };
            let unread = async {
                if waiting.await.is_ok() {
                    session.idle().await
                }
            };
            tokio::select! {
                _=alive=>{},
                _=unread=>{},
                _=tokio::time::sleep((expires-chrono::Utc::now()).to_std().unwrap_or_default())=>{},
                _=revoked.changed()=>{}
            }
            session.audio.lock().await.revoked = true;
            session.update.send_replace(());
            sessions.lock().await.remove(&id);
        });
        loop {
            let audio = pending.audio.lock().await;
            ensure!(!audio.revoked, "Session revoked");
            if !audio.frames.is_empty() {
                accepted
                    .send(())
                    .map_err(|_| anyhow::anyhow!("Stream closed"))?;
                return Ok(token);
            }
            ensure!(!audio.done, "No audio");
            drop(audio);
            update.changed().await?;
        }
    }
    async fn find(&self, key: &str) -> Option<Arc<Session>> {
        self.0.lock().await.get(key).cloned()
    }
}

#[derive(serde::Deserialize)]
pub(super) struct AudioQuery {
    token: Option<String>,
    at: Option<f64>,
}
pub(super) async fn audio(State(app): State<App>, Query(q): Query<AudioQuery>) -> Response {
    let Some(session) = app
        .speech
        .synthesis
        .playback
        .find(q.token.as_deref().unwrap_or_default())
        .await
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let at =
        q.at.filter(|n| n.is_finite() && *n > 0.)
            .unwrap_or_default();
    session.listeners.send_modify(|n| *n += 1);
    let listener = Listener(session.clone());
    session.audio.lock().await.played = true;
    let notified = session.update.subscribe();
    let data = futures_util::stream::unfold(
        (session, notified, 0usize, listener),
        move |(session, mut notified, mut cursor, listener)| async move {
            loop {
                let state = session.audio.lock().await;
                if state.revoked {
                    return None;
                }
                let mut chunk = Vec::new();
                while let Some((end, frame)) = state.frames.get(cursor) {
                    cursor += 1;
                    if *end > at {
                        chunk.extend_from_slice(frame)
                    }
                    if chunk.len() >= 32768 {
                        break;
                    }
                }
                if !chunk.is_empty() {
                    drop(state);
                    return Some((
                        Ok::<_, std::convert::Infallible>(chunk),
                        (session, notified, cursor, listener),
                    ));
                }
                if state.done {
                    return None;
                }
                drop(state);
                notified.changed().await.ok()?;
            }
        },
    );
    (
        [
            ("content-type", "audio/mpeg"),
            ("cache-control", "no-store, no-transform"),
        ],
        Body::from_stream(data),
    )
        .into_response()
}
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Timing {
    token: String,
    after: usize,
    levels_after: Option<usize>,
}
pub(super) async fn timings(
    State(app): State<App>,
    headers: HeaderMap,
    Json(q): Json<Timing>,
) -> Reply {
    access(&app, &headers, false)?;
    let Some(session) = app.speech.synthesis.playback.find(&q.token).await else {
        return Ok(Json(json!({"done":true,"words":[]})).into_response());
    };
    let mut notified = session.update.subscribe();
    let until = tokio::time::Instant::now() + Duration::from_secs(10);
    let mut expired = false;
    loop {
        let state = session.audio.lock().await;
        if state.revoked {
            return Ok(Json(json!({"done":true,"words":[]})).into_response());
        }
        if state.done
            || expired
            || state.words.len() > q.after
            || q.levels_after.is_some_and(|i| i < state.levels.len())
        {
            let mut result =
                json!({"done":state.done,"words":state.words.get(q.after..).unwrap_or_default()});
            if let Some(i) = q.levels_after {
                result["levels"] = json!(state.levels.get(i..).unwrap_or_default())
            }
            if state.done {
                result["durationSeconds"] = json!(state.seconds)
            }
            return Ok(Json(result).into_response());
        }
        drop(state);
        expired = !matches!(
            tokio::time::timeout_at(until, notified.changed()).await,
            Ok(Ok(()))
        );
    }
}

// Frame boundaries let native players reconnect at a playback time without byte ranges.
fn frame(bytes: &[u8]) -> Option<(usize, f64)> {
    let flags = bytes[1];
    let info = bytes[2];
    let version = (flags >> 3) & 3;
    if bytes[0] != 255 || flags & 0xe6 != 0xe2 || version == 1 {
        return None;
    }
    let rates = if version == 3 {
        [
            0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
        ]
    } else {
        [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160]
    };
    let kbps = *rates.get((info >> 4) as usize)?;
    if kbps == 0 {
        return None;
    }
    let rate = [44100, 48000, 32000].get(((info >> 2) & 3) as usize)?
        / match version {
            3 => 1,
            2 => 2,
            _ => 4,
        };
    let samples = if version == 3 { 1152 } else { 576 };
    Some((
        samples * 125 * kbps / rate + ((info >> 1) & 1) as usize,
        samples as f64 / rate as f64,
    ))
}
#[derive(Default)]
struct Output {
    buffer: Vec<u8>,
    total: usize,
    rate: u32,
    pcm: Vec<u8>,
    encoder: Option<Box<rusty_mp3::Mp3Encoder>>,
    time: f64,
    offset: usize,
    word: Option<(usize, f64, f64)>,
}
impl Output {
    async fn mp3(&mut self, session: &Session, bytes: &[u8]) -> AnyResult<()> {
        self.total += bytes.len();
        ensure!(
            self.total <= 16 * 1024 * 1024,
            "Speech output exceeds limit"
        );
        self.buffer.extend_from_slice(bytes);
        let mut pos = 0;
        let mut audio = session.audio.lock().await;
        while self.buffer.len() - pos >= 4 {
            let Some((len, seconds)) = frame(&self.buffer[pos..]) else {
                pos += 1;
                continue;
            };
            if self.buffer.len() - pos < len {
                break;
            }
            audio.seconds += seconds;
            let end = audio.seconds;
            ensure!(end <= 1800., "Speech duration exceeds limit");
            audio
                .frames
                .push((end, Bytes::copy_from_slice(&self.buffer[pos..pos + len])));
            pos += len;
        }
        self.buffer.drain(..pos);
        session.update.send_replace(());
        Ok(())
    }
    fn word(&mut self, audio: &mut Audio) {
        if let Some((start, begin, end)) = self.word.take() {
            audio.words.push(
                json!({"start":start,"end":self.offset,"startSeconds":begin,"endSeconds":end}),
            );
        }
    }
    async fn eleven(&mut self, session: &Session, line: &[u8]) -> AnyResult<()> {
        if line.iter().all(u8::is_ascii_whitespace) {
            return Ok(());
        }
        let item: Value = serde_json::from_slice(line)?;
        let alignment = &item["alignment"];
        if let Some(chars) = alignment["characters"].as_array() {
            let mut audio = session.audio.lock().await;
            let base = self.time;
            for (i, ch) in chars.iter().enumerate() {
                let text = ch.as_str().context("Missing character")?;
                let start = alignment["character_start_times_seconds"][i]
                    .as_f64()
                    .context("No timestamp")?;
                let end = alignment["character_end_times_seconds"][i]
                    .as_f64()
                    .context("No timestamp")?;
                if text.trim().is_empty() {
                    self.word(&mut audio)
                } else {
                    self.word
                        .get_or_insert((self.offset, base + start, base + end))
                        .2 = base + end;
                }
                self.offset += text.encode_utf16().count();
                ensure!(self.offset <= 64000, "Excessive character data");
                self.time = self.time.max(base + end);
            }
        }
        if let Some(encoded) = item["audio_base64"].as_str() {
            let bytes = base64::engine::general_purpose::STANDARD.decode(encoded)?;
            self.mp3(session, &bytes).await?;
        }
        Ok(())
    }
    async fn encode(
        &mut self,
        session: &Session,
        pcm: &[u8],
        rate: u32,
        channels: usize,
    ) -> AnyResult<()> {
        ensure!(
            [8000, 11025, 12000, 16000, 22050, 24000, 32000, 44100, 48000].contains(&rate)
                && matches!(channels, 1 | 2)
                && (self.rate == rate || self.rate == 0),
            "Invalid speech format"
        );
        self.rate = rate;
        let samples = pcm
            .chunks_exact(channels * 2)
            .map(|ch| {
                let sum = ch
                    .chunks_exact(2)
                    .map(|v| i16::from_le_bytes([v[0], v[1]]) as i32)
                    .sum::<i32>();
                (sum / channels as i32) as i16
            })
            .collect::<Vec<_>>();
        let start = self.pcm.len() / 2;
        ensure!(start + samples.len() <= 32_000_000, "Speech too long");
        self.pcm
            .extend(samples.iter().flat_map(|s| s.to_le_bytes()));
        let window = rate as usize / 20;
        let mut audio = session.audio.lock().await;
        for (i, block) in samples.chunks(window).enumerate() {
            let level = block
                .iter()
                .map(|v| v.unsigned_abs())
                .max()
                .unwrap_or_default() as f64
                / 32768.;
            audio
                .levels
                .push(json!({"seconds":(start+i*window)as f64/rate as f64,"level":level}));
        }
        drop(audio);
        let mut encoder = self
            .encoder
            .take()
            .unwrap_or_else(|| Box::new(rusty_mp3::Mp3Encoder::new(Default::default())));
        let (encoder, packets) = tokio::task::spawn_blocking(move || -> AnyResult<_> {
            if samples.is_empty() {
                encoder.finish()
            } else {
                encoder
                    .push_pcm_s16(&samples, 1, rate)
                    .map_err(|_| anyhow::anyhow!("Speech encoding failed"))?
            }
            let mut packets = Vec::new();
            while let Ok(packet) = encoder.next_packet() {
                packets.extend(packet)
            }
            Ok((encoder, packets))
        })
        .await??;
        self.encoder = Some(encoder);
        self.mp3(session, &packets).await
    }
    async fn align(&self, input: &Input, config: Value, session: &Session) -> AnyResult<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("voice.pcm");
        tokio::fs::write(&path, &self.pcm).await?;
        let mut job = json!({"align":config,"input":input,"rate":self.rate,"pcm":path});
        job["input"]["model"] = json!("");
        let child = spawn(&job).await?;
        let out = child.wait_with_output().await?;
        let times: Vec<[f64; 2]> = serde_json::from_slice(&out.stdout)?;
        let mut words = Vec::new();
        let mut end = 0;
        let mut offset = input.from;
        for ((i, w), t) in input.text.unicode_word_indices().zip(times) {
            let start = offset + input.text[end..i].encode_utf16().count();
            offset = start + w.encode_utf16().count();
            end = i + w.len();
            words.push(json!({"start":start,"end":offset,"startSeconds":t[0],"endSeconds":t[1]}));
        }
        session.audio.lock().await.words = words;
        Ok(())
    }
}
async fn produce(
    source: Source,
    input: &Input,
    session: &Session,
    align: Option<Value>,
) -> AnyResult<()> {
    let mut out = Output {
        offset: input.from,
        ..Default::default()
    };
    match source {
        Source::Local(mut child) => {
            let mut pipe = child.request(input).await?;
            loop {
                let rate = pipe.read_u32_le().await?;
                if rate == 0 {
                    break;
                }
                let n = pipe.read_u32_le().await? as usize;
                ensure!(
                    n > 0 && n <= 32768 && n.is_multiple_of(2),
                    "Invalid PCM block"
                );
                let mut bytes = vec![0; n];
                pipe.read_exact(&mut bytes).await?;
                out.encode(session, &bytes, rate, 1).await?;
            }
            child.release();
        }
        Source::Cloud(mut res, eleven) => {
            let mime = res
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_ascii_lowercase();
            let param = |name: &str| {
                mime.split(';')
                    .find_map(|p| p.trim().strip_prefix(name)?.parse::<u32>().ok())
            };
            let rate = param("rate=").unwrap_or(24000);
            let channels = param("channels=").unwrap_or(1) as usize;
            ensure!(matches!(channels, 1 | 2), "Invalid channels");
            let mut buf = Vec::new();
            let mut total = 0;
            while let Some(part) = res.chunk().await? {
                total += part.len();
                ensure!(total <= 96 * 1024 * 1024, "Speech response too large");
                if eleven {
                    buf.extend(&part);
                    let mut pos = 0;
                    while let Some(i) = buf[pos..].iter().position(|v| *v == b'\n') {
                        out.eleven(session, &buf[pos..pos + i]).await?;
                        pos += i + 1;
                    }
                    buf.drain(..pos);
                    ensure!(buf.len() <= 8 * 1024 * 1024, "Invalid speech data");
                } else if mime.starts_with("audio/mpeg") || mime.starts_with("audio/mp3") {
                    out.mp3(session, &part).await?
                } else {
                    buf.extend(&part);
                    let n = buf.len() / (2 * channels) * (2 * channels);
                    if n >= 4096 {
                        out.encode(session, &buf[..n], rate, channels).await?;
                        buf.drain(..n);
                    }
                }
            }
            if eleven {
                out.eleven(session, &buf).await?;
                out.word(&mut *session.audio.lock().await);
            } else if !buf.is_empty() {
                out.encode(session, &buf, rate, channels).await?
            }
        }
    }
    if out.encoder.is_some() {
        out.encode(session, &[], out.rate, 1).await?;
        if let Some(align) = align {
            out.align(input, align, session).await?
        }
    }
    Ok(())
}
