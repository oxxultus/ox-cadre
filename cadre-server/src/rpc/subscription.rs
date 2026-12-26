use super::*;
use crate::command::{Change, TextDelta};

pub(super) enum Feed {
    LinkedThreads,
    Shell,
    Thread {
        id: String,
        deltas: bool,
        compact: bool,
    },
    Lifecycle,
}

impl Feed {
    pub(super) fn for_method(tag: &str, payload: &Value) -> Option<Self> {
        match tag {
            "pullRequests.subscribeLinkedThreadRefreshes" => Some(Feed::LinkedThreads),
            "subscribeServerLifecycle" => Some(Feed::Lifecycle),
            "orchestration.subscribeShell" => Some(Feed::Shell),
            "orchestration.subscribeThread" => Some(Feed::Thread {
                id: payload["threadId"].as_str().unwrap_or_default().to_owned(),
                deltas: payload["acceptTextDeltas"] == true,
                compact: payload["acceptCompactItemBodies"] == true,
            }),
            _ => None,
        }
    }
}
pub(super) struct Subscription {
    pub(super) id: Value,
    pub(super) feed: Feed,
    sequence: u64,
}
impl Subscription {
    pub(super) fn start(
        app: &App,
        id: Value,
        feed: Feed,
        value: Value,
        marker: bool,
    ) -> (Self, Value) {
        let sequence = value["snapshotSequence"]
            .as_u64()
            .or_else(|| value["snapshot"]["snapshotSequence"].as_u64())
            .unwrap_or(0);

        let lifecycle = matches!(feed, Feed::Lifecycle);
        let shell = matches!(feed, Feed::Shell);
        let subscription = Self {
            id: id.clone(),
            feed,
            sequence,
        };
        let mut values = vec![value];
        if lifecycle {
            values.push(json!({"version":1,"type":"ready","sequence":2,"payload":{
                                    "at":app.started,"environment":app.config["environment"]}}));
        } else if marker {
            let mut sync = json!({"kind":"synchronized","eventLogId":app.event_log_id});
            if shell {
                sync["throughSequence"] = json!(sequence);
            }
            values.push(sync);
        }

        (
            subscription,
            json!({"_tag":"Chunk","requestId":id,"values":values}),
        )
    }
    pub(super) fn update(&mut self, change: &Change) -> Option<Value> {
        if change.sequence <= self.sequence {
            return None;
        }
        self.sequence = change.sequence;
        let item = match &self.feed {
            Feed::LinkedThreads
                if change.event.as_ref().is_some_and(|event| {
                    event["type"] == "thread.deleted"
                        || event["type"] == "thread.pull-request-synced"
                        || matches!(
                            event["type"].as_str(),
                            Some(
                                "thread.metadata-updated"
                                    | "thread.archived"
                                    | "thread.unarchived"
                                    | "thread.settled"
                                    | "thread.unsettled"
                            )
                        ) && change.shell["pullRequests"]
                            .as_array()
                            .is_some_and(|links| !links.is_empty())
                }) =>
            {
                json!(change.sequence)
            }
            Feed::Shell if change.shell.is_null() => return None,
            Feed::Shell if change.shell["removed"].is_string() => json!({"kind":"thread.removed",
                "sequence":change.sequence,"threadId":change.shell["removed"],
                "location":if change.shell["archivedAt"].is_null(){"active"}else{"archive"}}),
            Feed::Shell if change.event.is_none() && change.shell["deletedAt"].is_string() => {
                json!({"kind":"project.removed","sequence":change.sequence,"projectId":change.shell["id"]})
            }
            Feed::Shell if change.event.is_none() => {
                json!({"kind":"project.updated","sequence":change.sequence,"project":change.shell})
            }
            Feed::Shell => json!({"kind":"thread.updated","sequence":change.sequence,
                "location":if change.shell["archivedAt"].is_null() {"active"} else {"archive"},
                "thread":change.shell}),
            Feed::Thread {
                id,
                deltas,
                compact,
            } if change
                .event
                .as_ref()
                .is_some_and(|event| event["threadId"] == *id) =>
            {
                let event = change.event.as_ref()?;
                match (&change.delta, deltas) {
                    (Some(TextDelta::Mirrored), true) => return None,
                    (Some(TextDelta::Append { offset, chunk }), true) => json!({
                        "kind":"text-delta","sequence":change.sequence,"target":"message",
                        "id":event["payload"]["messageId"],"mirrorItemId":event["payload"]["id"],
                        "offset":offset,"chunk":chunk,"occurredAt":event["occurredAt"],
                    }),
                    _ => {
                        let mut event = event.clone();
                        if *compact && event["type"] == "turn-item.updated" {
                            detail::wire::defer_output(&mut event["payload"]);
                        }
                        let mut item = json!({"kind":"event","sequence":change.sequence});
                        item["event"] = event;
                        item
                    }
                }
            }
            _ => return None,
        };
        Some(json!({"_tag":"Chunk","requestId":self.id,"values":[item]}))
    }
}
