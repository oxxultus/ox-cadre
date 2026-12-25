use super::*;
use std::sync::Arc;
use tokio::sync::watch;

pub(super) const READ_ACCESS: &str = "access:read";
pub(super) const WRITE_ACCESS: &str = "access:write";

pub(super) struct Pair {
    pub id: Uuid,
    pub credential: Credential,
    pub permissions: Permissions,
    pub mcp: Option<String>,
    pub for_peer: bool,
    pub(super) label: Option<String>,
}

impl Pair {
    pub(super) fn describe(&self) -> Value {
        let mut value = json!({"id":self.id, "subject":"local", "scopes":self.permissions.scopes(),
            "permissions":self.permissions.scopes(), "createdAt":self.credential.expires-TimeDelta::minutes(5),
            "expiresAt":self.credential.expires});
        if let Some(label) = &self.label {
            value["label"] = json!(label);
        }
        value
    }
}

impl Session {
    pub(super) fn method(&self) -> &'static str {
        if self.browser {
            "browser-session-cookie"
        } else if self.bound.is_some() {
            "dpop-access-token"
        } else {
            "bearer-access-token"
        }
    }

    pub(super) fn describe(&self, current: Uuid) -> Value {
        json!({"sessionId":self.id,"subject":"local","scopes":self.permissions.scopes(),
            "permissions":self.permissions.scopes(),
            "method":self.method(),
            "client":self.client,
            "issuedAt":self.issued_at,"expiresAt":self.access.expires,
            "lastConnectedAt":self.last_connected,"connected":self.connections>0,"current":self.id==current})
    }
}

impl StateData {
    pub(super) fn snapshot(&self, current: Uuid) -> Value {
        json!({"pairingLinks":self.pairs.iter().map(Pair::describe).chain(self.cloud.iter().map(connect::Pending::describe)).collect::<Vec<_>>(),
            "clientSessions":self.sessions.iter().map(|s|s.describe(current)).collect::<Vec<_>>(),
            "connectDevices":self.devices.values().collect::<Vec<_>>()})
    }
    pub(super) fn emit(&mut self, kind: &str, payload: Value) {
        self.revision += 1;
        let _ = self.events.send(Arc::new(
            json!({"version":1,"revision":self.revision,"type":kind,"payload":payload}),
        ));
    }

    pub(super) fn remove_pair(&mut self, i: usize) {
        let pair = self.pairs.swap_remove(i);
        self.emit("pairingLinkRemoved", json!({"id":pair.id}));
    }

    pub(super) fn remove_client(&mut self, i: usize) {
        let id = self.sessions.swap_remove(i).id;
        self.owners.remove(&id);
        self.connected.remove(&id);
        self.emit("clientRemoved", json!({"sessionId":id}));
    }

    pub(super) fn purge(&mut self) {
        peer::purge(self);
        let now = Utc::now();
        for i in (0..self.cloud.len()).rev() {
            if self.cloud[i].credential.expires <= now {
                self.remove_pending(i)
            }
        }
        for i in (0..self.pairs.len()).rev() {
            if self.pairs[i].credential.expires <= now {
                self.remove_pair(i);
            }
        }
        for i in (0..self.sessions.len()).rev() {
            if self.sessions[i].access.expires <= now {
                self.remove_client(i);
            }
        }
    }
}

impl Auth {
    pub fn expire(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.purge();
            state.replays.expire();
        }
    }

    pub fn subscribe(
        &self,
        current: Uuid,
        access: Permissions,
    ) -> Result<crate::rpc::ServiceReply, Value> {
        if !access.access_read {
            return Err(
                json!({"_tag":"EnvironmentAuthorizationError","requiredScope":READ_ACCESS,"message":"Access management is restricted."}),
            );
        }
        let mut state = self.state.lock().map_err(
            |_| json!({"_tag":"AuthAccessStreamError","message":"Session registry unavailable."}),
        )?;
        state.purge();
        let snapshot = json!({"version":1,"revision":state.revision,"type":"snapshot","payload":state.snapshot(current)});
        Ok((snapshot, Some(state.events.subscribe())))
    }

    pub fn connected(&self, id: Uuid) -> Option<watch::Receiver<()>> {
        let mut state = self.state.lock().ok()?;
        let session = state
            .sessions
            .iter_mut()
            .find(|s| s.id == id && s.access.expires > Utc::now())?;
        session.connections += 1;
        session.last_connected = Some(Utc::now());
        let closed = session.alive.subscribe();
        let info = session.describe(Uuid::nil());
        state.emit("clientUpserted", info);
        Some(closed)
    }

    pub fn disconnected(&self, id: Uuid) {
        if let Ok(mut state) = self.state.lock()
            && let Some(session) = state.sessions.iter_mut().find(|s| s.id == id)
        {
            session.connections = session.connections.saturating_sub(1);
            if session.connections == 0 {
                let info = session.describe(Uuid::nil());
                state.emit("clientUpserted", info);
            }
        }
    }
}

pub(super) fn modify(
    app: &App,
    headers: &HeaderMap,
    change: impl FnOnce(&mut StateData, Uuid, Permissions) -> Response,
) -> Response {
    let Ok(mut state) = app.auth.state.lock() else {
        return invalid();
    };
    state.purge();
    let Some(session) = app.auth.lookup(&mut state, headers) else {
        return invalid();
    };
    if !session.permissions.access_write {
        return (StatusCode::FORBIDDEN,Json(json!({"_tag":"EnvironmentScopeRequiredError","code":"insufficient_scope","requiredScope":WRITE_ACCESS,"traceId":Uuid::new_v4()}))).into_response();
    }
    let (id, permissions) = (session.id, session.permissions);
    change(&mut state, id, permissions)
}

