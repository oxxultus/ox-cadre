//! Account operations use the configured provider identity.
use super::{App, Driver, Provider, Session, required, thread_provider};
use crate::{auth, settings};
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::time::timeout;
use uuid::Uuid;

fn iso(epoch: &Value) -> Option<String> {
    DateTime::from_timestamp(epoch.as_i64().filter(|v| *v > 0 && *v <= 253402300799)?, 0)
        .map(|t| t.to_rfc3339())
}

pub(super) fn snapshot(response: &Value) -> Result<Value> {
    let data = response["rateLimitsByLimitId"]
        .get("codex")
        .unwrap_or(&response["rateLimits"]);
    ensure!(data.is_object(), "Missing rate limits");
    let mut windows = Vec::new();
    if data["limitId"].as_str().is_none_or(|s| s == "codex") {
        let primary = if matches!(data["planType"].as_str(), Some("free" | "go")) {
            43200
        } else {
            300
        };
        for (id, fallback) in [
            ("primary", primary),
            ("secondary", 10080),
            ("individualLimit", 0),
        ] {
            let w = &data[id];
            let mut row = if fallback == 0 {
                let Some(remaining) = w["remainingPercent"].as_f64() else {
                    continue;
                };
                json!({"id":"individual","kind":"monthly","label":"Monthly credit limit","usedPercent":(100.-remaining).clamp(0.,100.)})
            } else {
                let Some(used) = w["usedPercent"].as_f64() else {
                    continue;
                };
                let duration = w["windowDurationMins"]
                    .as_u64()
                    .filter(|v| *v <= u32::MAX as u64)
                    .unwrap_or(fallback);
                let (kind, label) = match duration {
                    43200.. => ("monthly", "Monthly"),
                    10080.. => ("weekly", "Weekly"),
                    _ => ("session", "Session"),
                };
                json!({"id":id,"kind":kind,"label":label,"windowDurationMins":duration,"usedPercent":used.clamp(0.,100.)})
            };
            if let Some(at) = iso(&w["resetsAt"]) {
                row["resetsAt"] = json!(at)
            }
            windows.push(row);
        }
    }
    let mut limits = json!({"windows":windows,"checkedAt":Utc::now()});
    let summary = &response["rateLimitResetCredits"];
    if let Some(count) = summary["availableCount"]
        .as_u64()
        .filter(|v| *v <= u32::MAX as u64)
    {
        let mut credits = json!({"availableCount":count});
        if let Some(first) = summary["credits"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|v| v["status"] == "available")
            .filter_map(|v| iso(&v["expiresAt"]))
            .min()
        {
            credits["nextExpiresAt"] = json!(first);
        }
        limits["resetCredits"] = credits;
    }
    Ok(limits)
}

impl Provider {
    // Keep the final read of a burst, including a turn completed during an earlier probe.
    pub(super) fn schedule_limits(self: &Arc<Self>) {
        if !self.usage_allowed
            || !(self.driver == Driver::Codex
                || matches!(self.local_cli, Some(super::LocalCli::Antigravity)))
        {
            return;
        }
        let Ok(mut pool) = self.lock() else { return };
        if pool.limits_pending {
            return;
        }
        pool.limits_pending = true;
        let soon = tokio::time::Instant::now() + Duration::from_secs(1);
        let at = pool.next_limits_read.map_or(soon, |next| next.max(soon));
        let provider = Arc::downgrade(self);
        tokio::spawn(async move {
            tokio::time::sleep_until(at).await;
            let Some(provider) = provider.upgrade() else {
                return;
            };
            if let Ok(mut pool) = provider.lock() {
                pool.limits_pending = false;
                pool.next_limits_read = Some(tokio::time::Instant::now() + Duration::from_secs(10));
            } else {
                return;
            }
            let _ = provider.refresh_limits().await;
        });
    }

    pub(super) async fn refresh_limits(&self) -> Result<()> {
        if !self.installed() || !self.usage_allowed {
            return Ok(());
        }
        if let Some(cli @ super::LocalCli::Antigravity) = self.local_cli {
            let _probe = timeout(Duration::from_secs(20), self.probe.lock()).await?;
            let _session = self.sessions.try_read()?;
            if self.local_login_current().await? {
                return self.update_agi_limits(cli).await;
            }
            let mut pool = self.lock()?;
            pool.setup.limits = None;
            pool.setup.publish(self);
            return Ok(());
        }
        if self.driver != Driver::Codex {
            return Ok(());
        }
        let _probe = timeout(Duration::from_secs(20), self.probe.lock()).await?;
        let _session = self.sessions.try_read()?;
        let result = timeout(Duration::from_secs(20), async {
            let Session::Codex(mut session) =
                self.connect(&self.directory.join("work"), false).await?
            else {
                unreachable!()
            };
            if session.authenticated().await? != Some(true) {
                return Ok(None);
            }
            snapshot(&session.rate_limits().await?).map(Some)
        })
        .await??;
        let mut pool = self.lock()?;
        pool.setup.limits = result;
        pool.setup.publish(self);
        Ok(())
    }

