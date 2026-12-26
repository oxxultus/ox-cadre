//! The app server exposes individual actions, not the CLI's interactive command palette.
use super::{Session, text};
use anyhow::{Context, Result, bail, ensure};
use cadre_provider_core::{End, PromptEvent};
use serde_json::{Value, json};
use tokio::{
    sync::mpsc,
    time::{Duration, timeout},
};

const COMMANDS: &[(&str, &str)] = &[
    (
        "review",
        "Review uncommitted changes or give review instructions",
    ),
    ("compact", "Compact this conversation"),
    (
        "status",
        "Show this Codex session's model, reasoning and permissions",
    ),
    ("mcp", "List this session's MCP servers"),
    ("apps", "List available Codex apps"),
    (
        "goal",
        "Show the current goal, set an objective, pause, resume or clear",
    ),
    ("usage-limits", "Show this provider's usage limits"),
];

pub fn slash_commands() -> Value {
    Value::Array(
        COMMANDS
            .iter()
            .map(|(name, description)| json!({"name":name,"description":description}))
            .collect(),
    )
}

pub fn supports_command(name: &str) -> bool {
    COMMANDS.iter().any(|(key, _)| *key == name)
}

impl Session {
    pub async fn run_command(
        &mut self,
        line: &str,
        output: mpsc::Sender<PromptEvent>,
    ) -> Result<End> {
        let (name, args) = line
            .split_once(char::is_whitespace)
            .map_or((line, ""), |(n, s)| (n, s.trim()));
        let response = match name {
            "/review" => {
                let target = if args.is_empty() {
                    json!({"type":"uncommittedChanges"})
                } else {
                    json!({"type":"custom","instructions":args})
                };
                let start = self
                    .call(
                        "review/start",
                        json!({"threadId":self.id,"delivery":"inline","target":target}),
                    )
                    .await?;
                ensure!(
                    start["reviewThreadId"] == self.id,
                    "Unexpected review thread"
                );
                return self
                    .stream_turn(text(&start["turn"]["id"])?, output, false)
                    .await;
            }
            "/compact" if args.is_empty() => {
                self.call("thread/compact/start", json!({"threadId":self.id}))
                    .await?;
                // Compact returns {}. Its turn id is in the start notification.
                let turn = timeout(Duration::from_secs(30), async {
                    loop {
                        let frame = self.event().await?;
                        if frame.get("id").is_some() {
                            self.reject(&frame).await?;
                            continue;
                        }
                        let p = &frame["params"];
                        if p["threadId"] == self.id
                            && matches!(
                                frame["method"].as_str(),
                                Some("turn/started" | "turn/completed")
                            )
                        {
                            let id = text(&p["turn"]["id"])?.to_owned();
                            if frame["method"] == "turn/completed" {
                                self.deferred.push_front(frame);
                            }
                            return Ok::<_, anyhow::Error>(id);
                        }
                    }
                })
                .await??;
                return self.stream_turn(&turn, output, true).await;
            }
            "/status" if args.is_empty() => format!(
                "Codex · {} · {} · {}",
                self.model,
                self.effort
                    .as_deref()
                    .map_or("Default", super::reasoning_effort_label),
                self.mode.id()
            ),
            "/mcp" if args.is_empty() => self.list_names("mcpServerStatus/list", "MCP").await?,
            "/apps" if args.is_empty() => self.list_names("app/list", "Apps").await?,
            "/goal" => self.goal(args).await?,
            "/usage-limits" if args.is_empty() => {
                let limits = self.rate_limits().await?;
                let mut lines = Vec::new();
                for key in ["primary", "secondary"] {
                    let window = &limits["rateLimits"][key];
                    if let Some(used) = window["usedPercent"].as_f64() {
                        lines.push(format!("{key} · {used}%"));
                    }
                }
                ensure!(!lines.is_empty(), "Usage limits unavailable");
                lines.join("\n")
            }
            _ => bail!("Unsupported Codex command or arguments"),
        };
        output
            .send(PromptEvent::Text(response))
            .await
            .context("Stream closed")?;
        Ok(End::Complete)
    }

    async fn list_names(&mut self, method: &str, title: &str) -> Result<String> {
        let mut cursor = Value::Null;
        let mut names = Vec::new();
        for _ in 0..32 {
            let page = self
                .call(
                    method,
                    json!({"threadId":self.id,"cursor":cursor,"limit":100}),
                )
                .await?;
            for row in page["data"].as_array().context("Missing list")? {
                if let Some(name) = row["name"]
                    .as_str()
                    .filter(|name| !name.trim().is_empty() && name.len() <= 256)
                {
                    names.push(name.to_owned());
                }
            }
            if !page["nextCursor"].is_string() {
                break;
            }
            ensure!(page["nextCursor"] != cursor, "Repeated cursor");
            cursor = page["nextCursor"].clone();
        }
        names.sort();
        names.dedup();
        Ok(format!("{title} ({})\n{}", names.len(), names.join("\n")))
    }

    async fn goal(&mut self, args: &str) -> Result<String> {
        let mut params = json!({"threadId":self.id});
        let method = match args {
            "" | "status" => "thread/goal/get",
            "clear" => "thread/goal/clear",
            "pause" | "resume" => {
                params["status"] = json!(if args == "pause" { "paused" } else { "active" });
                "thread/goal/set"
            }
            objective => {
                params["objective"] = json!(objective);
                "thread/goal/set"
            }
        };
        let result = self.call(method, params).await?;
        let goal = &result["goal"];
        Ok(if args == "clear" {
            "Goal cleared".into()
        } else if goal.is_null() {
            "No active goal".into()
        } else {
            format!("{} · {}", text(&goal["status"])?, text(&goal["objective"])?)
        })
    }
}
