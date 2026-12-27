//! Local PTYs. Subscribing and taking the initial snapshot happen under the same
//! lock as publishing, so there is no gap between history and live output.
mod history;
mod pty;

use crate::{auth, store::Store};
use anyhow::{Result, ensure};
use chrono::{SecondsFormat, Utc};
use history::History;
use portable_pty::PtySize;
use pty::Process;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
};
use tokio::sync::broadcast;
use uuid::Uuid;

type Sender = broadcast::Sender<Arc<Value>>;
type Shared = Weak<Mutex<State>>;
type Key = (String, String);
pub type Reply = (Value, Option<broadcast::Receiver<Arc<Value>>>);
type Response = Result<Reply, Value>;

pub struct Manager {
    pub(crate) shell: PathBuf,
    state: Arc<Mutex<State>>,
}

struct State {
    sessions: BTreeMap<Key, Session>,
    closed: VecDeque<(Key, Option<History>)>,
    metadata: Sender,
    id: Uuid,
}

// Split writes are enqueued atomically only after the final fragment. A cancelled
// paste, disconnected viewer or replacement shell must never run a partial command.
struct Paste {
    owner: Weak<()>,
    bracketed: bool,
    data: String,
}

struct Session {
    process_id: Uuid,
    launch_env: [u8; 32],
    stop_on_settle: bool,
    paste: Option<Paste>,
    key: Key,
    cwd: PathBuf,
    worktree: Option<PathBuf>,
    label: String,
    size: PtySize,
    process: Option<Process>,
    exit: Option<u32>,
    updated: String,
    generation: Uuid,
    sequence: u64,
    history: History,
    stream: Sender,
    busy: bool,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Input {
    thread_id: String,
    terminal_id: Option<String>,
    cwd: Option<PathBuf>,
    worktree_path: Option<PathBuf>,
    env: BTreeMap<String, String>,
    provider_instance_id: Option<String>,
    stop_on_settle: Option<bool>,
    resume: bool,
    restart_if_not_running: bool,
    delete_history: bool,
    max_history_bytes: Option<usize>,
    after_sequence: Option<u64>,
    session_generation: Option<String>,
    rows: Option<u16>,
    cols: Option<u16>,
    data: String,
    binary: bool,
    reply: bool,
    expected_pid: Option<u32>,
    plain_write: Option<String>,
    bracketed_paste: Option<String>,
}

fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn error(key: &Key, kind: &str) -> Value {
    json!({"_tag":kind,"threadId":key.0,"terminalId":key.1})
}

fn missing(key: &Key) -> Value {
    error(key, "TerminalSessionLookupError")
}

fn valid_id(s: &str) -> bool {
    !s.is_empty() && s.trim() == s && !s.contains('\0')
}

fn grid(input: &Input, old: PtySize) -> Option<PtySize> {
    let cols = input.cols.unwrap_or(old.cols);
    let rows = input.rows.unwrap_or(old.rows);
    ((1..=1000).contains(&cols) && (1..=500).contains(&rows)).then_some(PtySize {
        cols,
        rows,
        ..old
    })
}

fn directory(
    store: &Store,
    key: &Key,
    requested: &Path,
    worktree: Option<&Path>,
    allow_draft: bool,
) -> Result<(PathBuf, Option<PathBuf>), Value> {
    let cwd = requested
        .canonicalize()
        .map_err(|_| json!({"_tag":"TerminalCwdNotFoundError","cwd":requested}))?;
    if !requested.is_absolute() || !cwd.is_dir() {
        return Err(json!({"_tag":"TerminalCwdNotDirectoryError","cwd":requested}));
    }
    let db = store.connection().map_err(|_| missing(key))?;
    let root = db.query_row(
        "SELECT p.workspace_root FROM orchestration_v2_projection_threads t
         JOIN projection_projects p ON t.project_id=p.project_id
         WHERE t.thread_id=?1 AND t.deleted_at IS NULL AND t.archived_at IS NULL
         AND p.deleted_at IS NULL AND p.archived_at IS NULL",
        [&key.0],
        |row| row.get::<_, String>(0),
    );
    // Draft IDs are local until the first send. Only allow an exact registered
    // root, never a worktree, shared scratch area, or a retired thread.
    let scratch = crate::project::managed::scratch(&db).map_err(|_| missing(key))?;
    if matches!(root, Err(rusqlite::Error::QueryReturnedNoRows))
        && allow_draft
        && worktree.is_none()
        && Uuid::parse_str(&key.0).is_ok_and(|id| id.get_version_num() == 4)
    {
        db.query_row(
            "SELECT 1 FROM projection_projects
             WHERE workspace_root = ?1 AND deleted_at IS NULL AND archived_at IS NULL
             AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_threads WHERE thread_id = ?2)",
            [cwd.to_str().ok_or_else(|| missing(key))?, &key.0],
            |_| Ok(()),
        ).map_err(|_| missing(key))?;
        if cwd == scratch {
            let folder = crate::project::managed::draft_terminal(&scratch, &key.0)
                .map_err(|_| missing(key))?;
            return Ok((folder.clone(), Some(folder)));
        }
        return Ok((cwd, None));
    }
    let root = root.map_err(|_| missing(key))?;
    let shared_root = Path::new(&root) == scratch && cwd == scratch;
    let thread = crate::detail::thread(&db, &key.0).map_err(|_| missing(key))?;
    let root = crate::project::managed::cwd(&db, &thread, root, false).map_err(|_| missing(key))?;
    drop(db);
    let root = Path::new(&root).canonicalize().map_err(|_| missing(key))?;
    let folder = thread["worktreePath"].as_str().map(PathBuf::from);
    let cwd = if shared_root { root.clone() } else { cwd };
    if !cwd.starts_with(root) || worktree.is_some_and(|p| Some(p) != folder.as_deref()) {
        return Err(missing(key));
    }
    Ok((cwd, folder))
}