    async fn reset(&self, credit: Option<&str>) -> Result<Value> {
        ensure!(
            self.driver == Driver::Codex && self.installed() && self.usage_allowed,
            "Unsupported credit"
        );
        let _probe = self.probe.try_lock()?;
        let _session = self.sessions.try_read()?;
        let epoch = self.lock()?.setup.epoch.clone();
        let Session::Codex(mut session) = self.connect(&self.directory.join("work"), false).await?
        else {
            unreachable!()
        };
        ensure!(
            session.authenticated().await? == Some(true),
            "Sign in to Codex first"
        );
        // An interrupted request may have spent a credit. Pin the next attempt across restarts.
        let path = self.directory.join("pending-reset.json");
        let pending = settings::read(&path, Value::Null)?;
        let key = if pending["epoch"] == epoch {
            ensure!(
                pending["credit"] == json!(credit),
                "An unresolved redemption targets another credit"
            );
            Uuid::parse_str(required(&pending, "key")?)?.to_string()
        } else {
            let key = Uuid::new_v4().to_string();
            settings::save(&path, &json!({"epoch":epoch,"credit":credit,"key":key}))?;
            key
        };
        let result = session.consume_reset(&key, credit).await?;
        let outcome = required(&result, "outcome")?;
        ensure!(
            matches!(
                outcome,
                "reset" | "nothingToReset" | "noCredit" | "alreadyRedeemed"
            ),
            "Invalid outcome"
        );
        let mut reply = json!({"outcome":outcome});
        if std::fs::remove_file(path).is_err() {
            reply["warning"] = json!(
                "The local receipt could not be cleared. Refresh the balance before trying again."
            );
        }
        let mut pool = self.lock()?;
        pool.setup.limits = None;
        pool.setup.publish(self);
        Ok(reply)
    }
}

async fn feedback(app: &App, input: &Value) -> Result<Value> {
    let thread = required(input, "threadId")?;
    let reason = input
        .get("reason")
        .map(|_| required(input, "reason"))
        .transpose()?;
    ensure!(
        reason.is_none_or(|s| s.len() <= 16384 && s.trim() == s),
        "Invalid reason"
    );
    let agent = thread_provider(app, thread)?.context("Missing provider")?;
    let _lease = agent.sessions.try_read()?;
    let cached = || -> Result<_> {
        agent
            .lock()?
            .idle
            .get(thread)
            .map(|slot| slot.client.clone())
            .context("Inactive provider session")
    };
    let slot = cached()?;
    let mut guard = slot.try_lock()?;
    ensure!(Arc::ptr_eq(&slot, &cached()?), "Changed session");
    let native:String=app.store.connection()?.query_row(
        "SELECT s.native_id FROM cadre_acp_sessions s JOIN orchestration_v2_projection_threads t USING(thread_id)
         WHERE s.thread_id=?1 AND t.deleted_at IS NULL",[thread],|row|row.get(0))?;
    let Some(Session::Codex(session)) = guard.as_mut().map(|live| &mut live.client) else {
        anyhow::bail!("Codex required")
    };
    ensure!(session.running() && session.id() == native, "Stale session");
    ensure!(session.login_current().await, "Codex login changed");
    let response = match timeout(Duration::from_secs(30), session.upload_feedback(reason)).await {
        Ok(v) => v?,
        Err(error) => {
            *guard = None;
            return Err(error.into());
        }
    };
    Ok(json!({"feedbackId":required(&response,"threadId")?}))
}

pub(crate) async fn call(
    app: &App,
    access: auth::Permissions,
    tag: &str,
    input: &Value,
) -> Result<Value, Value> {
    let deny = |scope: &str| json!({"_tag":"EnvironmentAuthorizationError","requiredScope":scope,"message":"Provider permission required."});
    if tag == "provider.uploadFeedback" {
        if !access.editable {
            return Err(deny("orchestration:operate"));
        }
        return feedback(app,input).await.map_err(|_|json!({"_tag":"ProviderUploadFeedbackError","threadId":input["threadId"],"cause":"An idle Codex session is required to upload feedback."}));
    }
    if !access.providers_manage {
        return Err(deny(auth::PROVIDERS_MANAGE));
    }
    if input.get("sourceId").is_some() {
        return Err(
            json!({"_tag":"UsageLimitSourceError","detail":"This server supports direct Codex accounts only."}),
        );
    }
    let error = || json!({"_tag":"ProviderSetupError","instanceId":input["instanceId"],"operation":"consume-reset-credit","detail":"Could not confirm redemption. Refresh the Codex limits before retrying."});
    let agent = input["instanceId"]
        .as_str()
        .and_then(|id| app.providers.get(id))
        .ok_or_else(error)?;
    let credit = input
        .get("creditId")
        .map(|_| required(input, "creditId"))
        .transpose()
        .map_err(|_| error())?;
    if credit.is_some_and(|v| v.trim() != v || v.len() > 512) {
        return Err(error());
    }
    let result = timeout(Duration::from_secs(20), agent.reset(credit))
        .await
        .map_err(|_| error())?
        .map_err(|_| error())?;
    tokio::spawn(async move {
        let _ = agent.refresh_limits().await;
    });
    Ok(result)
}
