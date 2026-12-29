use super::*;
use crate::{assets, command::required, turn::delegation};

const LIMIT: usize = 50 * 1024 * 1024;
const CHUNK: usize = 512 * 1024;

pub(super) struct Recording {
    encoder: Encoder,
    started_at: String,
    in_flight: Option<u64>,
    last_frame: tokio::time::Instant,
}

enum Encoder {
    Sibling { target: String, session: String },
    // The desktop relay is confined to its tab. Run the encoder in an empty, isolated page.
    Isolated(Box<Browser>),
}

impl Recording {
    async fn evaluate(&mut self, tab: &mut Tab, expression: &str) -> Result<Value> {
        let params = json!({"expression":expression,"awaitPromise":true,"returnByValue":true,"timeout":10000});
        let timeout = Duration::from_secs(10);
        let result = match &mut self.encoder {
            Encoder::Isolated(engine) => {
                tokio::time::timeout(timeout, engine.request("Runtime.evaluate", params)).await??
            }
            Encoder::Sibling { session, .. } => {
                let seq = tab
                    .browser
                    .send_to(session, "Runtime.evaluate", params)
                    .await?;
                tokio::time::timeout(timeout, tab.response(seq)).await??
            }
        };
        ensure!(result.get("exceptionDetails").is_none(), "Capture failed");
        Ok(result["result"]["value"].clone())
    }
    async fn export(&mut self, tab: &mut Tab, args: &Value) -> Result<Value> {
        let screenshot = tab
            .rpc(
                "Page.captureScreenshot",
                json!({"format":"jpeg","quality":80}),
            )
            .await?;
        let size = self
            .evaluate(tab, &format!("finish({})", screenshot["data"]))
            .await?
            .as_u64()
            .filter(|n| (1..=LIMIT as u64).contains(n))
            .context("Invalid recording size")? as usize;
        let mut bytes = Vec::with_capacity(size);
        for offset in (0..size).step_by(CHUNK) {
            let chunk = self
                .evaluate(tab, &format!("chunk({offset},{CHUNK})"))
                .await?;
            STANDARD.decode_vec(chunk.as_str().context("Bad recording chunk")?, &mut bytes)?;
        }
        ensure!(
            bytes.len() == size && bytes.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]),
            "Invalid WebM"
        );
        let app = tab.app.upgrade().context("Server closed")?;
        let file = assets::GuestFile::stage(&app, "preview.webm", "video/webm", bytes).await?;
        let mut guard = assets::Incoming::default();
        let mut db = app.store.connection()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        delegation::active(&tx, required(args, "threadId")?, required(args, "runId")?)?;
        let meta = file.save(&mut guard, &tx, &app.assets)?;
        let path = app.assets.path(&meta)?;
        tx.commit()?;
        guard.committed();
        Ok(
            json!({"id":meta["id"],"path":path,"mimeType":"video/webm","sizeBytes":size,"createdAt":Utc::now()}),
        )
    }
}

impl Tab {
    pub(super) async fn record(&mut self) -> Result<Value> {
        if self.recording.is_none() {
            let target = if self.browser.desktop().is_some() {
                None
            } else {
                let created = self
                    .rpc(
                        "Target.createTarget",
                        json!({"url":"about:blank","background":true}),
                    )
                    .await?;
                Some(required(&created, "targetId")?.to_owned())
            };
            let start = async {
                let encoder = if let Some(id) = &target {
                    let attached = self
                        .rpc(
                            "Target.attachToTarget",
                            json!({"targetId":id,"flatten":true}),
                        )
                        .await?;
                    Encoder::Sibling {
                        target: id.clone(),
                        session: required(&attached, "sessionId")?.to_owned(),
                    }
                } else {
                    let binary = self
                        .app
                        .upgrade()
                        .and_then(|app| app.preview.host.binary.clone())
                        .context("Recording requires Chrome or Chromium")?;
                    Encoder::Isolated(Box::new(Browser::new(&binary).await?))
                };
                let mut recorder = Recording {
                    encoder,
                    started_at: Utc::now().to_rfc3339(),
                    in_flight: None,
                    last_frame: tokio::time::Instant::now(),
                };
                let initial = self
                    .rpc(
                        "Page.captureScreenshot",
                        json!({"format":"jpeg","quality":80}),
                    )
                    .await?;
                let script = format!(
                    "{}\nstart({},{LIMIT})",
                    include_str!("recording.js"),
                    initial["data"]
                );
                ensure!(
                    recorder.evaluate(self, &script).await? == true,
                    "Cannot record"
                );
                self.recording = Some(recorder);
                self.cast().await
            }
            .await;
            if let Err(error) = start {
                self.recording = None;
                if let Some(id) = target {
                    self.browser
                        .send("Target.closeTarget", json!({"targetId":id}))
                        .await?;
                }
                return Err(error);
            }
        }
        let recorder = self.recording.as_ref().context("Missing recorder")?;
        Ok(json!({"recording":true,"startedAt":recorder.started_at,"maxSizeBytes":LIMIT}))
    }
    pub(super) async fn finish_recording(&mut self, args: &Value) -> Result<Value> {
        let mut recorder = self.recording.take().context("No recording")?;
        self.cast().await?;
        let result = recorder.export(self, args).await;
        match recorder.encoder {
            Encoder::Sibling { target, .. } => {
                self.browser
                    .send("Target.closeTarget", json!({"targetId":target}))
                    .await?;
            }
            Encoder::Isolated(mut engine) => engine.close().await,
        }
        result
    }
    pub(super) async fn capture(&mut self, event: &Value) -> Result<()> {
        let Some(recorder) = &mut self.recording else {
            return Ok(());
        };
        if let Some(seq) = recorder.in_flight {
            if event["id"] == seq {
                recorder.in_flight = None;
            }
        } else if event["method"] == "Page.screencastFrame"
            && recorder.last_frame.elapsed() >= Duration::from_millis(33)
        {
            let params = json!({"expression":format!("draw({})",event["params"]["data"]),"awaitPromise":true});
            match &mut recorder.encoder {
                Encoder::Sibling { session, .. } => {
                    recorder.in_flight = Some(
                        self.browser
                            .send_to(session, "Runtime.evaluate", params)
                            .await?,
                    )
                }
                Encoder::Isolated(engine) => {
                    tokio::time::timeout(
                        Duration::from_secs(2),
                        engine.request("Runtime.evaluate", params),
                    )
                    .await??;
                }
            }
            recorder.last_frame = tokio::time::Instant::now();
        }
        Ok(())
    }
}