pub async fn call(
    app: &crate::App,
    access: auth::Permissions,
    viewer: Arc<()>,
    method: String,
    payload: Value,
) -> Response {
    let read = matches!(
        method.as_str(),
        "terminal.observe" | "subscribeTerminalMetadata"
    );
    let allowed = if read {
        access.terminal_read || access.terminal_operate
    } else {
        access.terminal_operate
    };
    if !allowed || app.terminals.is_none() {
        return Err(
            json!({"_tag":"EnvironmentAuthorizationError","message":"Terminal access is not granted",
            "requiredScope":if read {auth::TERMINAL_READ} else {auth::TERMINAL_OPERATE}}),
        );
    }
    let app = app.clone();
    tokio::task::spawn_blocking(move || {
        app.terminals
            .as_ref()
            .unwrap()
            .request(&app, &viewer, &method, payload, access.editable)
    })
    .await
    .unwrap_or_else(|_| Err(json!({"_tag":"TerminalProcessChangedError"})))
}

impl Manager {
    pub(crate) fn settle(&self, store: &Store, input: &Value, id: &str) -> Result<u64> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("Terminal unavailable"))?;
        let (sequence, applied) = store.dispatch_once(input)?;
        if applied {
            let keys: Vec<_> = state
                .sessions
                .iter()
                .filter(|(key, session)| key.0 == id && session.stop_on_settle)
                .map(|(key, _)| key.clone())
                .collect();
            let retired: Vec<_> = keys
                .into_iter()
                .flat_map(|key| state.close(&key, false, false))
                .collect();
            drop(state);
            drop(retired);
        }
        Ok(sequence)
    }

    pub(crate) fn delete_project(
        &self,
        store: &Store,
        input: &Value,
        removed: &mut Vec<String>,
    ) -> Result<Value> {
        self.with_deletion_guard(|check| {
            store.mutate_checked(input, false, |id| {
                check(id)?;
                removed.push(id.to_owned());
                Ok(())
            })
        })
    }

    pub(crate) fn delete_thread(&self, store: &Store, input: &Value, id: &str) -> Result<u64> {
        self.with_deletion_guard(|check| {
            check(id)?;
            store.dispatch(input)
        })
    }

    pub(crate) fn with_deletion_guard<T>(
        &self,
        apply: impl FnOnce(&dyn Fn(&str) -> Result<()>) -> Result<T>,
    ) -> Result<T> {
        // Terminal creation takes the same lock before resolving the thread in SQLite.
        let state = self
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("Terminal state unavailable"))?;
        apply(&|id| {
            ensure!(
                !state
                    .sessions
                    .iter()
                    .any(|(key, s)| key.0 == id && s.process.is_some()),
                "Close active terminals first"
            );
            Ok(())
        })
    }

    pub fn new(shell: PathBuf) -> Result<Self> {
        ensure!(
            shell.is_absolute() && shell.is_file(),
            "Expected an absolute terminal shell path"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            ensure!(
                shell.metadata()?.permissions().mode() & 0o111 != 0,
                "Terminal shell is not executable"
            );
        }
        Ok(Self {
            shell,
            state: Arc::new(Mutex::new(State {
                sessions: BTreeMap::new(),
                closed: VecDeque::new(),
                metadata: broadcast::channel(128).0,
                id: Uuid::new_v4(),
            })),
        })
    }

    pub(crate) fn shells(&self) -> BTreeMap<u32, Key> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .sessions
            .iter()
            .filter_map(|(key, s)| Some((s.process.as_ref()?.pid, key.clone())))
            .collect()
    }

    pub(crate) fn foreground(&self, shell: u32, pid: u32) -> bool {
        #[cfg(unix)]
        {
            let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            pid != shell
                && state
                    .sessions
                    .values()
                    .filter_map(|s| s.process.as_ref())
                    .any(|p| {
                        p.pid == shell
                            && p.master
                                .process_group_leader()
                                .is_some_and(|group| group > 0 && group as u32 == pid)
                    })
        }
        #[cfg(not(unix))]
        {
            let _ = (shell, pid);
            false
        }
    }

    pub(crate) fn with_closed_thread<T>(
        &self,
        thread: &str,
        action: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let state = self
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("Terminal unavailable"))?;
        ensure!(
            !state.sessions.keys().any(|(id, _)| id == thread),
            "Close the thread terminals before moving"
        );
        action()
    }

    fn request(
        &self,
        app: &crate::App,
        viewer: &Arc<()>,
        method: &str,
        payload: Value,
        editable: bool,
    ) -> Response {
        let mut state = self
            .state
            .lock()
            .map_err(|_| json!({"_tag":"TerminalProcessChangedError"}))?;
        let meta = state.metadata.clone();
        if method == "subscribeTerminalMetadata" {
            let summaries = state
                .sessions
                .values()
                .map(Session::summary)
                .collect::<Vec<_>>();
            return Ok((
                json!({"type":"snapshot","terminals":summaries,"managerId":state.id.to_string()}),
                Some(meta.subscribe()),
            ));
        }
        let mut input: Input = serde_json::from_value(payload)
            .map_err(|_| json!({"_tag":"TerminalProcessChangedError"}))?;
        let key = (
            input.thread_id.clone(),
            input.terminal_id.clone().unwrap_or_default(),
        );
        if !valid_id(&key.0)
            || key.0.len() > 4096
            || key.1.encode_utf16().count() > 128
            || !(valid_id(&key.1) || method == "terminal.close" && input.terminal_id.is_none())
        {
            return Err(missing(&key));
        }
        if method == "terminal.close" {
            let retired = state.close(&key, input.terminal_id.is_none(), input.delete_history);
            drop(state);
            drop(retired);
            return Ok((Value::Null, None));
        }
        if matches!(method, "terminal.open" | "terminal.attach") {
            let open = method == "terminal.open";
            let existing = state.sessions.get(&key);
            let launch = open
                || existing.is_none()
                || existing.is_some_and(|s| s.process.is_none())
                    && !input.resume
                    && input.restart_if_not_running
                    && input.cwd.is_some();
            if launch {
                use sha2::{Digest, Sha256};
                if (state.sessions.len() >= 16 && existing.is_none())
                    || input.resume && state.closed.iter().any(|(k, _)| k == &key)
                {
                    return Err(missing(&key));
                }
                let (cwd, worktree) = directory(
                    &app.store,
                    &key,
                    input.cwd.as_deref().ok_or_else(|| missing(&key))?,
                    input.worktree_path.as_deref(),
                    editable
                        && app.store.can_edit()
                        && existing.is_none_or(|s| {
                            input.cwd.as_ref() == Some(&s.cwd)
                                || s.worktree.as_ref() == Some(&s.cwd)
                                    && s.cwd.parent() == input.cwd.as_deref()
                        }),
                )?;
                if worktree.as_ref() == Some(&cwd) && input.cwd.as_deref() == cwd.parent() {
                    input.env.insert(
                        "T3CODE_PROJECT_ROOT".into(),
                        cwd.to_string_lossy().into_owned(),
                    );
                }
                let unset = if let Some(id) = &input.provider_instance_id {
                    let agent = crate::provider::find(app,id).ok_or_else(||
                        json!({"_tag":"TerminalProviderInstanceNotFoundError","providerInstanceId":id}))?;
                    agent.terminal_environment(&mut input.env)
                } else {
                    Default::default()
                };
                let launch_env: [u8; 32] = Sha256::digest(
                    serde_json::to_vec(&(&input.provider_instance_id, &input.env, &unset))
                        .map_err(|_| missing(&key))?,
                )
                .into();
                let size = grid(&input, existing.map(|s| s.size).unwrap_or_default())
                    .ok_or_else(|| missing(&key))?;
                let restart = existing.is_some();
                if existing.is_some_and(|s| {
                    s.process.is_some()
                        && s.cwd == cwd
                        && s.worktree == worktree
                        && s.launch_env == launch_env
                }) {
                    let session = state.sessions.get_mut(&key).unwrap();
                    if let Some(stop) = input.stop_on_settle {
                        session.stop_on_settle = stop;
                    }
                    session.resize(&input)?;
                    return Ok((session.snapshot(&input), None));
                }
                let process = Process::start(
                    &self.shell,
                    &cwd,
                    size,
                    &input.env,
                    &unset,
                    Arc::downgrade(&self.state),
                    key.clone(),
                )
                .map_err(|_| error(&key, "TerminalNotRunningError"))?;
                let closed = state
                    .closed
                    .iter()
                    .position(|(k, _)| k == &key)
                    .and_then(|i| state.closed.remove(i))
                    .and_then(|(_, history)| history);
                let prior = state.sessions.remove(&key);
                let mut session = Session {
                    key: key.clone(),
                    cwd,
                    worktree,
                    size,
                    process_id: process.id,
                    launch_env,
                    stop_on_settle: input
                        .stop_on_settle
                        .unwrap_or_else(|| prior.as_ref().is_some_and(|s| s.stop_on_settle)),
                    process: Some(process),
                    paste: None,
                    exit: None,
                    label: self
                        .shell
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .chars()
                        .take(64)
                        .collect(),
                    updated: now(),
                    generation: Uuid::new_v4(),
                    busy: false,
                    sequence: prior.as_ref().map_or(0, |s| s.sequence),
                    history: closed.map(History::reopen).unwrap_or_default(),
                    stream: prior.map_or_else(|| broadcast::channel(128).0, |s| s.stream),
                };
                if restart {
                    session.sequence += 1;
                    session.publish(
                        json!({"type":"restarted","snapshot":session.snapshot(&Input::default())}),
                    );
                }
                session.announce(&meta);
                state.sessions.insert(key.clone(), session);
            } else {
                let session = state.sessions.get_mut(&key).unwrap();
                if !input.resume
                    && let Some(stop) = input.stop_on_settle
                {
                    session.stop_on_settle = stop;
                }
                if session.process.is_some() && (input.cols.is_some() || input.rows.is_some()) {
                    session.resize(&input)?;
                }
            }
        }
        let session = state.sessions.get_mut(&key).ok_or_else(|| {
            if method == "terminal.write" && input.expected_pid.is_some() {
                json!({"_tag":"TerminalProcessChangedError"})
            } else {
                missing(&key)
            }
        })?;
        match method {
            "terminal.open" => return Ok((session.snapshot(&input), None)),
            "terminal.attach" | "terminal.observe" => {
                return Ok((
                    json!({"type":"snapshot","snapshot":session.snapshot(&input)}),
                    Some(session.stream.subscribe()),
                ));
            }
            "terminal.write" => session.write(input, viewer)?,
            "terminal.resize" if input.cols.is_some() && input.rows.is_some() => {
                session.resize(&input)?
            }
            "terminal.clear" => {
                session.history.clear();
                session.generation = Uuid::new_v4();
                session.emit(json!({"type":"cleared"}));
            }
            _ => return Err(missing(&key)),
        }
        Ok((Value::Null, None))
    }
}

