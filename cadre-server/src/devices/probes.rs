use super::*;
use crate::settings::generators;
use std::process::Stdio;
use tokio::{io::AsyncReadExt, process::Command, time::timeout};

fn valid_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 8192
        && value.is_ascii()
        && !value.chars().any(|c| c.is_control() || c.is_whitespace())
}
async fn secret(app: &App, value: &Value, manage: bool) -> Result<String, Value> {
    if !manage && value.is_object() {
        return Err(generators::denied());
    }
    let token = timeout(Duration::from_secs(30), generators::resolve(app, value))
        .await
        .ok()
        .and_then(Result::ok);
    token.filter(|t| valid_token(t)).ok_or(Value::Null)
}
fn provided(v: &Value) -> bool {
    !v.is_null() && v != "" && v != "••••••"
}
fn fail(kind: &str, message: &str) -> Value {
    json!({"_tag":kind,"reason":message})
}
fn expo(reason: &str) -> Value {
    fail("DeviceEasAccountError", reason)
}
fn simlock(reason: &str) -> Value {
    fail("DeviceSimlockIdentityError", reason)
}

impl Devices {
    async fn eas(&self, app: &App, input: &Value, manage: bool) -> Result<Value, Value> {
        let saved = app
            .settings
            .device_host("easDeviceHosts", input["hostId"].as_str())
            .unwrap_or_default();
        let mut req = self
            .client
            .post("https://api.expo.dev/graphql")
            .timeout(Duration::from_secs(15));
        let source = if let Some(v) = [&input["accessToken"], &saved["accessToken"]]
            .into_iter()
            .find(|v| provided(v))
        {
            let key = secret(app, v, manage).await.map_err(|e| {
                if e.is_null() {
                    expo("Cannot read this Expo credential.")
                } else {
                    e
                }
            })?;
            req = req.bearer_auth(key);
            "settings"
        } else if let Ok(key) = std::env::var("EXPO_TOKEN")
            && valid_token(key.trim())
        {
            req = req.bearer_auth(key.trim());
            "env"
        } else {
            let state = self
                .expo_state
                .as_ref()
                .and_then(|p| settings::read(p, Value::Null).ok())
                .unwrap_or_default();
            let session = state["auth"]["sessionSecret"]
                .as_str()
                .filter(|s| valid_token(s))
                .ok_or_else(|| expo("Enter an Expo access token or configure EXPO_TOKEN."))?;
            req = req.header("expo-session", session);
            "eas-login"
        };
        let query = "query T3ExpoViewer { meActor { __typename ... on UserActor { username } ... on Robot { firstName } accounts { appsPaginated(first:100) { edges { node { id fullName } } } } } }";
        let reply = net::json(req.json(&json!({"query":query})), 2 * 1024 * 1024)
            .await
            .map_err(|_| expo("Cannot reach Expo or the credential was rejected."))?;
        expo_viewer(&reply, source)
    }
    async fn simlock(&self, app: &App, input: &Value, manage: bool) -> Result<Value, Value> {
        let saved = app
            .settings
            .device_host("simlockDeviceHosts", input["hostId"].as_str())
            .unwrap_or_default();
        let machine = std::env::var("AGENT_DEVICE_DAEMON_BASE_URL")
            .ok()
            .and_then(|v| {
                net::origin(
                    v.trim()
                        .trim_end_matches('/')
                        .strip_suffix("/v1/agent-device")?,
                )
                .ok()
            });
        let origin = input["gatewayUrl"]
            .as_str()
            .filter(|v| !v.is_empty())
            .or(machine.as_deref())
            .or_else(|| saved["gatewayUrl"].as_str())
            .and_then(|v| net::origin(v).ok())
            .ok_or_else(|| simlock("Use an HTTPS or loopback gateway URL."))?;
        let missing = || simlock("Enter an agent token for this gateway.");
        let (source, key) = if provided(&input["agentToken"]) {
            ("entered", secret(app, &input["agentToken"], manage).await)
        } else if saved["gatewayUrl"] == origin && provided(&saved["agentToken"]) {
            ("settings", secret(app, &saved["agentToken"], manage).await)
        } else if machine.as_ref() == Some(&origin) {
            (
                "env",
                std::env::var("AGENT_DEVICE_DAEMON_AUTH_TOKEN")
                    .ok()
                    .filter(|v| valid_token(v))
                    .ok_or(Value::Null),
            )
        } else {
            return Err(missing());
        };
        let key = key.map_err(|e| if e.is_null() { missing() } else { e })?;
        let identity = net::json(
            self.client
                .get(format!("{origin}/v1/identity"))
                .bearer_auth(key)
                .timeout(Duration::from_secs(10)),
            65536,
        )
        .await
        .map_err(|_| simlock("Cannot reach this gateway or the token was rejected."))?;
        if identity["role"] != "agent" || !identity["name"].is_string() {
            return Err(simlock("This gateway requires an agent token."));
        }
        Ok(json!({"gatewayUrl":origin,"signedInAs":identity["name"],"tokenSource":source}))
    }
    async fn ssh(&self, input: &Value) -> Result<Value> {
        let id = required(input, "id")?;
        let label = required(input, "label")?;
        let target = required(input, "target")?;
        ensure!(
            id != "local"
                && !target.starts_with('-')
                && target.len() <= 256
                && target
                    .bytes()
                    .all(|v| v.is_ascii_alphanumeric() || b"@._-:[]".contains(&v)),
            "Invalid SSH host"
        );
        if matches!(target, "localhost" | "127.0.0.1" | "::1" | "[::1]")
            && input.get("port").is_none()
        {
            return Ok(self.snapshot(&*self.state.lock().await)["hosts"][0].clone());
        }
        let mut cmd = Command::new(self.ssh.as_ref().context("SSH probes disabled")?);
        cmd.args([
            "-T",
            "-oBatchMode=yes",
            "-oConnectTimeout=8",
            "-oStrictHostKeyChecking=yes",
            "-oClearAllForwardings=yes",
            "-oForwardAgent=no",
            "-oForwardX11=no",
            "-oPermitLocalCommand=no",
            "-oControlMaster=no",
            "-oControlPath=none",
        ]);
        if let Some(path) = input.get("identityFile") {
            let path = Path::new(path.as_str().context("Missing identity path")?);
            ensure!(
                path.is_absolute() && path.is_file(),
                "Invalid identity path"
            );
            cmd.arg("-i").arg(path);
        }
        if let Some(port) = input.get("port") {
            let port = port
                .as_u64()
                .filter(|v| (1..=65535).contains(v))
                .context("Invalid port")?;
            cmd.arg("-p").arg(port.to_string());
        }
        let script = r#"printf 'cadre-device\n'; for tool in xcrun adb expo-device-hub agent-device; do if command -v "$tool" >/dev/null 2>&1; then printf '%s\n' "$tool"; fi; done"#;
        let mut child = cmd
            .args(["--", target, script])
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut bytes = Vec::new();
        child
            .stdout
            .take()
            .context("No SSH output")?
            .take(16385)
            .read_to_end(&mut bytes)
            .await?;
        ensure!(
            bytes.len() <= 16384 && child.wait().await?.success(),
            "SSH failed"
        );
        let output = std::str::from_utf8(&bytes)?;
        let mut tools = output.lines().skip_while(|s| *s != "cadre-device");
        ensure!(tools.next().is_some(), "Missing probe result");
        let tools = tools.collect::<Vec<_>>();
        Ok(
            json!({"kind":"ssh","id":id,"label":label,"hubInstalled":tools.contains(&"expo-device-hub"),"agentDeviceInstalled":tools.contains(&"agent-device"),
            "platforms":[{"platform":"ios","available":tools.contains(&"xcrun")},{"platform":"android","available":tools.contains(&"adb")}]}),
        )
    }
    pub(super) async fn probe(
        &self,
        app: &App,
        tag: &str,
        input: &Value,
        manage: bool,
    ) -> Result<Value, Value> {
        match tag{
            "device.easAccount"=>self.eas(app,input,manage).await,
            "device.simlockIdentity"=>self.simlock(app,input,manage).await,
            _=>timeout(Duration::from_secs(15),self.ssh(input)).await.ok().and_then(Result::ok).ok_or_else(||json!({"_tag":"DeviceHostUnavailableError","hostId":input["id"],"hostLabel":input["label"],"reason":"Check the host, trusted host key and --device-ssh configuration."}))
        }
    }
}
fn expo_viewer(reply: &Value, source: &str) -> Result<Value, Value> {
    let actor = &reply["data"]["meActor"];
    let invalid = || expo("Expo did not return a signed-in account.");
    if !reply["errors"].is_null() {
        return Err(invalid());
    }
    let name = ["username", "firstName", "__typename"]
        .into_iter()
        .find_map(|k| actor[k].as_str())
        .ok_or_else(invalid)?;
    let mut apps = Vec::new();
    for account in actor["accounts"].as_array().ok_or_else(invalid)? {
        for edge in account["appsPaginated"]["edges"]
            .as_array()
            .ok_or_else(invalid)?
        {
            let app = &edge["node"];
            apps.push(json!({"id":app["id"].as_str().ok_or_else(invalid)?,"fullName":app["fullName"].as_str().ok_or_else(invalid)?}));
        }
    }
    Ok(json!({"signedInAs":name,"credentialSource":source,"apps":apps}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exposes_only_expo_identity_and_apps() {
        let mut response = json!({"data":{"meActor":{"username":"cadre","accounts":[{"appsPaginated":{"edges":[{"node":{"id":"a","fullName":"@cadre/a","private":"hidden"}}]}},{"appsPaginated":{"edges":[]}}]}}});
        assert_eq!(
            expo_viewer(&response, "settings").unwrap(),
            json!({"signedInAs":"cadre","credentialSource":"settings","apps":[{"id":"a","fullName":"@cadre/a"}]})
        );
        response["errors"] = json!([{"message":"hidden"}]);
        assert!(expo_viewer(&response, "settings").is_err());
    }
}
