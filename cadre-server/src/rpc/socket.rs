use super::{
    App, auth,
    background::Service,
    events::{Events, send, service_frame},
    methods,
    subscription::{Feed, Subscription},
};
use axum::extract::ws::{Message, WebSocket};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio_stream::{StreamExt, wrappers::BroadcastStream};

#[derive(Deserialize)]
#[serde(tag = "_tag")]
enum Frame {
    Ping,
    Ack,
    Interrupt {
        #[serde(rename = "requestId")]
        request_id: Value,
    },
    Eof,
    Request {
        id: Value,
        tag: String,
        payload: Value,
        #[serde(default, rename = "isNotification")]
        notification: bool,
        #[serde(default)]
        discard: bool,
    },
}

fn frames(data: &[u8], access: auth::Permissions) -> Option<Vec<Value>> {
    let frames = match serde_json::from_slice::<Value>(data) {
        Ok(Value::Array(batch)) if batch.len() <= 64 => batch,
        Ok(one @ Value::Object(_)) => vec![one],
        _ => return None,
    };
    if data.len() > 256 * 1024
        && (frames.len() != 1
            || !match frames[0]["tag"].as_str() {
                Some("projects.writeFile") => access.file_write && data.len() <= 7 * 1024 * 1024,
                Some("assets.persistChatAttachments") => access.editable,
                _ => false,
            })
    {
        return None;
    }

    Some(frames)
}

fn provider_method(app: &App, tag: &str) -> bool {
    tag.starts_with("provider.auth.")
        || matches!(
            tag,
            "mcpGateway.signIn.start"
                | "mcpGateway.signOut"
                | "tools.agentMcpServers"
                | "mcpGateway.servers"
                | "mcpGateway.serverIcons"
                | "server.acceptAcpRegistryUrlAuth"
        )
        || !app.providers.is_empty() && matches!(tag, "subscribeServerConfig" | "server.getConfig")
}

enum Action {
    Send(Value),
    Pending,
    Close,
}

struct Session<'a> {
    app: &'a App,
    access: auth::Permissions,
    current: uuid::Uuid,
    viewer: Arc<()>,
    preview: crate::preview::Viewer<'a>,
    events: Events,
}