impl State {
    fn close(&mut self, key: &Key, all: bool, delete: bool) -> Vec<Session> {
        let matches = |k: &Key| k.0 == key.0 && (all || k.1 == key.1);
        if delete {
            for (_, history) in self.closed.iter_mut().filter(|(k, _)| matches(k)) {
                *history = None;
            }
        }
        let mut retired = vec![];
        for (k, mut session) in self.sessions.extract_if(.., |k, _| matches(k)) {
            session.emit(json!({"type":"closed"}));
            let _ = self.metadata.send(Arc::new(
                json!({"type":"remove","threadId":k.0,"terminalId":k.1}),
            ));
            self.closed
                .push_back((k, (!delete).then(|| std::mem::take(&mut session.history))));
            if self.closed.len() > 64 {
                self.closed.pop_front();
            }
            retired.push(session);
        }
        retired
    }
}

impl Session {
    fn summary(&self) -> Value {
        json!({
            "threadId":self.key.0,"terminalId":self.key.1,"cwd":self.cwd,"worktreePath":self.worktree,
            "status":if self.process.is_some() {"running"} else {"exited"},
            "pid":self.process.as_ref().map(|p|p.pid),"label":self.label,"updatedAt":self.updated,
            "hasRunningSubprocess":self.busy,"exitCode":self.exit,"exitSignal":null,
        })
    }