fn invalid_scope() -> Response {
    (StatusCode::BAD_REQUEST,Json(json!({"_tag":"EnvironmentRequestInvalidError","code":"invalid_request","reason":"invalid_scope","traceId":Uuid::new_v4()}))).into_response()
}

pub async fn pair(
    State(app): State<App>,
    headers: HeaderMap,
    Json(input): Json<Value>,
) -> Response {
    let total = available(&app);
    modify(&app, &headers, |state, _, available| {
        if input["access"] == "full-access" && (available != total || input.get("scopes").is_some())
        {
            return invalid_scope();
        }
        issue(state, available, input)
    })
}
pub(super) fn issue(state: &mut StateData, available: Permissions, input: Value) -> Response {
    if !input.as_object().is_some_and(|obj| {
        obj.keys()
            .all(|key| matches!(key.as_str(), "label" | "scopes" | "purpose" | "access"))
    }) {
        return invalid_scope();
    }
    let label = match input.get("label") {
        None => None,
        Some(Value::String(text)) if !text.trim().is_empty() && text.len() <= 256 => {
            Some(text.trim().to_string())
        }
        _ => return invalid_scope(),
    };
    let permissions = if let Some(scopes) = input.get("scopes") {
        let Ok(names) = serde_json::from_value::<Vec<String>>(scopes.clone()) else {
            return invalid_scope();
        };
        if names
            .iter()
            .any(|name| name.is_empty() || name.contains(char::is_whitespace))
            || names
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                != names.len()
        {
            return invalid_scope();
        }
        let Some(grant) = available.grant(Some(&names.join(" "))) else {
            return invalid_scope();
        };
        grant
    } else {
        available
    };
    if state.pairs.len() >= 32 {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    let (token, permissions, mcp) =
        if input.get("purpose").is_some() || input.get("access").is_some() {
            if input.get("purpose").is_some() && input["purpose"] != "peer-link" {
                return invalid_scope();
            }
            let Some(mode) = input["access"].as_str() else {
                return invalid_scope();
            };
            let Some(restricted) = peer::scopes(permissions, mode) else {
                return invalid_scope();
            };
            (
                peer::pairing_code(peer::level(mode).unwrap()),
                restricted,
                Some(mode.to_owned()),
            )
        } else {
            (random_token(), permissions, None)
        };
    let pair = Pair {
        mcp,
        for_peer: input["purpose"] == "peer-link",
        id: Uuid::new_v4(),
        credential: Credential {
            token,
            expires: Utc::now() + TimeDelta::minutes(5),
        },
        permissions,
        label,
    };
    let mut reply = json!({"id":pair.id,"credential":pair.credential.token,"expiresAt":pair.credential.expires});
    if let Some(access) = &pair.mcp {
        if pair.for_peer {
            reply["purpose"] = json!("peer-link");
        }
        reply["access"] = json!(access);
    }
    if let Some(label) = &pair.label {
        reply["label"] = json!(label);
    }
    state.emit("pairingLinkUpserted", pair.describe());
    state.pairs.push(pair);
    Json(reply).into_response()
}

#[derive(Deserialize)]
pub struct Link {
    id: Uuid,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Client {
    session_id: Uuid,
}

pub async fn revoke_pair(
    State(app): State<App>,
    headers: HeaderMap,
    Json(input): Json<Link>,
) -> Response {
    modify(&app, &headers, |state, _, _| {
        if let Some(i) = state.cloud.iter().position(|c| c.id == input.id) {
            state.remove_pending(i);
            return Json(json!({"revoked":true})).into_response();
        }
        let index = state.pairs.iter().position(|pair| pair.id == input.id);
        if let Some(i) = index {
            state.remove_pair(i);
        }
        Json(json!({"revoked":index.is_some()})).into_response()
    })
}

pub async fn revoke_client(
    State(app): State<App>,
    headers: HeaderMap,
    Json(input): Json<Client>,
) -> Response {
    modify(&app, &headers, |state, current, _| {
        if input.session_id == current {
            return (StatusCode::FORBIDDEN,Json(json!({"_tag":"EnvironmentOperationForbiddenError","code":"operation_forbidden","reason":"current_session_revoke_not_allowed","traceId":Uuid::new_v4()}))).into_response();
        }
        let index = state
            .sessions
            .iter()
            .position(|session| session.id == input.session_id);
        if let Some(i) = index {
            if let Some(store) = &state.replays.store
                && store.revoke(input.session_id, false).is_err()
            {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
            state.remove_client(i);
        }
        Json(json!({"revoked":index.is_some()})).into_response()
    })
}

pub async fn revoke_others(State(app): State<App>, headers: HeaderMap) -> Response {
    modify(&app, &headers, |state, current, _| {
        if let Some(store) = &state.replays.store
            && store.revoke(current, true).is_err()
        {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        state.grants.clear();
        let others = state.sessions.len() - 1;
        for i in (0..state.sessions.len()).rev() {
            if state.sessions[i].id != current {
                state.remove_client(i);
            }
        }
        Json(json!({"revokedCount":others})).into_response()
    })
}
