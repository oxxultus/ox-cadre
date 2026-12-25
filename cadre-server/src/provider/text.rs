use anyhow::{Result, ensure};
use cadre_provider_core::{Decision, End, PromptEvent, Usage};
use serde_json::{Value, json};
use tokio::sync::mpsc;

pub(super) async fn generate<F: Future<Output = ()> + Send>(
    client: &mut super::Session,
    prompt: String,
    schema: &Value,
    mut record: impl FnMut(Usage) -> F,
) -> Result<String> {
    let (tx, mut rx) = mpsc::channel(16);
    let answer = async move {
        let mut text = String::new();
        while let Some(event) = rx.recv().await {
            match event {
                PromptEvent::Text(chunk) => {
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
    let send = async {
        if let super::Session::Codex(c) = client {
            return c
                .prompt_with_schema(
                    vec![json!({"type":"text","text":prompt})],
                    tx,
                    false,
                    &Value::Null,
                    schema,
                )
                .await;
        }
        let text = if schema.is_null() {
            prompt
        } else {
            format!(
                "{prompt}\nReturn only a JSON object matching this schema, without Markdown.\n{schema}"
            )
        };
        client
            .prompt(
                vec![json!({"type":"text","text":text})],
                tx,
                false,
                &Value::Null,
            )
            .await
    };
    let (end, text) = tokio::try_join!(send, answer)?;
    ensure!(matches!(end, End::Complete), "Text generation interrupted");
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
}