    fn snapshot(&self, input: &Input) -> Value {
        let cursor = input.after_sequence.filter(|n| {
            *n <= self.sequence
                && input.session_generation.as_deref() == Some(&self.generation.to_string())
        });
        let (history, incremental) = self
            .history
            .snapshot(input.max_history_bytes.unwrap_or(usize::MAX), cursor);
        let mut snapshot = self.summary();
        snapshot
            .as_object_mut()
            .unwrap()
            .remove("hasRunningSubprocess");
        snapshot["history"] = Value::String(history);
        snapshot["sequence"] = json!(self.sequence);
        snapshot["sessionGeneration"] = json!(self.generation.to_string());
        snapshot["incremental"] = json!(incremental);
        snapshot["supportsConditionalWrites"] = json!(true);
        snapshot["cols"] = json!(self.size.cols);
        snapshot["rows"] = json!(self.size.rows);
        snapshot
    }

    fn announce(&self, metadata: &Sender) {
        let _ = metadata.send(Arc::new(json!({"type":"upsert","terminal":self.summary()})));
    }

    fn publish(&self, mut event: Value) {
        if self.stream.receiver_count() == 0 {
            return;
        }
        event["threadId"] = json!(self.key.0);
        event["terminalId"] = json!(self.key.1);
        event["sequence"] = json!(self.sequence);
        let _ = self.stream.send(Arc::new(event));
    }

