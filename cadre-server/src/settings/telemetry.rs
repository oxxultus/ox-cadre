use super::{Settings, generators};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use url::Url;

pub(super) fn rank(v: &Value) -> Option<usize> {
    ["off", "minimal", "full"]
        .iter()
        .position(|tier| v == *tier)
}

pub(super) fn status(settings: &Value) -> Value {
    let configured = &settings["telemetryTier"];
    let read = |key: &str| {
        std::env::var(key)
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
    };
    let yes = |s: &str| matches!(s, "1" | "yes" | "true" | "y" | "on");
    let lock = |tier: &str, var: &str| json!({"configuredTier":configured,"effectiveTier":tier,"lockedBy":"environment","lockDetail":var});
    if yes(&read("DO_NOT_TRACK")) {
        return lock("off", "DO_NOT_TRACK");
    }
    let enabled = read("T3CODE_TELEMETRY_ENABLED");
    if matches!(enabled.as_str(), "false" | "no" | "off" | "0" | "n") {
        return lock("off", "T3CODE_TELEMETRY_ENABLED");
    }
    let tier = read("T3CODE_TELEMETRY_TIER");
    if !tier.is_empty() {
        return lock(
            if rank(&json!(tier)).is_some() {
                &tier
            } else {
                "off"
            },
            "T3CODE_TELEMETRY_TIER",
        );
    }
    if yes(&enabled) {
        return lock(
            if configured == "full" {
                "full"
            } else {
                "minimal"
            },
            "T3CODE_TELEMETRY_ENABLED",
        );
    }
    if [
        "CI",
        "GITHUB_ACTIONS",
        "GITLAB_CI",
        "CIRCLECI",
        "TRAVIS",
        "BUILDKITE",
        "JENKINS_URL",
        "TEAMCITY_VERSION",
        "TF_BUILD",
        "BITBUCKET_BUILD_NUMBER",
        "CODEBUILD_BUILD_ID",
        "DRONE",
        "APPVEYOR",
    ]
    .iter()
    .any(|k| !matches!(read(k).as_str(), "" | "false" | "0"))
    {
        return lock("off", "CI");
    }
    json!({"configuredTier":configured,"effectiveTier":configured})
}

pub(super) fn failed() -> Value {
    json!({"_tag":"ServerSettingsError","settingsPath":"settings.json","operation":"normalize"})
}

impl Settings {
    pub(crate) fn client_reports(&self) -> bool {
        self.state
            .lock()
            .is_ok_and(|s| status(&s.preferences)["effectiveTier"] == "full")
    }
    pub(super) fn set_telemetry(&self, input: &Value) -> Result<Value, Value> {
        let mut state = self.state.lock().map_err(|_| failed())?;
        let current = status(&state.preferences);
        if current["lockedBy"].is_string() {
            return Err(
                json!({"_tag":"TelemetryLockedError","lockedBy":"environment","lockDetail":current["lockDetail"],"effectiveTier":current["effectiveTier"]}),
            );
        }
        let tier = rank(&input["tier"]).ok_or_else(failed)?;
        let stamp = match input.get("updatedAt") {
            None => Utc::now(),
            Some(v) => v
                .as_str()
                .and_then(|s| s.parse::<DateTime<Utc>>().ok())
                .ok_or_else(failed)?,
        };
        let mut next = state.preferences.clone();
        if let Some(source) = input.get("source") {
            if source != "fleet_sync" {
                return Err(failed());
            }
            let previous = next["telemetryTierUpdatedAt"]
                .as_str()
                .and_then(|s| s.parse::<DateTime<Utc>>().ok());
            if tier >= rank(&next["telemetryTier"]).unwrap_or_default()
                || previous.is_some_and(|date| date > stamp)
            {
                return Ok(status(&next));
            }
        }
        next["telemetryTier"] = input["tier"].clone();
        next["telemetryTierUpdatedAt"] = json!(stamp);
        generators::save_preferences(&self.dir, &next).map_err(|_| failed())?;
        state.preferences = next;
        let reply = status(&state.preferences);
        let _=self.events.send(std::sync::Arc::new(json!({"version":1,"type":"settingsUpdated",
            "payload":{"settings":self.public(&state),"telemetry":reply,"relayTracingAllowed":false}})));
        Ok(reply)
    }
}

pub(super) async fn check(input: &Value) -> Value {
    let unreachable = || json!({"_tag":"Unreachable","timedOut":false});
    let Some(url) = input["url"]
        .as_str()
        .filter(|s| s.len() <= 4096)
        .and_then(|s| Url::parse(s).ok())
    else {
        return unreachable();
    };
    if !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || !(url.scheme() == "https"
            || url.scheme() == "http"
                && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")))
    {
        return unreachable();
    }
    let payload = match input["signal"].as_str() {
        Some("traces") => json!({"resourceSpans":[]}),
        Some("metrics") => json!({"resourceMetrics":[]}),
        Some("logs") => json!({"resourceLogs":[]}),
        _ => return unreachable(),
    };
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
    else {
        return unreachable();
    };
    let start = Instant::now();
    match client.post(url).json(&payload).send().await {
        Err(e) => json!({"_tag":"Unreachable","timedOut":e.is_timeout()}),
        Ok(r) if !r.status().is_success() => {
            json!({"_tag":"Rejected","status":r.status().as_u16()})
        }
        Ok(_) => json!({"_tag":"Accepted","latencyMs":start.elapsed().as_millis()}),
    }
}
