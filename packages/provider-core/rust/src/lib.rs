//! Types and newline-delimited stdio shared by local provider adapters.
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{path::Path, process::Stdio};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::oneshot,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimeMode {
    Supervised,
    Edits,
    Auto,
    Full,
}

impl RuntimeMode {
    pub const ALL: [Self; 4] = [Self::Supervised, Self::Edits, Self::Auto, Self::Full];
    pub fn id(self) -> &'static str {
        match self {
            Self::Supervised => "approval-required",
            Self::Edits => "auto-accept-edits",
            Self::Auto => "auto",
            Self::Full => "full-access",
        }
    }
    pub fn parse(name: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|mode| mode.id() == name)
            .context("Invalid runtime mode")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Model {
    pub id: String,
    pub name: String,
    pub selected: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthMethod {
    pub id: String,
    pub name: String,
}

#[derive(PartialEq, Eq)]
pub enum End {
    Complete,
    Planned,
    Cancelled,
}

pub struct Usage {
    pub model: String,
    pub total: u64,
    pub used: u64,
    pub window: Option<u64>,
    pub input: u64,
    pub cached: u64,
    pub output: u64,
    pub reasoning: u64,
}

pub enum CommandEvent {
    Start {
        id: String,
        input: String,
    },
    Delta {
        id: String,
        text: String,
    },
    Finish {
        id: String,
        input: String,
        output: Option<String>,
        exit_code: Option<i64>,
        status: &'static str,
    },
}

pub struct McpApp {
    pub server: String,
    pub tool: String,
    pub uri: String,
}

pub enum Activity {
    Tool {
        id: String,
        name: Option<String>,
        app: Option<McpApp>,
        input: Option<Value>,
        output: Option<Value>,
        status: &'static str,
    },
    File {
        id: String,
        path: String,
        operation: &'static str,
        old_path: Option<String>,
        diff: Option<String>,
        status: &'static str,
    },
}

pub enum Plan {
    Proposal(String),
    Todo {
        steps: Vec<Value>,
        explanation: Option<String>,
    },
}

pub enum SubagentEntry {
    Message {
        id: String,
        text: String,
    },
    Command {
        id: String,
        input: String,
        output: String,
        exit_code: Option<i64>,
    },
}

pub struct Subagent {
    pub transcript: Vec<SubagentEntry>,
    pub workflow: bool,
    pub native_id: String,
    pub status: &'static str,
    pub prompt: Option<String>,
    pub title: Option<String>,
    pub model: Option<String>,
    pub result: Option<String>,
}

pub type SteerInput = (String, Result<Vec<Value>>);

pub enum PromptEvent {
    Steered { queued: String, accepted: bool },
    Subagent(Subagent),
    Plan(Plan),
    Activity(Activity),
    Command(CommandEvent),
    Usage(Usage),
    MessageBoundary,
    Text(String),
    TextSnapshot(String),
    MessageQuestions(Vec<Value>),
    Request(PromptRequest, oneshot::Sender<Decision>),
}

pub enum Decision {
    Accept,
    AcceptForSession,
    AcceptAlways,
    Decline,
    Cancel,
    Answers(Value),
}

#[derive(Default)]
pub struct ApprovalOptions {
    pub session: bool,
    pub always: bool,
    pub project_tool: Option<String>,
}

pub enum PromptRequest {
    Approval {
        kind: &'static str,
        prompt: String,
        options: ApprovalOptions,
    },
    Questions(Vec<Value>),
}

pub struct Consent {
    pub user_code: Option<String>,
    pub url: String,
    pub answer: oneshot::Sender<bool>,
}

#[derive(Debug)]
pub struct AuthRequired;
impl std::fmt::Display for AuthRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Provider sign-in required")
    }
}
impl std::error::Error for AuthRequired {}

pub struct Process {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    partial: Vec<u8>,
}
impl Process {
    pub fn command(program: &Path, cwd: &Path, home: Option<&Path>) -> Result<Command> {
        ensure!(
            program.is_absolute() && cwd.is_absolute(),
            "Expected absolute paths"
        );
        let mut cmd = Command::new(program);
        cmd.current_dir(cwd).env_clear();
        for key in [
            "PATH",
            "HOME",
            "LANG",
            "LC_ALL",
            "TMPDIR",
            "USERPROFILE",
            "SystemRoot",
            "TEMP",
        ] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
        if let Some(home) = home {
            cmd.env("HOME", home)
                .env("USERPROFILE", home)
                .env("XDG_CONFIG_HOME", home.join(".config"))
                .env("XDG_CACHE_HOME", home.join(".cache"))
                .env("XDG_DATA_HOME", home.join(".local/share"));
        }
        Ok(cmd)
    }

    pub fn spawn(mut cmd: Command) -> Result<Self> {
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        Ok(Self {
            input: child.stdin.take().context("Missing agent input")?,
            output: BufReader::new(child.stdout.take().context("Missing agent output")?),
            partial: Vec::new(),
            child,
        })
    }

    pub fn running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
    pub async fn send(&mut self, value: Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(&value)?;
        bytes.push(b'\n');
        self.input.write_all(&bytes).await?;
        self.input.flush().await?;
        Ok(())
    }

    pub async fn read(&mut self, max: u64) -> Result<Value> {
        // A control message can interrupt a pending frame read.
        (&mut self.output)
            .take(max.saturating_sub(self.partial.len() as u64))
            .read_until(b'\n', &mut self.partial)
            .await?;
        let line = std::mem::take(&mut self.partial);
        ensure!(
            line.last() == Some(&b'\n'),
            "Missing or oversized provider frame"
        );
        Ok(serde_json::from_slice(&line)?)
    }
}