    fn emit(&mut self, event: Value) {
        self.sequence += 1;
        self.updated = now();
        self.publish(event);
    }

    fn activity(&mut self) {
        self.emit(
            json!({"type":"activity","label":self.label,"hasRunningSubprocess":self.busy,
            "cols":self.size.cols,"rows":self.size.rows}),
        );
    }

    fn resize(&mut self, input: &Input) -> Result<(), Value> {
        let process = self
            .process
            .as_ref()
            .ok_or_else(|| error(&self.key, "TerminalNotRunningError"))?;
        let size = grid(input, self.size).ok_or_else(|| missing(&self.key))?;
        if (size.rows, size.cols) != (self.size.rows, self.size.cols) {
            process.master.resize(size).map_err(|e| {
                json!({"_tag":"TerminalResizeError",
                "threadId":self.key.0,"terminalId":self.key.1,"terminalPid":process.pid,
                "cols":size.cols,"rows":size.rows,"cause":e.to_string()})
            })?;
            self.size = size;
            self.activity();
        }
        Ok(())
    }

    fn write(&mut self, input: Input, viewer: &Arc<()>) -> Result<(), Value> {
        if let Some(pid) = input.expected_pid
            && self.process.as_ref().map(|p| p.pid) != Some(pid)
        {
            return Err(json!({"_tag":"TerminalProcessChangedError"}));
        }
        let process = self
            .process
            .as_ref()
            .ok_or_else(|| error(&self.key, "TerminalNotRunningError"))?;
        let invalid = || {
            json!({"_tag":"TerminalWriteError","threadId":self.key.0,
            "terminalId":self.key.1,"terminalPid":process.pid,"cause":"Invalid input or full terminal buffer"})
        };
        if input.data.encode_utf16().count() > 65536
            || (input.data.is_empty() != (input.plain_write.as_deref() == Some("abort")))
        {
            return Err(invalid());
        }
        let bracketed = input.bracketed_paste.is_some();
        let phase = input
            .bracketed_paste
            .as_deref()
            .or(input.plain_write.as_deref());
        let mut data = input.data;
        if let Some(phase) = phase {
            if input.binary || input.reply || (bracketed && input.plain_write.is_some()) {
                return Err(invalid());
            }
            let owner = Arc::downgrade(viewer);
            if phase == "start" {
                if bracketed && !data.starts_with("\x1b[200~") {
                    return Err(invalid());
                }
                if self
                    .paste
                    .as_ref()
                    .is_some_and(|p| p.owner.strong_count() > 0 && !p.owner.ptr_eq(&owner))
                {
                    return Err(invalid());
                }
                self.paste = Some(Paste {
                    owner,
                    bracketed,
                    data,
                });
                return Ok(());
            }
            let Some(paste) = self
                .paste
                .as_mut()
                .filter(|p| p.owner.ptr_eq(&owner) && p.bracketed == bracketed)
            else {
                return if phase == "abort" {
                    Ok(())
                } else {
                    Err(invalid())
                };
            };
            if phase == "abort" {
                self.paste = None;
                return Ok(());
            }
            if !matches!(phase, "continue" | "end") || paste.data.len() + data.len() > 1024 * 1024 {
                self.paste = None;
                return Err(invalid());
            }
            paste.data.push_str(&data);
            if phase == "continue" {
                return Ok(());
            }
            data = self.paste.take().unwrap().data;
            if bracketed && !data.ends_with("\x1b[201~") {
                return Err(invalid());
            }
        }
        let bytes = if input.binary {
            data.chars()
                .map(|ch| u8::try_from(ch as u32))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| invalid())?
        } else {
            data.into_bytes()
        };
        process.input.try_send(bytes).map_err(|_| invalid())
    }
}

