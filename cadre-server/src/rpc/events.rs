use super::{
    App, ServiceReply,
    subscription::{Feed, Subscription},
};
use crate::command::Change;
use axum::extract::ws::{Message, WebSocket};
use serde_json::{Value, json};
use std::{pin::Pin, sync::Arc};
use tokio::sync::broadcast;
use tokio_stream::{
    Stream, StreamExt, StreamMap,
    wrappers::{BroadcastStream, ReceiverStream},
};

type Pending = Pin<Box<dyn Stream<Item = (bool, Result<ServiceReply, Value>)> + Send>>;
type Feeds = StreamMap<Value, BroadcastStream<Arc<Value>>>;

#[derive(Default)]
pub(super) struct Events {
    pub(super) streams: Feeds,
    pub(super) progress: StreamMap<Value, ReceiverStream<Result<Value, Value>>>,
    pub(super) pending: StreamMap<Value, Pending>,
    pub(super) subscriptions: Vec<Subscription>,
    changes: Option<broadcast::Receiver<Arc<Change>>>,
}

fn mark_current(event: &mut Arc<Value>, current: uuid::Uuid) {
    if event["type"] == "clientUpserted" && event["payload"]["sessionId"] == current.to_string() {
        Arc::make_mut(event)["payload"]["current"] = json!(true);
    } else if event["type"] == "snapshot" && event["payload"]["clientSessions"].is_array() {
        let current = current.to_string();
        if let Some(client) = Arc::make_mut(event)["payload"]["clientSessions"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|s| s["sessionId"] == current)
        {
            client["current"] = json!(true);
        }
    }
}
fn is_closed(event: &Value) -> bool {
    (event["running"] == false
        && matches!(event["kind"].as_str(), Some("replace" | "append"))
        && event["truncated"].is_boolean())
        || event["type"] == "closed" && event.get("serverEpoch").is_none()
        || matches!(
            event["kind"].as_str(),
            Some("action_finished" | "action_failed")
        )
}
fn is_live(tag: &str) -> bool {
    matches!(
        tag,
        "server.updateServerWithProgress"
            | "peerLinks.subscribeThread"
            | "terminal.attach"
            | "terminal.observe"
            | "subscribeDeviceState"
            | "homeWidgets.subscribe"
            | "workflows.subscribe"
            | "workflows.counts"
            | "scheduledTasks.subscribe"
            | "subscribeWorktreeSetup"
            | "subscribeTerminalMetadata"
            | "provider.auth.subscribe"
            | "provider.chatgpt.handoff.subscribe"
            | "provider.install.subscribe"
            | "git.runStackedAction"
            | "subscribeResourceTelemetry"
            | "server.getStorageCleanupReport"
            | "server.getDatabaseStorage"
            | "orchestration.subscribePromptSuggestion"
            | "orchestration.subscribeCommandOutput"
            | "cloud.installRelayClient"
            | "subscribePreviewEvents"
            | "subscribeHtmlPreviewTheme"
            | "subscribeDiscoveredLocalServers"
            | "subscribeProjectClones"
            | "pullRequests.subscribeRefreshes"
            | "subscribeAuthAccess"
            | "subscribeServerConfig"
            | "subscribeVcsBranch"
            | "subscribeVcsStatus"
    )
}

impl Events {
    pub(super) fn new(app: &App) -> Self {
        // Subscribe before reading snapshots. Their sequence filters earlier commits.
        let changes = app
            .store
            .changes
            .as_ref()
            .map(|updates| updates.subscribe());
        Self {
            changes,
            ..Self::default()
        }
    }

    pub(super) fn accepts(&self, id: &Value, tag: &str, feed: bool) -> bool {
        let Self {
            streams,
            progress,
            pending,
            subscriptions,
            ..
        } = self;
        let in_use = subscriptions.iter().any(|s| &s.id == id)
            || progress.contains_key(id)
            || streams.contains_key(id)
            || pending.contains_key(id);
        !in_use
            && (!(feed || is_live(tag))
                || subscriptions.len() + streams.len() + progress.len() + pending.len() < 128)
    }

