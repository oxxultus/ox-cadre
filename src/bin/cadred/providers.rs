use crate::{
    store::{Config, id},
    terminal::Terminal,
};
use anyhow::{Context, Result, ensure};
use portable_pty::{CommandBuilder, PtySize};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    env, fs,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::PathBuf,
    process::Stdio,
    time::Duration,
};
use tokio::{process::Command, time::timeout};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Codex,
    Claude,
    Gemini,
}

impl Kind {
    pub fn command(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Gemini => "gemini",
        }
    }
    fn home_var(self) -> &'static str {
        match self {
            Self::Codex => "CODEX_HOME",
            Self::Claude => "CLAUDE_CONFIG_DIR",
            Self::Gemini => "GEMINI_CLI_HOME",
        }
    }
    pub fn executable(self) -> Option<PathBuf> {
        env::split_paths(&env::var_os("PATH").unwrap_or_default())
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join(self.command()))
            .find(|p| {
                p.metadata()
                    .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            })
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Provider {
    pub id: String,
    pub kind: Kind,
    pub name: String,
    pub model: String,
    #[serde(default)]
    pub efforts: BTreeMap<String, String>,
    pub enabled: bool,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Registry {
    pub primary: String,
    pub entries: Vec<Provider>,
}
impl Default for Registry {
    fn default() -> Self {
        Self {
            primary: "codex".into(),
            entries: [
                (Kind::Codex, "Codex"),
                (Kind::Claude, "Claude Code"),
                (Kind::Gemini, "Gemini CLI"),
            ]
            .into_iter()
            .map(|(kind, name)| Provider {
                id: kind.command().into(),
                kind,
                name: name.into(),
                enabled: true,
                model: String::new(),
                efforts: BTreeMap::new(),
            })
            .collect(),
        }
    }
}
pub fn check_model(model: &str) -> Result<()> {
    ensure!(
        !model.starts_with('-')
            && model.len() <= 160
            && !model.contains(|c: char| c.is_whitespace() || c.is_control()),
        "모델 ID를 확인하세요."
    );
    Ok(())
}
pub fn check_selection(kind: Kind, model: &str, effort: Option<&str>) -> Result<()> {
    check_model(model)?;
    if let Some(level) = effort {
        ensure!(
            !model.is_empty() && kind.supports_effort(level),
            "모델과 추론 강도를 확인하세요."
        );
    }
    Ok(())
}
impl Registry {
    pub fn get(&self, key: &str) -> Result<&Provider> {
        self.entries
            .iter()
            .find(|p| p.id == key)
            .context("등록되지 않은 프로바이더입니다.")
    }
    pub fn save(&mut self, mut entry: Provider, primary: bool) -> Result<String> {
        entry.name = entry.name.trim().to_string();
        entry.model = entry.model.trim().to_string();
        check_model(&entry.model)?;
        for (model, level) in &entry.efforts {
            check_selection(entry.kind, model, Some(level))?;
        }
        ensure!(
            !entry.name.is_empty()
                && entry.name.chars().count() <= 40
                && !entry.name.contains(char::is_control),
            "이름은 1~40자로 입력하세요."
        );
        ensure!(
            !self
                .entries
                .iter()
                .any(|p| p.id != entry.id && p.name.to_lowercase() == entry.name.to_lowercase()),
            "이미 사용 중인 프로바이더 이름입니다."
        );
        if entry.id.is_empty() {
            ensure!(
                self.entries.len() < 32,
                "프로바이더는 32개까지 추가할 수 있습니다."
            );
            entry.id = id();
            self.entries.push(entry.clone());
        } else {
            let old = self
                .entries
                .iter_mut()
                .find(|p| p.id == entry.id)
                .context("프로바이더를 찾을 수 없습니다.")?;
            ensure!(
                old.kind == entry.kind,
                "기존 프로바이더의 종류를 변경할 수 없습니다."
            );
            *old = entry.clone();
        }
        if primary {
            self.primary = entry.id.clone();
        }
        ensure!(
            self.get(&self.primary)?.enabled,
            "다른 기본 프로바이더를 먼저 선택하세요."
        );
        Ok(entry.id)
    }
}

impl Config {
    pub fn provider(&self, id: &str) -> Result<&Provider> {
        let p = self.providers.get(id)?;
        ensure!(
            p.enabled,
            "{} 사용이 꺼져 있습니다. 프로바이더 설정을 확인하세요.",
            p.name
        );
        Ok(p)
    }
}

// Named connections use the same CLI environment for status, login, and actual runs.
const INHERITED_AUTH: &[&str] = &[
    "OPENAI_API_KEY",
    "CODEX_API_KEY",
    "CODEX_ACCESS_TOKEN",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
    "CLAUDE_CODE_OAUTH_TOKEN_FD",
    "CLAUDE_CODE_OAUTH_TOKEN_FILE",
    "ANTHROPIC_API_KEY_FD",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "GOOGLE_GENAI_USE_VERTEXAI",
    "GOOGLE_GENAI_USE_GCA",
];
impl Provider {
    fn directory(&self) -> Result<Option<PathBuf>> {
        if self.id == self.kind.command() {
            return Ok(None);
        }
        let uuid = uuid::Uuid::parse_str(&self.id)?;
        let dir = cadre::home().join("providers").join(uuid.to_string());
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)?;
        Ok(Some(dir))
    }
    pub fn command(&self) -> Result<Command> {
        let binary = self
            .kind
            .executable()
            .with_context(|| format!("{} CLI를 찾을 수 없습니다.", self.kind.command()))?;
        let mut cmd = Command::new(binary);
        if let Some(dir) = self.directory()? {
            for key in INHERITED_AUTH {
                cmd.env_remove(key);
            }
            cmd.env(self.kind.home_var(), dir);
        }
        Ok(cmd)
    }
    pub async fn status(&self) -> Result<&'static str> {
        if !self.enabled {
            return Ok("disabled");
        }
        if self.kind.executable().is_none() {
            return Ok("missing");
        }
        let args: &[&str] = match self.kind {
            Kind::Codex => &["login", "status"],
            Kind::Claude => &["auth", "status", "--json"],
            // Gemini's interactive /auth is authoritative. Never inspect its token files.
            Kind::Gemini => return Ok("interactive"),
        };
        let mut cmd = self.command()?;
        cmd.current_dir(cadre::home())
            .args(args)
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        Ok(match timeout(Duration::from_secs(8), cmd.status()).await {
            Ok(Ok(s)) if s.success() => "connected",
            Ok(Ok(s)) if s.code() == Some(1) => "signedOut",
            _ => "unknown",
        })
    }
    pub fn auth(&self, logout: bool, size: PtySize) -> Result<Terminal> {
        use Kind::*;
        let args: &[&str] = match (self.kind, logout) {
            (Codex, false) => &["login"],
            (Codex, true) => &["logout"],
            (Claude, false) => &["auth", "login"],
            (Claude, true) => &["auth", "logout"],
            (Gemini, false) => &[],
            (Gemini, true) => anyhow::bail!("Gemini CLI에서 /auth를 실행하세요."),
        };
        let cmd = self.command()?;
        let raw = cmd.as_std();
        let mut builder = CommandBuilder::new(raw.get_program());
        for (key, value) in raw.get_envs() {
            if let Some(v) = value {
                builder.env(key, v);
            } else {
                builder.env_remove(key);
            }
        }
        // An interactive CLI should not open the user's project or database as a workspace.
        let cwd = cadre::home().join("auth");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&cwd)?;
        builder.cwd(cwd);
        builder.args(args);
        Terminal::spawn(builder, size)
    }
}