fn output(state: &Shared, key: &Key, id: Uuid, text: String) -> bool {
    let Some(shared) = state.upgrade() else {
        return false;
    };
    let Ok(mut state) = shared.lock() else {
        return false;
    };
    let State {
        sessions, metadata, ..
    } = &mut *state;
    let Some(s) = sessions.get_mut(key) else {
        return false;
    };
    let Some(process) = s.process.as_ref().filter(|p| p.id == id) else {
        return false;
    };
    let busy = process.busy();
    if busy != s.busy {
        s.busy = busy;
        s.activity();
        s.announce(metadata);
    }
    s.sequence += 1;
    s.updated = now();
    if s.stream.receiver_count() > 0 {
        s.publish(json!({"type":"output","data":text}));
    }
    s.history.push(s.sequence, text);
    true
}

fn write_failed(state: &Shared, key: &Key, id: Uuid) {
    if let Some(shared) = state.upgrade()
        && let Ok(mut state) = shared.lock()
        && let Some(s) = state.sessions.get_mut(key)
        && s.process.as_ref().is_some_and(|p| p.id == id)
    {
        s.emit(json!({"type":"error","message":"The shell stopped accepting input."}));
    }
}

fn exited(state: &Shared, key: &Key, id: Uuid) {
    let Some(shared) = state.upgrade() else {
        return;
    };
    let mut process = {
        let Ok(mut state) = shared.lock() else { return };
        let Some(s) = state.sessions.get_mut(key) else {
            return;
        };
        let Some(process) = s.process.take_if(|p| p.id == id) else {
            return;
        };
        process
    };
    let code = process.reap();
    if let Ok(mut state) = shared.lock() {
        let State {
            sessions, metadata, ..
        } = &mut *state;
        if let Some(s) = sessions.get_mut(key)
            && s.process_id == id
        {
            s.paste = None;
            s.exit = code;
            s.busy = false;
            s.emit(json!({"type":"exited","exitCode":code,"exitSignal":null}));
            s.announce(metadata);
        }
    }
}

