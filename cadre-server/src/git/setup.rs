use super::*;
use std::{
    collections::HashMap,
    sync::{Mutex, MutexGuard},
};
use tokio::sync::Notify;

#[derive(Default)]
pub(crate) struct Registry(Mutex<HashMap<String, Arc<Attempt>>>);

#[derive(Default)]
pub(super) struct Attempt {
    state: Mutex<State>,
    interrupted: Notify,
}

struct State {
    snapshot: Value,
    feeds: [broadcast::Sender<Arc<Value>>; 2],
    cancelling: bool,
    committed: bool,
    sequence: u64,
}

fn now() -> Value {
    json!(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}

impl Default for State {
    fn default() -> Self {
        Self {
            snapshot: Value::Null,
            feeds: std::array::from_fn(|_| broadcast::channel(16).0),
            cancelling: false,
            committed: false,
            sequence: 0,
        }
    }
}

impl State {
    fn view(&self, full: bool) -> Value {
        let mut out = self.snapshot.clone();
        if !full && let Some(stages) = out.get_mut("stages").and_then(Value::as_array_mut) {
            stages.retain(|s| s["id"] != "check-project");
        }
        out
    }
    fn publish(&mut self) {
        if !self.snapshot.is_null() {
            self.sequence += 1;
            self.snapshot["sequence"] = json!(self.sequence);
        }
        for (index, feed) in self.feeds.iter().enumerate() {
            if feed.receiver_count() != 0 {
                let _ = feed.send(Arc::new(self.view(index == 1)));
            }
        }
    }
}

impl Registry {
    fn get(&self, id: &str) -> Arc<Attempt> {
        let mut rows = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if rows.len() >= 128 {
            rows.retain(|_, entry| {
                let current = entry.lock();
                Arc::strong_count(entry) > 1
                    || !current.snapshot.is_null()
                    || current.feeds.iter().any(|tx| tx.receiver_count() > 0)
            });
        }
        rows.entry(id.to_owned()).or_default().clone()
    }
    pub(crate) fn call(
        &self,
        access: auth::Permissions,
        tag: &str,
        input: &Value,
    ) -> Result<Reply, Value> {
        let id = input["threadId"].as_str().unwrap_or_default();
        if tag == "worktreeSetup.cancel" {
            if !access.editable {
                return Err(
                    json!({"_tag":"EnvironmentAuthorizationError","requiredScope":"orchestration:operate",
                    "message":"Cancelling setup requires thread access."}),
                );
            }
            let attempt = self.get(id);
            let mut state = attempt.lock();
            let cancelled =
                state.snapshot["phase"] == "running" && !state.committed && !state.cancelling;
            if cancelled {
                state.cancelling = true;
                attempt.interrupted.notify_one();
            }
            Ok((json!({"cancelled":cancelled}), None))
        } else {
            let full = input["includeProjectCheck"] == true;
            let attempt = self.get(id);
            let state = attempt.lock();
            Ok((
                state.view(full),
                Some(state.feeds[usize::from(full)].subscribe()),
            ))
        }
    }

    pub(super) fn begin(&self, id: &str) -> Result<Arc<Attempt>> {
        ensure!(id.len() <= 1024, "Invalid thread id");
        let attempt = self.get(id);
        let mut state = attempt.lock();
        ensure!(state.snapshot["phase"] != "running", "Setup in progress");
        state.cancelling = false;
        state.committed = false;
        let at = now();
        let stages=["check-project","fetch","checkout","submodules","setup-script","agent"].map(|stage|{
            let running=stage=="check-project";
            json!({"id":stage,"status":if running{"running"}else{"pending"},
                "startedAt":running.then_some(&at),"endedAt":null,"percent":null,"detail":null,"tail":[]})
        });
        state.snapshot = json!({"threadId":id,"phase":"running","startedAt":at,"endedAt":null,"stages":stages,
            "baseRef":null,"branch":null,"worktreePath":null,"error":null,"setupScript":null,
            "attemptId":uuid::Uuid::new_v4()});
        state.publish();
        drop(state);
        Ok(attempt)
    }
}

impl Attempt {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) async fn interrupted(&self) {
        loop {
            let notified = self.interrupted.notified();
            if self.lock().cancelling {
                return;
            }
            notified.await;
        }
    }

    pub(super) fn check(&self) -> Result<()> {
        ensure!(!self.lock().cancelling, "Worktree setup cancelled");
        Ok(())
    }

    pub(super) fn refs(&self, branch: &str, base: &str, fetch: bool) -> Result<()> {
        self.step(
            if fetch { "fetch" } else { "checkout" },
            None,
            Some((branch, base)),
        )
    }

    pub(super) fn checkout(&self) -> Result<()> {
        self.step("checkout", None, None)
    }

    // Once dispatch can start, cancellation must never remove an agent's working directory.
    pub(super) fn dispatch(&self, path: &str) -> Result<()> {
        self.step("agent", Some(path), None)
    }

    fn step(&self, next: &str, path: Option<&str>, refs: Option<(&str, &str)>) -> Result<()> {
        let mut state = self.lock();
        ensure!(!state.cancelling, "Worktree setup cancelled");
        if let Some((branch, base)) = refs {
            state.snapshot["branch"] = json!(branch);
            state.snapshot["baseRef"] = json!(base);
        }
        if let Some(path) = path {
            state.committed = true;
            state.snapshot["worktreePath"] = json!(path);
        }
        let at = now();
        for stage in state.snapshot["stages"].as_array_mut().unwrap() {
            if stage["id"] == next {
                if stage["status"] == "running" {
                    return Ok(());
                }
                stage["status"] = json!("running");
                stage["startedAt"] = at.clone();
                break;
            }
            if stage["status"] == "running" {
                stage["status"] = json!("done");
                stage["endedAt"] = at.clone();
            } else if stage["status"] == "pending" {
                stage["status"] = json!("skipped");
            }
        }
        state.publish();
        Ok(())
    }

    pub(super) fn finish(self: &Arc<Self>, success: bool) {
        let mut state = self.lock();
        let at = now();
        let cancelled = state.cancelling;
        let (phase, status) = if success {
            ("done", "done")
        } else if cancelled {
            ("cancelled", "skipped")
        } else {
            ("failed", "failed")
        };
        state.snapshot["phase"] = json!(phase);
        state.snapshot["endedAt"] = at.clone();
        if phase == "failed" {
            state.snapshot["error"] = json!("Worktree setup failed.");
        }
        for stage in state.snapshot["stages"].as_array_mut().unwrap() {
            if stage["status"] == "running" {
                stage["status"] = json!(status);
                stage["endedAt"] = at.clone();
            } else if stage["status"] == "pending" {
                stage["status"] = json!("skipped");
            }
        }
        state.publish();
        let sequence = state.sequence;
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(30)).await;
            if let Some(attempt) = weak.upgrade() {
                let mut state = attempt.lock();
                if state.sequence == sequence {
                    state.snapshot = Value::Null;
                    state.publish();
                }
            }
        });
    }
}
