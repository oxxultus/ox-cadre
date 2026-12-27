//! Offline fixture input for the title evaluation. Only Codex sees the synthetic conversation.
#[path = "../src/provider/title/template.rs"]
mod template;
#[path = "../src/provider/text.rs"]
mod text;

use anyhow::{Context, Result};
use serde_json::Value;
use std::{env, fs, path::PathBuf, time::Duration};

#[tokio::main]
async fn main() -> Result<()> {
    let dir = PathBuf::from(env::args_os().nth(1).context("Missing fixture directory")?)
        .canonicalize()?;
    let input: Value = serde_json::from_slice(&fs::read(dir.join("input.json"))?)?;
    let model = input["model"].as_str().context("Missing model")?;
    let binary = env::split_paths(&env::var_os("PATH").context("Missing PATH")?)
        .map(|p| p.join(format!("codex{}", env::consts::EXE_SUFFIX)))
        .find(|p| p.is_absolute() && p.is_file())
        .context("Codex is not installed")?;
    let home = env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| env::home_dir().map(|d| d.join(".codex")))
        .context("Missing Codex home")?;
    let prompt = template::build(
        input["projectTitle"].as_str().unwrap_or_default(),
        input["previousTitle"].as_str(),
        input["message"].as_str().context("Missing message")?,
        input["attachments"].as_str().unwrap_or_default(),
        input["instructions"].as_str().unwrap_or_default(),
    );
    let generate = async {
        let mut session = cadre_codex::Session::connect(&binary, &dir, &home).await?;
        session.ephemeral(&dir, model).await?;
        let schema = &template::schema();
        let send = |tx| async move {
            session
                .prompt_with_schema(
                    vec![serde_json::json!({"type":"text","text":prompt})],
                    tx,
                    false,
                    &Value::Null,
                    schema,
                )
                .await
        };
        text::generate(send, schema, false, |_| std::future::ready(())).await
    };
    let reply = tokio::time::timeout(Duration::from_secs(90), generate).await??;
    fs::write(dir.join("reply.json"), reply)?;
    Ok(())
}
