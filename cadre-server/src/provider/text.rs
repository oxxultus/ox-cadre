use anyhow::{Result, ensure};
use cadre_provider_core::{Activity, Decision, End, Plan, PromptEvent, Usage};
use serde_json::Value;
use tokio::sync::mpsc;

pub(super) async fn generate<F: Future<Output = ()> + Send, S: Future<Output = Result<End>>>(
    send: impl FnOnce(mpsc::Sender<PromptEvent>) -> S,
    schema: &Value,
    room: bool,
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
                // Research progress is not reply text or a request to grant access.
                PromptEvent::Activity(Activity::Tool { .. })
                | PromptEvent::Plan(Plan::Todo { .. })
                    if room => {}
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

#[tokio::test]
async fn room_research_keeps_only_text_and_declines_permission_requests() -> Result<()> {
    use cadre_provider_core::PromptRequest;
    let send = |tx: mpsc::Sender<PromptEvent>| async move {
        let (reply, decision) = tokio::sync::oneshot::channel();
        tx.send(PromptEvent::Activity(Activity::Tool {
            id: "search".into(),
            name: Some("Research".into()),
            app: None,
            input: None,
            output: Some(Value::from("raw tool data")),
            status: "completed",
        }))
        .await
        .unwrap();
        tx.send(PromptEvent::Request(
            PromptRequest::Questions(vec![]),
            reply,
        ))
        .await
        .unwrap();
        assert!(matches!(decision.await?, Decision::Decline));
        tx.send(PromptEvent::Text("**evidence**".into()))
            .await
            .unwrap();
        Ok(End::Complete)
    };
    assert_eq!(
        generate(send, &Value::Null, true, |_| async {}).await?,
        "**evidence**"
    );
    Ok(())
}
