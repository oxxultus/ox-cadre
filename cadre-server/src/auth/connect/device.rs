use super::*;

pub(in crate::auth) struct Pending {
    pub id: Uuid,
    pub credential: Credential,
    pub jkt: String,
    pub approval: bool,
    pub(super) client: Option<Value>,
    pub(super) scopes: Vec<&'static str>,
}
fn code(jkt: &str) -> String {
    let mut out = String::new();
    for b in jkt.bytes().take(8) {
        if out.len() == 4 {
            out.push('-')
        }
        let n = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_"
            .iter()
            .position(|c| *c == b)
            .unwrap_or(0);
        out.push(b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ"[n % 32] as char)
    }
    out
}
impl Pending {
    pub(in crate::auth) fn describe(&self) -> Value {
        let mut v = json!({"id":self.id,"subject":"cloud-connect","scopes":self.scopes,"permissions":self.scopes,"label":"Cadre Connect",
            "createdAt":self.credential.expires-TimeDelta::minutes(if self.approval{10}else{2}),"expiresAt":self.credential.expires});
        if self.approval {
            v["connectDeviceRequest"] = json!({"verificationCode":code(&self.jkt)});
            if let Some(client) = &self.client {
                v["connectDeviceRequest"]["client"] = client.clone()
            }
        }
        v
    }
}
impl StateData {
    pub(super) fn clear_connected(&mut self) {
        while !self.cloud.is_empty() {
            self.remove_pending(0)
        }
        let changed = !self.devices.is_empty();
        self.devices.clear();
        for i in (0..self.sessions.len()).rev() {
            if self.connected.contains_key(&self.sessions[i].id) {
                self.remove_client(i)
            }
        }
        if changed {
            let snapshot = self.snapshot(Uuid::nil());
            self.emit("snapshot", snapshot);
        }
    }
    pub(in crate::auth) fn remove_pending(&mut self, i: usize) {
        let p = self.cloud.swap_remove(i);
        self.emit("pairingLinkRemoved", json!({"id":p.id}));
    }
}
pub(in crate::auth) fn pending(
    app: &App,
    raw: &str,
    proof: Option<&dpop::Proof>,
    client: &Value,
) -> Option<Response> {
    let p = proof?;
    let mut state = app.auth.state.lock().ok()?;
    let item = state
        .cloud
        .iter_mut()
        .find(|c| c.approval && c.credential.matches(raw) && c.jkt == p.thumbprint)?;
    if item.client.is_none() {
        item.client = Some(client.clone());
        let data = item.describe();
        state.emit("pairingLinkUpserted", data);
    }
    Some((StatusCode::FORBIDDEN,Json(json!({"_tag":"EnvironmentConnectApprovalPendingError","code":"connect_approval_pending","traceId":Uuid::new_v4()}))).into_response())
}
pub(super) async fn device(app: App, headers: HeaderMap, input: Value, approve: bool) -> Response {
    let Some(h) = &app.cloud else {
        return invalid();
    };
    let _guard = h.gate.lock().await;
    let Some(link) = h.current() else {
        return bad("No linked environment.");
    };
    access::modify(&app, &headers, |state, _, _| {
        let mut devices = state.devices.clone();
        let (jkt, changed) = if approve {
            let Some(c) = state
                .cloud
                .iter()
                .find(|c| c.approval && input["pairingLinkId"] == c.id.to_string())
            else {
                return Json(json!({"approved":false})).into_response();
            };
            let mut device = json!({"proofKeyThumbprint":c.jkt,"verificationCode":code(&c.jkt),"approvedAt":Utc::now()});
            if let Some(client) = &c.client {
                device["client"] = client.clone()
            }
            devices.insert(c.jkt.clone(), device);
            (c.jkt.clone(), true)
        } else {
            let Ok(key) = field(&input, "proofKeyThumbprint") else {
                return bad("Missing device key.");
            };
            (key.to_string(), devices.remove(key).is_some())
        };
        if devices.len() > 128
            || settings::save(
                &h.dir.join("connect-devices.json"),
                &json!({"id":link.config["linkId"],"devices":devices}),
            )
            .is_err()
        {
            return failed();
        }
        state.devices = devices;
        if approve {
            for i in 0..state.cloud.len() {
                if state.cloud[i].jkt == jkt {
                    state.cloud[i].approval = false;
                    let value = state.cloud[i].describe();
                    state.emit("pairingLinkUpserted", value);
                }
            }
        } else {
            for i in (0..state.cloud.len()).rev() {
                if state.cloud[i].jkt == jkt {
                    state.remove_pending(i)
                }
            }
            for i in (0..state.sessions.len()).rev() {
                if state.connected.get(&state.sessions[i].id) == Some(&jkt) {
                    state.remove_client(i)
                }
            }
        }
        let snapshot = state.snapshot(Uuid::nil());
        state.emit("snapshot", snapshot);
        Json(if approve {
            json!({"approved":changed})
        } else {
            json!({"revoked":changed})
        })
        .into_response()
    })
}
