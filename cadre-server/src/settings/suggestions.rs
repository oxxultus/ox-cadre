use super::Settings;
use crate::{rpc::ServiceReply, turn::Job};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock},
    time::Instant,
};
use tokio::sync::{broadcast, oneshot};

#[derive(Default)]
pub(super) struct Suggestions(HashMap<String, Entry>);
struct Entry {
    changed: Instant,
    value: Value,
    pending: Option<(String, oneshot::Sender<()>)>,
    events: broadcast::Sender<Arc<Value>>,
}
impl Entry {
    fn reset(&mut self) {
        self.pending = None;
        self.set(Value::Null);
    }

    fn sampling(&self) -> bool {
        self.pending.as_ref().is_some_and(|(_, tx)| !tx.is_closed())
    }

    fn set(&mut self, value: Value) {
        if self.value != value {
            self.changed = Instant::now();
            self.value = value;
            let _ = self.events.send(Arc::new(self.value.clone()));
        }
    }
}

impl Suggestions {
    fn entry(&mut self, thread: &str) -> &mut Entry {
        self.0.retain(|_, entry| {
            entry.sampling() || !entry.value.is_null() || entry.events.receiver_count() != 0
        });
        if self.0.len() >= 128
            && !self.0.contains_key(thread)
            && let Some(key) = self
                .0
                .iter()
                .filter(|(_, e)| !e.sampling() && e.events.receiver_count() == 0)
                .min_by_key(|(_, e)| e.changed)
                .map(|(k, _)| k.clone())
        {
            self.0.remove(&key);
        }
        self.0.entry(thread.to_owned()).or_insert_with(|| Entry {
            changed: Instant::now(),
            value: Value::Null,
            pending: None,
            events: broadcast::channel(8).0,
        })
    }

    pub(super) fn clear(&mut self) {
        for entry in self.0.values_mut() {
            entry.reset();
        }
    }
}

pub(crate) struct Suggestion {
    pub cancelled: oneshot::Receiver<()>,
    pub selection: Option<Value>,
}

impl Settings {
    pub(crate) fn subscribe_suggestion(&self, thread: &str) -> ServiceReply {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let entry = state.suggestions.entry(thread);
        (entry.value.clone(), Some(entry.events.subscribe()))
    }

    pub(crate) fn begin_prompt(&self, job: &Job) -> Option<Suggestion> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = state.suggestions.0.get_mut(&job.thread) {
            entry.reset();
        }
        if !job.suggestions
            || job.structured
            || state.preferences["promptSuggestionsEnabled"] != true
        {
            return None;
        }
        let (cancel, cancelled) = oneshot::channel();
        state.suggestions.entry(&job.thread).pending = Some((job.run.clone(), cancel));
        let selection = state
            .preferences
            .get("promptSuggestionModelSelection")
            .filter(|v| v.is_object())
            .cloned();
        Some(Suggestion {
            cancelled,
            selection,
        })
    }

    pub(crate) fn suggest(&self, job: &Job, candidate: &str) {
        static UPDATE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?i)^Update on pull request #\d+(?: \(|[,:])").unwrap());
        let text = candidate.trim();
        if text.len() > 8192
            || !text.chars().any(char::is_alphanumeric)
            || text.starts_with("Delegated task")
            || UPDATE.is_match(text)
        {
            return;
        }
        let lower = text.to_lowercase();
        if matches!(lower.as_str(), "(background)" | "[background]")
            || lower
                .strip_prefix("ultrathink:")
                .unwrap_or(&lower)
                .trim_start()
                .starts_with("[user attached one or more files without additional text")
            || (!job.attachments.is_empty() && job.prompt.trim().to_lowercase() == lower)
        {
            return;
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = state.suggestions.0.get_mut(&job.thread)
            && entry
                .pending
                .as_ref()
                .is_some_and(|(run, _)| run == &job.run)
        {
            entry.pending = None;
            entry.set(json!({"runId":job.run,"text":text}));
        }
    }
}
