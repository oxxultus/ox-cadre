use anyhow::{Result, ensure};
use cadre_provider_core::{Decision, End, PromptEvent, Usage};
use serde_json::Value;
use tokio::sync::mpsc;

pub(super) async fn generate<F: Future<Output = ()> + Send, S: Future<Output = Result<End>>>(
    send: impl FnOnce(mpsc::Sender<PromptEvent>) -> S,
    schema: &Value,
    mut record: impl FnMut(Usage) -> F,
) -> Result<String> {
    let (tx, mut rx) = mpsc::channel(16);
    let answer = async move {
        let mut text = String::new();
        let mut item_start = 0;
        while let Some(event) = rx.recv().await {
            let snapshot = matches!(event, PromptEvent::TextSnapshot(_));
            match event {
                PromptEvent::MessageBoundary => item_start = text.len(),
                PromptEvent::Text(chunk) | PromptEvent::TextSnapshot(chunk) => {
                    if snapshot {
                        text.truncate(item_start);
                    }
                    ensure!(
                        text.len() + chunk.len() <= 96 * 1024,
                        "Generated text too long"
                    );
                    text.push_str(&chunk)
                }
                PromptEvent::Request(_, reply) => {
                    let _ = reply.send(Decision::Decline);
                }
                PromptEvent::Usage(usage) => record(usage).await,
                _ => anyhow::bail!("Unexpected text generation action"),
            }
        }
        ensure!(!text.trim().is_empty(), "Missing generated text");
        if schema.is_null() {
            return Ok(text);
        }
        let body = text.trim();
        let body = body
            .strip_prefix("```json")
            .or_else(|| body.strip_prefix("```"))
            .and_then(|s| s.strip_suffix("```"))
            .unwrap_or(body);
        let parsed: Value = serde_json::from_str(body)?;
        ensure!(parsed.is_object(), "Expected a JSON object");
        Ok(parsed.to_string())
    };
    let (end, text) = tokio::try_join!(send(tx), answer)?;
    ensure!(matches!(end, End::Complete), "Text generation interrupted");
    Ok(text)
}