impl Session<'_> {
    async fn request(&mut self, id: Value, tag: String, payload: Value) -> Action {
        let (app, access, current) = (self.app, self.access, self.current);
        let events = &mut self.events;
        if tag == "server.reportClientActivity" {
            return Action::Send(service_frame(
                id,
                Ok((Value::Null, None)),
                &mut events.streams,
            ));
        }
        let feed = Feed::for_method(&tag, &payload);
        if !events.accepts(&id, &tag, feed.is_some()) {
            return Action::Close;
        }
        let streams = &mut events.streams;
        let frame = match tag.as_str() {
            "subscribeWorktreeSetup" | "worktreeSetup.cancel" => {
                service_frame(id, app.setup.call(access, &tag, &payload), streams)
            }
            "provider.chatgpt.handoff.subscribe" => {
                events.progress.insert(
                    id,
                    crate::provider::chatgpt::handoff(app.clone(), access, current, payload),
                );
                return Action::Pending;
            }
            "server.updateServerWithProgress" => {
                events.progress.insert(
                    id,
                    crate::updates::subscribe(app.clone(), access, current, payload),
                );
                return Action::Pending;
            }
            "peerLinks.subscribeThread" => {
                events
                    .progress
                    .insert(id, crate::peers::thread::subscribe(app.clone(), payload));
                return Action::Pending;
            }
            "orchestration.subscribePromptSuggestion" => {
                let reply = payload["threadId"]
                    .as_str()
                    .filter(|key| !key.is_empty() && key.len() <= 512)
                    .map(|key| app.settings.subscribe_suggestion(key))
                    .ok_or_else(|| json!({"_tag":"InvalidThreadId"}));

                service_frame(id, reply, streams)
            }
            "pullRequests.subscribeRefreshes" => {
                service_frame(id, Ok(app.pr_refreshes.subscribe()), streams)
            }
            "cloud.installRelayClient" => {
                events
                    .progress
                    .insert(id, crate::relay::subscribe(app.clone(), access));
                return Action::Pending;
            }
            "subscribePreviewEvents" => {
                streams.insert(id, BroadcastStream::new(app.preview.events.subscribe()));
                return Action::Pending;
            }
            _ if crate::preview::handles(&tag) => {
                let reply = app.preview.call(&self.preview, &id, access, &tag, payload);
                service_frame(id, reply, streams)
            }
            "subscribeAuthAccess" => {
                service_frame(id, app.auth.subscribe(current, access), streams)
            }
            "subscribeServerConfig" if app.providers.is_empty() => {
                let changes = app.settings.events.subscribe();
                let value = json!({"version":1,"type":"snapshot","config":app.configuration()});
                service_frame(id, Ok((value, Some(changes))), streams)
            }

            _ => return self.dispatch(id, tag, payload, feed).await,
        };
        Action::Send(frame)
    }

    async fn dispatch(
        &mut self,
        id: Value,
        tag: String,
        payload: Value,
        feed: Option<Feed>,
    ) -> Action {
        let (app, access, current) = (self.app, self.access, self.current);
        let events = &mut self.events;
        if let Some(service) = Service::resolve(&tag, &payload) {
            if events.pending.len() >= 8 {
                return Action::Close;
            }
            let request = tokio_stream::once((app.clone(), tag, payload))
                .then(move |(app, tag, payload)| service.run(app, access, current, tag, payload));
            events.pending.insert(id, Box::pin(request));
            return Action::Pending;
        }

        let reply = if provider_method(app, &tag) {
            crate::provider::call(app, access, current, &tag, payload).await
        } else if crate::git::handles(&tag) {
            crate::git::call(app, access, &tag, payload).await
        } else if tag.starts_with("terminal.") || tag == "subscribeTerminalMetadata" {
            crate::terminal::call(app, access, self.viewer.clone(), tag, payload).await
        } else {
            let marker = payload["requestCompletionMarker"] == true;
            return Action::Send(
                match (methods::call(app, &tag, payload, access).await, feed) {
                    (Ok(value), Some(feed)) => {
                        let (sub, frame) = Subscription::start(app, id, feed, value, marker);
                        events.subscriptions.push(sub);
                        frame
                    }
                    (Ok(value), None) => {
                        json!({"_tag":"Exit","requestId":id,"exit":{"_tag":"Success","value":value}})
                    }
                    (Err(cause), _) => {
                        json!({"_tag":"Exit","requestId":id,"exit":{"_tag":"Failure","cause":[cause]}})
                    }
                },
            );
        };
        Action::Send(service_frame(id, reply, &mut events.streams))
    }
}

pub(super) async fn serve(
    mut socket: WebSocket,
    app: App,
    access: auth::Permissions,
    current: uuid::Uuid,
) {
    let mut session = Session {
        app: &app,
        access,
        current,
        viewer: Arc::new(()),
        preview: app.preview.viewer(),
        events: Events::new(&app),
    };
    while let Some(message) = session
        .events
        .next_message(&mut socket, &app, current)
        .await
    {
        let data = match &message {
            Message::Text(text) => text.as_bytes(),
            Message::Binary(data) => data.as_ref(),
            Message::Close(_) => break,
            Message::Ping(_) | Message::Pong(_) => continue,
        };
        let Some(batch) = frames(data, access) else {
            return;
        };
        for value in batch {
            let Ok(frame) = serde_json::from_value::<Frame>(value) else {
                return;
            };
            let response = match frame {
                Frame::Ping => json!({"_tag":"Pong"}),
                Frame::Ack => continue,
                Frame::Eof => return,
                Frame::Interrupt { request_id } => {
                    session.events.interrupt(&request_id);
                    session.preview.interrupt(&request_id);
                    json!({
                        "_tag":"Exit","requestId":request_id,
                        "exit":{"_tag":"Failure","cause":[{"_tag":"Interrupt"}]}
                    })
                }
                Frame::Request {
                    id,
                    tag,
                    payload,
                    notification,
                    discard,
                } => {
                    if !id.is_string() && !id.is_number() {
                        return;
                    }
                    if tag == "server.reportClientActivity" {
                        app.diagnostics.activity(&session.viewer, &payload);
                    }
                    if notification || discard {
                        continue;
                    }

                    match session.request(id, tag, payload).await {
                        Action::Pending => continue,
                        Action::Close => return,
                        Action::Send(frame) => frame,
                    }
                }
            };
            if !send(&mut socket, response).await {
                return;
            }
        }
    }
}
