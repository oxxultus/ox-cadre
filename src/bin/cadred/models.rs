use crate::providers::{Kind, Provider, check_model};
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
    time::timeout,
};

const MAX_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Model {
    id: String,
    name: String,
    detail: String,
    efforts: Vec<String>,
    default_effort: Option<String>,
}

impl Kind {
    pub fn supports_effort(self, level: &str) -> bool {
        match level {
            "low" | "medium" | "high" | "xhigh" | "max" => self != Kind::Gemini,
            "none" | "minimal" | "ultra" | "persistent" => self == Kind::Codex,
            _ => false,
        }
    }
}

fn efforts(kind: Kind, model: &Value) -> Vec<String> {
    let levels = match kind {
        Kind::Codex => &model["supportedReasoningEfforts"],
        Kind::Claude if model["supportsEffort"] != false => &model["supportedEffortLevels"],
        _ => return vec![],
    };
    let mut seen = HashSet::new();
    levels
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v["reasoningEffort"].as_str().or_else(|| v.as_str()))
        .filter(|&level| kind.supports_effort(level) && seen.insert(level))
        .map(str::to_owned)
        .collect()
}

fn normalize(kind: Kind, items: Vec<Value>) -> Vec<Model> {
    let mut seen = HashSet::new();
    items
        .into_iter()
        .filter_map(|v| {
            if v["hidden"] == true || v["disabled"] == true {
                return None;
            }
            let field = |name: &str| v[name].as_str().map(str::trim).filter(|s| !s.is_empty());
            let id = match kind {
                Kind::Codex => field("model").or_else(|| field("id")),
                Kind::Claude => field("value").filter(|id| *id != "default"),
                Kind::Gemini => field("modelId").or_else(|| field("id")),
            }?;
            if check_model(id).is_err() || !seen.insert(id.to_owned()) {
                return None;
            }
            let name = field("displayName").or_else(|| field("name")).unwrap_or(id);
            let detail = field("resolvedModel").unwrap_or(id);
            let efforts = efforts(kind, &v);
            let default_effort = field("defaultReasoningEffort")
                .or_else(|| field("defaultEffortLevel"))
                .filter(|level| efforts.iter().any(|e| e == level))
                .map(str::to_owned);
            Some(Model {
                efforts,
                default_effort,
                id: id.to_owned(),
                name: name.chars().take(96).collect(),
                detail: detail.chars().take(160).collect(),
            })
        })
        .take(500)
        .collect()
}

async fn output(mut cmd: Command, args: &[&str]) -> Result<String> {
    let mut child = cmd.args(args).spawn()?;
    let mut text = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .take(MAX_BYTES)
        .read_to_string(&mut text)
        .await?;
    ensure!(
        text.len() < MAX_BYTES as usize && child.wait().await?.success(),
        "CLI 조회 실패"
    );
    Ok(text)
}

impl crate::App {
    pub async fn list_models(&self, provider: &Provider) -> Result<Vec<Model>> {
        let _permit = self.status_checks.acquire().await?;
        let items = provider.models().await?;
        self.catalogs
            .lock()
            .unwrap()
            .insert(provider.id.clone(), (Instant::now(), items.clone()));
        Ok(items)
    }

    pub async fn check_effort(&self, provider: &Provider, profile: &crate::Profile) -> Result<()> {
        let Some(level) = &profile.effort else {
            return Ok(());
        };
        let supports = |items: &[Model]| {
            items
                .iter()
                .any(|item| item.id == profile.model && item.efforts.contains(level))
        };
        let cached = self
            .catalogs
            .lock()
            .unwrap()
            .get(&provider.id)
            .filter(|(at, _)| at.elapsed() < Duration::from_secs(300))
            .map(|(_, items)| supports(items));
        let valid = match cached {
            Some(valid) => valid,
            None => supports(&self.list_models(provider).await?),
        };
        ensure!(
            valid,
            "{} · {}에서 지원하지 않는 추론 강도입니다. 모델 목록을 새로고침하고 다시 선택하세요.",
            provider.name,
            profile.model
        );
        Ok(())
    }
}

impl Provider {
    pub async fn models(&self) -> Result<Vec<Model>> {
        let command = || -> Result<Command> {
            let mut cmd = self.command()?;
            cmd.current_dir(cadre::home())
                .kill_on_drop(true)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            Ok(cmd)
        };
        let entries = timeout(Duration::from_secs(10), async {
            if self.kind == Kind::Gemini {
                // Older CLIs can treat unknown subcommands as a prompt.
                let help = output(command()?, &["--help"]).await?;
                ensure!(
                    help.contains("gemini models"),
                    "모델 조회를 지원하지 않는 Gemini CLI입니다."
                );
                let raw = output(command()?, &["models", "--output-format", "json"]).await?;
                let data: Value = serde_json::from_str(&raw)?;
                return data
                    .as_array()
                    .or_else(|| data["models"].as_array())
                    .cloned()
                    .context("Gemini 모델 목록 없음");
            }
            protocol(command()?, self.kind).await
        })
        .await
        .context("모델 목록 요청 시간이 초과됐습니다.")?
        .map_err(|_| {
            anyhow::anyhow!("모델 목록을 가져오지 못했습니다. CLI 버전과 로그인을 확인하세요.")
        })?;
        Ok(normalize(self.kind, entries))
    }
}

// Control messages only. Never pass prompts or forward account metadata to the UI.
async fn protocol(mut cmd: Command, kind: Kind) -> Result<Vec<Value>> {
    let codex = kind == Kind::Codex;
    let init = if codex {
        cmd.arg("app-server");
        json!({"id":1,"method":"initialize","params":{"clientInfo":{"name":"cadre","title":"Cadre","version":env!("CARGO_PKG_VERSION")}}})
    } else {
        cmd.args([
            "--print",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--no-session-persistence",
            "--strict-mcp-config",
            "--tools",
            "",
            "--restricted",
        ]);
        json!({"type":"control_request","request_id":"cadre","request":{"subtype":"initialize","hooks":{}}})
    };
    let mut child = cmd.stdin(Stdio::piped()).spawn()?;
    let mut input = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap().take(MAX_BYTES)).lines();
    input.write_all(format!("{init}\n").as_bytes()).await?;
    let mut request = 1;
    let mut models = Vec::new();
    loop {
        let line = lines.next_line().await?.context("CLI 종료")?;
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if !codex {
            if msg["type"] != "control_response" || msg["response"]["request_id"] != "cadre" {
                continue;
            }
            models = msg["response"]["response"]["models"]
                .as_array()
                .context("Claude 모델 목록 없음")?
                .clone();
            break;
        }
        if msg["id"] != request {
            continue;
        }
        if msg.get("error").is_some() {
            bail!("Codex 조회 실패")
        }
        let mut params = json!({"limit":100,"includeHidden":false});
        if request == 1 {
            input.write_all(b"{\"method\":\"initialized\"}\n").await?;
        } else {
            let page = &msg["result"];
            models.extend(
                page["data"]
                    .as_array()
                    .context("Codex 모델 목록 없음")?
                    .iter()
                    .cloned(),
            );
            let Some(cursor) = page["nextCursor"].as_str().filter(|s| !s.is_empty()) else {
                break;
            };
            if request >= 10 || models.len() >= 500 {
                break;
            }
            params["cursor"] = json!(cursor);
        }
        request += 1;
        let next = json!({"id":request,"method":"model/list","params":params});
        input.write_all(format!("{next}\n").as_bytes()).await?;
    }
    drop(input);
    let _ = timeout(Duration::from_millis(250), child.wait()).await;
    Ok(models)
}
