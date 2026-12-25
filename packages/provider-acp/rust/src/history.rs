use super::Session;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::path::Path;

#[derive(Default)]
pub(super) struct Replay {
    bytes: usize,
    messages: Vec<(bool, String)>,
}

impl Replay {
    pub(super) fn push(&mut self, update: &Value) -> Result<()> {
        let assistant = match update["sessionUpdate"].as_str() {
            Some("agent_message_chunk") => true,
            Some("user_message_chunk") => false,
            _ => return Ok(()),
        };
        let content = &update["content"];
        ensure!(content["type"] == "text", "Non-text history");
        let chunk = content["text"].as_str().context("Invalid history")?;
        if chunk.is_empty() {
            return Ok(());
        }
        self.bytes += chunk.len();
        ensure!(self.bytes <= 1024 * 1024, "History is too large");
        if self
            .messages
            .last()
            .is_none_or(|(role, _)| *role != assistant)
        {
            ensure!(self.messages.len() < 128, "Too many turns");
            self.messages.push((assistant, String::new()));
        }
        let text = &mut self.messages.last_mut().unwrap().1;
        text.push_str(chunk);
        ensure!(
            text.len() <= if assistant { 256 * 1024 } else { 64 * 1024 },
            "Message too large"
        );
        Ok(())
    }
}

impl Session {
    pub fn can_list(&self) -> bool {
        self.hello["agentCapabilities"]["sessionCapabilities"]["list"].is_object()
    }
    pub fn can_delete(&self) -> bool {
        self.hello["agentCapabilities"]["sessionCapabilities"]["delete"].is_object()
    }

    pub async fn list(&mut self, cwd: &Path, cursor: Option<&str>) -> Result<Value> {
        ensure!(self.can_list(), "Session listing unavailable");
        let mut params = json!({"cwd":cwd});
        if let Some(cursor) = cursor {
            ensure!(cursor.len() <= 65536, "Cursor too long");
            params["cursor"] = json!(cursor);
        }
        self.call("session/list", params, None).await
    }

    pub async fn delete(&mut self, id: &str) -> Result<()> {
        ensure!(self.can_delete(), "Session deletion unavailable");
        self.call("session/delete", json!({"sessionId":id}), None)
            .await?;
        Ok(())
    }

    pub async fn history(&mut self, cwd: &Path, id: &str) -> Result<Vec<(String, String)>> {
        self.replay = Some(Replay::default());
        let opened = self.open(cwd, "default", Some(id), &[]).await;
        let replay = self.replay.take().context("No replay")?;
        opened?;
        let mut pairs = Vec::new();
        for pair in replay.messages.chunks(2) {
            let [(false, user), (true, assistant)] = pair else {
                anyhow::bail!("Incomplete session history")
            };
            ensure!(
                !user.trim().is_empty() && !assistant.trim().is_empty(),
                "Empty session message"
            );
            pairs.push((user.clone(), assistant.clone()));
        }
        ensure!(!pairs.is_empty(), "Agent returned no history");
        Ok(pairs)
    }
}