#[test]
fn draft_terminal_requires_an_active_registered_root() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let data = tmp.path().join("data");
    std::fs::create_dir(&data)?;
    let store = Store::editable(&data.canonicalize()?)?;
    let root = tempfile::tempdir()?;
    let cwd = root.path().canonicalize()?;
    let key = (Uuid::new_v4().to_string(), "term-1".to_owned());
    assert!(directory(&store, &key, &cwd, None, true).is_err());
    store.mutate_project(&json!({"type":"project.create","commandId":"new","projectId":"p","title":"Draft","workspaceRoot":cwd}))?;
    assert!(directory(&store, &key, &cwd, None, true).is_ok());
    assert!(directory(&store, &key, &cwd, None, false).is_err());
    assert!(directory(&store, &key, &cwd, Some(&cwd), true).is_err());
    let child = cwd.join("child");
    std::fs::create_dir(&child)?;
    assert!(directory(&store, &key, &child, None, true).is_err());
    store.connection()?.execute(
        "UPDATE projection_projects SET archived_at='2026-01-01' WHERE project_id='p'",
        [],
    )?;
    assert!(directory(&store, &key, &cwd, None, true).is_err());
    Ok(())
}

#[test]
fn scratch_terminal_keeps_private_folder_after_first_message() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let home = tmp.path().canonicalize()?;
    let data = home.join("data");
    let scratch = home.join("scratch");
    std::fs::create_dir(&data)?;
    std::fs::create_dir(&scratch)?;
    let store = Store::editable(&data)?;
    store.mutate_project(&json!({"type":"project.create","commandId":"scratch","projectId":"p","title":"No project","workspaceRoot":scratch}))?;
    let key = (Uuid::new_v4().to_string(), "term-1".to_owned());
    assert!(directory(&store, &key, &scratch, None, false).is_err());
    let (cwd, folder) = directory(&store, &key, &scratch, None, true).unwrap();
    assert_eq!(cwd.parent(), Some(scratch.as_path()));
    assert_eq!(folder.as_ref(), Some(&cwd));
    std::fs::write(cwd.join("notes"), b"draft")?;
    store.dispatch(&json!({"type":"thread.create","commandId":"first","threadId":key.0,"projectId":"p","title":"First","createdBy":"user","creationSource":"web","modelSelection":{"instanceId":"test","model":"test"},"runtimeMode":"auto","interactionMode":"default","branch":null,"worktreePath":null}))?;
    assert_eq!(
        directory(&store, &key, &scratch, None, false).unwrap().0,
        cwd
    );
    assert_eq!(
        directory(&store, &key, &cwd, Some(&cwd), false).unwrap().0,
        cwd
    );
    assert_eq!(std::fs::read(cwd.join("notes"))?, b"draft");
    let other = (Uuid::new_v4().to_string(), "term-1".to_owned());
    assert!(directory(&store, &other, &cwd, None, true).is_err());
    assert_ne!(
        directory(&store, &other, &scratch, None, true).unwrap().0,
        cwd
    );
    Ok(())
}
