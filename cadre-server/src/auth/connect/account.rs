use super::*;

#[derive(Clone, Copy, clap::ValueEnum)]
pub(crate) enum Mode {
    Managed,
    PublishOnly,
}

pub(crate) fn relay_url() -> Result<String> {
    secure(
        &std::env::var("CADRE_RELAY_URL")
            .context("Set CADRE_RELAY_URL to your trusted HTTPS relay")?,
    )
}

impl Host {
    pub async fn enroll(&self, app: &App, mode: Mode) -> Result<()> {
        let managed = matches!(mode, Mode::Managed);
        let relay = relay_url()?;
        if let Some(current) = self.current() {
            ensure!(
                current.url() == relay
                    && current.managed() == managed
                    && current.config["cli"] == true,
                "Unlink the existing environment before changing Connect mode or relay"
            );
            return Ok(());
        }
        ensure!(
            self.revoked.lock().unwrap().is_null(),
            "Unlink the revoked account before connecting again"
        );
        let token = crate::connect::account(&self.dir).await?;
        let mut body = json!({"notificationsEnabled":true,"liveActivitiesEnabled":true,"managedTunnelsEnabled":managed});
        let send = |path: &str, body: &Value| {
            self.http
                .post(format!("{relay}/v1/client/{path}"))
                .bearer_auth(&token)
                .json(body)
        };
        let challenge = net::json(send("environment-link-challenges", &body), 64 * 1024).await?;
        let kind = if managed {
            "cloudflare_tunnel"
        } else {
            "manual"
        };
        let endpoint = json!({"httpBaseUrl":format!("http://127.0.0.1:{}",self.port),
            "wsBaseUrl":format!("ws://127.0.0.1:{}",self.port),"providerKind":kind});
        let request =
            json!({"relayIssuer":relay,"challenge":challenge["challenge"],"endpoint":endpoint});
        body["proof"] = json!(self.proof(&app.environment(), &request)?);
        let mut reply = net::json(
            send("environment-links", &body).timeout(std::time::Duration::from_secs(120)),
            256 * 1024,
        )
        .await?;
        ensure!(
            reply["ok"] == true
                && reply["environmentId"] == self.env
                && reply["endpoint"]["providerKind"] == kind
                && reply["endpointRuntime"].is_object() == managed,
            "Relay did not confirm the requested environment"
        );
        reply["relayUrl"] = json!(relay);
        let new = prepare(&reply, true)?;
        self.replace(app, Some(new), Value::Null)
    }

    pub async fn release(&self) -> Result<()> {
        let Some(link) = self.current() else {
            return Ok(());
        };
        link.tunnel.stop();
        if link.managed() && link.config["cli"] == true {
            crate::connect::disconnect(&self.dir, &self.http, link.url(), &self.env, true).await?;
        }
        Ok(())
    }

    pub(super) fn reject(&self, app: &App, link: &Link) -> Result<()> {
        if self.matches(link) {
            let revoked = json!({"cloudUserId":link.user(),"relayUrl":link.url(),"relayIssuer":link.issuer()});
            self.replace(app, None, revoked)?;
        }
        Ok(())
    }
}
