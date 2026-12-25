use super::{Session, text};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{collections::HashSet, path::Path};

pub struct Conversation {
    pub id: String,
    pub cwd: String,
    pub model: String,
    pub title: String,
    pub updated: i64,
}

fn metadata(item: &Value) -> Option<Conversation> {
    let id = text(&item["id"]).ok()?;
    let cwd = item["cwd"].as_str()?;
    if !Path::new(cwd).is_absolute()
        || cwd.trim() != cwd
        || cwd.len() > 4096
        || cwd.contains('\0')
        || item["ephemeral"] != false
        || !item["parentThreadId"].is_null()
        || !matches!(
            item["source"].as_str(),
            Some("cli" | "vscode" | "exec" | "appServer")
        )
    {
        return None;
    }
    let title = [item["name"].as_str(), item["preview"].as_str()]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|s| !s.is_empty())
        .unwrap_or("Codex session")
        .chars()
        .filter(|c| !c.is_control())
        .take(128)
        .collect::<String>();
    Some(Conversation {
        id: id.to_owned(),
        cwd: cwd.to_owned(),
        model: text(&item["model"]).unwrap_or("default").to_owned(),
        title,
        updated: item["updatedAt"].as_i64()?,
    })
}

impl Session {
    pub async fn conversations(&mut self, cwd: Option<&str>) -> Result<(Vec<Conversation>, bool)> {
        let mut list = Vec::new();
        let mut cursor = Value::Null;
        let mut seen = HashSet::new();
        for _ in 0..10 {
            let page = self
                .call(
                    "thread/list",
                    json!({"limit":100,"cursor":cursor,"archived":false,"cwd":cwd,
                "modelProviders":[],"sourceKinds":["cli","vscode","exec","appServer"]}),
                )
                .await?;
            for item in page["data"].as_array().context("Missing thread list")? {
                if let Some(info) = metadata(item)
                    && cwd.is_none_or(|s| s == info.cwd)
                    && seen.insert(info.id.clone())
                {
                    ensure!(list.len() < 1000, "Oversized page");
                    list.push(info);
                }
            }
            if page["nextCursor"].is_null() {
                return Ok((list, false));
            }
            ensure!(
                page["nextCursor"]
                    .as_str()
                    .is_some_and(|v| !v.is_empty() && v.len() < 65536)
                    && cursor != page["nextCursor"],
                "Invalid cursor"
            );
            cursor = page["nextCursor"].clone();
        }
        Ok((list, true))
    }

    pub async fn history(&mut self, entry: &Conversation) -> Result<Vec<(String, String)>> {
        let response = self
            .call(
                "thread/read",
                json!({"threadId":entry.id,"includeTurns":true}),
            )
            .await?;
        let thread = &response["thread"];
        let actual = metadata(thread).context("Missing thread")?;
        ensure!(
            entry.id == actual.id
                && entry.cwd == actual.cwd
                && entry.model == actual.model
                && entry.updated == actual.updated,
            "Thread changed"
        );
        let turns = thread["turns"].as_array().context("Missing transcript")?;
        ensure!(
            !turns.is_empty() && turns.len() <= 64,
            "Unsupported history size"
        );
        let mut bytes = 0;
        let mut messages = Vec::new();
        for turn in turns {
            ensure!(turn["status"] == "completed", "Unfinished turn");
            let mut user = String::new();
            let mut reply = Vec::new();
            for item in turn["items"].as_array().context("Missing turn items")? {
                match item["type"].as_str() {
                    Some("userMessage") => {
                        ensure!(
                            user.is_empty() && reply.is_empty(),
                            "Unsupported message order"
                        );
                        for block in item["content"].as_array().context("No message content")? {
                            ensure!(block["type"] == "text", "Non-text input");
                            user.push_str(block["text"].as_str().context("Missing text")?);
                        }
                    }
                    Some("agentMessage") => {
                        reply.push(item["text"].as_str().context("Missing reply")?)
                    }
                    _ => {}
                }
            }
            let answer = reply.join("\n\n");
            bytes += user.len() + answer.len();
            ensure!(
                !user.trim().is_empty()
                    && !answer.trim().is_empty()
                    && user.len() <= 65536
                    && answer.len() <= 262144
                    && bytes <= 1024 * 1024,
                "Invalid message size"
            );
            messages.push((user, answer));
        }
        Ok(messages)
    }
}