    pub(super) fn interrupt(&mut self, id: &Value) {
        self.subscriptions.retain(|s| &s.id != id);
        self.progress.remove(id);
        self.streams.remove(id);
        self.pending.remove(id);
    }

    pub(super) async fn next_message(
        &mut self,
        socket: &mut WebSocket,
        app: &App,
        current: uuid::Uuid,
    ) -> Option<Message> {
        let Self {
            streams,
            progress,
            pending,
            subscriptions,
            changes,
        } = self;
        loop {
            tokio::select! {
            Some((id, (finite,reply))) = pending.next(), if !pending.is_empty() => {
               pending.remove(&id);
               let frame = match reply {
                   Ok((value,None)) if finite => {
                       if !send(socket, json!({"_tag":"Chunk","requestId":id,"values":[value]})).await { return None; }
                       service_frame(id,Ok((Value::Null,None)),streams)
                   }
                   result => service_frame(id,result,streams),
               };
               if !send(socket,frame).await { return None; }
            }
            Some((id, event)) = progress.next(), if !progress.is_empty() => {
               let result = match event {
                   Ok(value) => {
                       let done = value["type"]=="complete" || value["phase"]=="finished";
                       if !send(socket,json!({"_tag":"Chunk","requestId":id,"values":[value]})).await { return None; }
                       if !done { continue; }
                       Ok((Value::Null,None))
                   }
                   Err(error) => Err(error),
               };
               progress.remove(&id);
               if !send(socket,service_frame(id,result,streams)).await { return None; }
            }
            Some((id, update)) = streams.next(), if !streams.is_empty() => {
               let mut event = update.ok()?;
               mark_current(&mut event,current);
               let chunk = json!({"_tag":"Chunk","requestId":id,"values":[&*event]});
               if !send(socket,chunk).await { return None; }
               if is_closed(&event) {
                   streams.remove(&id);
                   let exit = json!({"_tag":"Exit","requestId":id,"exit":{"_tag":"Success","value":null}});
                   if !send(socket,exit).await { return None; }
               }
            }
            incoming = socket.recv() => return incoming?.ok(),
            next = async {
               match changes.as_mut() {
                   Some(stream) => stream.recv().await,
                   None => std::future::pending().await,
               }
            } => {
               // Reconnect on lag to obtain a fresh snapshot.
               let change = next.ok()?;
               for sub in subscriptions.iter_mut() {
                   if let Some(mut frame) = sub.update(&change) {
                       if change.event.is_none() && matches!(sub.feed,Feed::Shell) {
                           crate::git::identity::project(app,&mut frame["values"][0]["project"]).await;
                       }
                       if !send(socket,frame).await { return None; }
                   }
               }
            }
            }
        }
    }
}

pub(super) async fn send(socket: &mut WebSocket, response: Value) -> bool {
    let Ok(encoded) = serde_json::to_string(&response) else {
        return false;
    };
    encoded.len() <= 4 * 1024 * 1024 && socket.send(Message::Text(encoded.into())).await.is_ok()
}

pub(super) fn service_frame(
    id: Value,
    reply: Result<ServiceReply, Value>,
    streams: &mut Feeds,
) -> Value {
    match reply {
        Ok((value, Some(events))) => {
            streams.insert(id.clone(), BroadcastStream::new(events));
            json!({"_tag":"Chunk","requestId":id,"values":[value]})
        }
        Ok((value, None)) => {
            json!({"_tag":"Exit","requestId":id,"exit":{"_tag":"Success","value":value}})
        }
        Err(error) => {
            json!({"_tag":"Exit","requestId":id,"exit":{"_tag":"Failure","cause":[{"_tag":"Fail","error":error}]}})
        }
    }
}
