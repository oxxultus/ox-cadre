use super::{Registry, State};
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;
use uuid::Uuid;

#[derive(Default)]
pub(super) struct Viewers {
    reports: Vec<(Uuid, String, Vec<String>)>,
    themes: Vec<(Uuid, Value, Value)>,
}

// Reporters belong to sockets. One authenticated session may have several windows.
pub(crate) struct Viewer<'a> {
    registry: &'a Registry,
    pub(super) id: Uuid,
}
impl Registry {
    pub(crate) fn viewer(&self) -> Viewer<'_> {
        Viewer {
            registry: self,
            id: Uuid::new_v4(),
        }
    }
}
impl Viewer<'_> {
    pub(crate) fn interrupt(&self, id: &Value) {
        let mut state = self
            .registry
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        state
            .viewers
            .themes
            .retain(|(key, request, _)| key != &self.id || request != id);
    }
}
impl Drop for Viewer<'_> {
    fn drop(&mut self) {
        let mut state = self
            .registry
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        state.viewers.reports.retain(|(key, _, _)| key != &self.id);
        state.viewers.themes.retain(|(key, _, _)| key != &self.id);
    }
}

pub(super) fn profile_id(value: &Value) -> Option<&str> {
    value.as_str().filter(|id| {
        !id.is_empty()
            && id.trim() == *id
            && !id.contains(char::is_control)
            && id.encode_utf16().count() <= 64
    })
}

fn valid_theme(input: &Value) -> bool {
    static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^--[a-z0-9-]{1,40}$").unwrap());
    static COLOR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i-u)^(?:#[0-9a-f]{3,8}|[a-z]+|(?:rgba?|hsla?|oklch|oklab|lch|lab|hwb|color)\([a-z0-9.,%+ /-]+\))$").unwrap()
    });
    let theme = &input["theme"];
    matches!(theme["appearance"].as_str(), Some("light" | "dark"))
        && theme["colors"].as_object().is_some_and(|colors| {
            colors.len() <= 48
                && colors.iter().all(|(k, v)| {
                    NAME.is_match(k)
                        && v.as_str()
                            .is_some_and(|color| color.len() <= 96 && COLOR.is_match(color))
                })
        })
}

impl State {
    pub(super) fn watch_theme(&mut self, viewer: &Viewer, request: &Value, input: &Value) -> bool {
        if !valid_theme(input) {
            return false;
        }
        self.viewers.themes.push((viewer.id,request.clone(),serde_json::json!({"threadId":input["threadId"],"theme":{"appearance":input["theme"]["appearance"],"colors":input["theme"]["colors"]}})));
        true
    }

    pub(super) fn report_profiles(&mut self, viewer: &Viewer, input: Value) -> bool {
        if profile_id(&input["defaultProfileId"]).is_none()
            || input
                .get("recordingFrameRate")
                .is_some_and(|v| !matches!(v.as_u64(), Some(30 | 60)))
            || !input["profiles"].as_array().is_some_and(|v| {
                v.len() <= 24
                    && v.iter().all(|item| {
                        profile_id(&item["id"]).is_some()
                            && item["name"].as_str().is_some_and(|n| {
                                !n.is_empty() && n.trim() == n && n.encode_utf16().count() <= 48
                            })
                            && matches!(item["kind"].as_str(), Some("persistent" | "incognito"))
                    })
            })
        {
            return false;
        }
        let profiles = input["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| profile_id(&v["id"]).map(str::to_owned))
            .collect();
        self.viewers.reports.retain(|(id, _, _)| *id != viewer.id);
        self.viewers.reports.push((
            viewer.id,
            input["defaultProfileId"].as_str().unwrap().to_owned(),
            profiles,
        ));
        true
    }

    pub(super) fn default_profile(&self, viewer: &Viewer) -> Option<&str> {
        let reports = &self.viewers.reports;
        let (_, wanted, _) = reports
            .iter()
            .find(|(id, _, _)| *id == viewer.id)
            .or_else(|| reports.last())?;
        if matches!(wanted.as_str(), "default" | "incognito")
            || reports.iter().any(|(_, _, ids)| ids.contains(wanted))
        {
            Some(wanted)
        } else {
            Some("default")
        }
    }
}
