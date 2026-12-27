use super::*;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Flow {
    pub project_id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<access::Access>,
    #[serde(default)]
    pub trigger: Trigger,
    pub steps: Vec<Node>,
}
#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub(super) enum Trigger {
    #[default]
    Manual,
    Interval {
        minutes: u32,
    },
    Webhook,
    Issues,
    PullRequest,
}
impl Trigger {
    pub fn is_hook(&self) -> bool {
        matches!(self, Self::Webhook | Self::Issues | Self::PullRequest)
    }
    pub fn due(&self) -> Option<i64> {
        if let Self::Interval { minutes } = self {
            Some(Utc::now().timestamp_millis() + i64::from(*minutes) * 60000)
        } else {
            None
        }
    }
    pub fn descriptions(&self) -> Vec<String> {
        vec![match self {
            Self::Manual => return vec![],
            Self::Interval { minutes } => format!("every {minutes}m"),
            Self::Issues => "GitHub issues".into(),
            Self::PullRequest => "GitHub pull_request".into(),
            Self::Webhook => "webhook".into(),
        }]
    }
}
#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Node {
    pub id: String,
    pub name: String,
    pub kind: String,
    #[serde(default)]
    pub after: Vec<String>,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub model_selection: Option<Value>,
    #[serde(default)]
    pub choices: Vec<String>,
    #[serde(default)]
    pub seconds: u32,
    #[serde(default)]
    pub retries: u32,
    #[serde(default)]
    pub when: Option<Condition>,
}
#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub(super) struct Condition {
    pub step: String,
    pub equals: String,
}
pub(super) fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 96
        && s.chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && !s.starts_with('.')
}
fn check_text(s: &str, limit: usize) -> bool {
    !s.trim().is_empty() && s.len() <= limit && !s.contains('\0')
}
impl Flow {
    pub fn validate(&self, conversation: bool) -> Result<()> {
        ensure!(
            (1..=32).contains(&self.steps.len())
                && check_text(&self.title, 200)
                && (conversation && self.project_id.is_empty()
                    || check_text(&self.project_id, 160)),
            "Provide a title, project and 1–32 steps"
        );
        if let Trigger::Interval { minutes } = self.trigger {
            ensure!((1..=525600).contains(&minutes), "Invalid interval")
        }
        let mut ids = HashSet::new();
        let mut names = HashSet::new();
        for n in &self.steps {
            ensure!(
                valid_id(&n.id)
                    && ids.insert(&n.id)
                    && check_text(&n.name, 128)
                    && names.insert(n.name.trim())
                    && n.name.trim() == n.name,
                "Step names and IDs must be unique"
            );
            ensure!(
                n.after.len() <= 32
                    && n.after.iter().collect::<HashSet<_>>().len() == n.after.len()
                    && n.retries <= 3
                    && n.prompt.len() <= 16384,
                "Invalid dependencies, prompt or retries"
            );
            match n.kind.as_str() {
                "ask" => ensure!(
                    check_text(&n.prompt, 4096)
                        && (2..=8).contains(&n.choices.len())
                        && n.choices
                            .iter()
                            .all(|s| check_text(s, 128) && s.trim() == s)
                        && n.choices.iter().collect::<HashSet<_>>().len() == n.choices.len(),
                    "Provide a question and 2–8 different choices"
                ),
                "agent" => {
                    ensure!(
                        (conversation && n.prompt.is_empty()) || check_text(&n.prompt, 16384),
                        "Agent instructions required"
                    );
                    let m = n.model_selection.as_ref().context("Choose a model")?;
                    required(m, "model")?;
                    required(m, "instanceId")?;
                    crate::command::model_options(m)?;
                }
                "sleep" => ensure!((1..=2592000).contains(&n.seconds), "Invalid wait duration"),
                "step" => ensure!(check_text(&n.prompt, 16384), "Provide a result template"),
                _ => bail!("Unsupported step type"),
            }
        }
        let all: HashMap<_, _> = self.steps.iter().map(|s| (&s.id, s)).collect();
        for n in &self.steps {
            if let Some(w) = &n.when {
                ensure!(
                    n.after.contains(&w.step)
                        && all
                            .get(&w.step)
                            .is_some_and(|p| p.kind == "ask" && p.choices.contains(&w.equals)),
                    "Condition must use a choice of a connected question"
                );
            }
        }
        let mut done = HashSet::new();
        while done.len() < self.steps.len() {
            let before = done.len();
            for n in &self.steps {
                if n.after.iter().all(|p| done.contains(p)) {
                    done.insert(n.id.clone());
                }
            }
            ensure!(done.len() > before, "Unknown step or circular connection");
        }
        Ok(())
    }
    pub fn target(&self, db: &Connection) -> Result<()> {
        crate::scheduled::validate_target(db, &json!({"projectId":self.project_id}))
    }
}

pub(super) fn revision(db: &Connection) -> Result<i64> {
    Ok(db.query_row(
        "SELECT version FROM cadre_flow_revision WHERE id=1",
        [],
        |r| r.get(0),
    )?)
}
pub(super) fn files(db: &Connection, source: bool) -> Result<Value> {
    let mut st =
        db.prepare("SELECT name,source,version FROM cadre_flow_definitions ORDER BY version DESC")?;
    let mut rows = st.query([])?;
    let mut list = vec![];
    while let Some(r) = rows.next()? {
        let name: String = r.get(0)?;
        let text: String = r.get(1)?;
        let version: i64 = r.get(2)?;
        let d: Flow = serde_json::from_str(&text)?;
        list.push(if source {json!({"name":name,"source":text,"workflows":[format!("{name}@{version}")],"problems":[]})}
 else {json!({"name":name,"version":version,"triggers":d.trigger.descriptions(),"title":d.title,"projectId":d.project_id})});
    }
    if !source {
        return Ok(json!(list));
    }
    Ok(
        json!({"directory":"Cadre","single":false,"files":list,"miniApps":access::list(db)?,"problems":[],"problem":null,"revision":revision(db)?}),
    )
}
pub(super) fn change(db: &Connection, input: &Value, delete: bool) -> Result<Vec<Value>> {
    let mut interrupted = vec![];
    let name = required(input, "name")?;
    ensure!(valid_id(name), "Invalid workflow ID");
    let tx = db.unchecked_transaction()?;
    let version = revision(&tx)? + 1;
    if let Some(expected) = input.get("expectedVersion") {
        let prior: Option<i64> = tx
            .query_row(
                "SELECT version FROM cadre_flow_definitions WHERE name=?1",
                [name],
                |r| r.get(0),
            )
            .optional()?;
        ensure!(
            prior == expected.as_i64() && prior.is_some(),
            "Agent changed. Reopen settings."
        );
    }
    if input.get("removeMemberId").is_some() {
        ensure!(
            !delete
                && input["expectedVersion"].is_i64()
                && input["source"] == ""
                && input.get("miniApp").is_none(),
            "Confirm the current group membership"
        );
        members::remove_one(
            &tx,
            name,
            required(input, "removeMemberId")?,
            version,
            &mut interrupted,
        )?;
    } else if let Some(app) = input.get("miniApp") {
        ensure!(!delete && name == "cadre-mini-app", "Invalid mini app");
        access::save_app(&tx, app, version)?;
    } else if delete {
        ensure!(
            conversation::kind(name) != Some(true),
            "Confirm group history deletion"
        );
        ensure!(
            tx.execute("DELETE FROM cadre_flow_definitions WHERE name=?1", [name])? == 1,
            "Workflow not found"
        );
        if conversation::kind(name) == Some(false) {
            members::remove_missing(&tx, version, &mut interrupted)?;
        }
    } else {
        let source = input["source"].as_str().context("Missing definition")?;
        ensure!(source.len() <= 65536, "Definition exceeds 64 KiB");
        let d: Flow = serde_json::from_str(source)?;
        d.validate(conversation::kind(name).is_some())?;
        if let Some(access) = &d.access {
            ensure!(
                conversation::kind(name) == Some(false),
                "Only agent profiles can have access settings"
            );
            access.validate(&tx)?;
        } else if !d.project_id.is_empty() || conversation::kind(name).is_none() {
            d.target(&tx)?;
        }
        if conversation::kind(name) == Some(true) {
            ensure!(d.steps.len() >= 2, "Choose at least two agents");
            let busy: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM cadre_flow_runs WHERE name=?1 AND status IN ('running','waiting','paused'))", [name], |r|r.get(0))?;
            ensure!(!busy, "Wait for the current conversation to finish");
            access::bind(&tx, name, &mut d.clone(), &Value::Null, true)?;
        }
        if let Some(room) = conversation::kind(name) {
            conversation::validate(&d, room)?;
            conversation::check_name(&tx, name, &d.title)?;
            ensure!(
                room || d.title == d.steps[0].name,
                "Use the agent name for its profile"
            );
        }
        let total:i64=tx.query_row("SELECT COALESCE(sum(length(CAST(source AS BLOB))),0) FROM cadre_flow_definitions WHERE name!=?1",[name],|r|r.get(0))?;
        ensure!(
            total + source.len() as i64 <= 1024 * 1024,
            "Workflow library is full"
        );
        let hook = d
            .trigger
            .is_hook()
            .then(|| format!("wf-{}", Uuid::new_v4().simple()));
        let secret = hook.as_ref().map(|_| Uuid::new_v4().simple().to_string());
        tx.execute("INSERT INTO cadre_flow_definitions(name,source,version,due,hook,token) VALUES(?1,?2,?3,?4,?5,?6)
 ON CONFLICT(name) DO UPDATE SET source=excluded.source,version=excluded.version,due=excluded.due,
 hook=CASE WHEN excluded.hook IS NOT NULL THEN COALESCE(hook,excluded.hook) END,
 token=CASE WHEN excluded.token IS NOT NULL THEN COALESCE(token,excluded.token) END",params![name,source,version,d.trigger.due(),hook,secret])?;
    }
    tx.execute("UPDATE cadre_flow_revision SET version=?1", [version])?;
    tx.commit()?;
    Ok(interrupted)
}
pub(super) fn hook_path(db: &Connection, input: &Value) -> Result<Value> {
    let name = required(input, "name")?;
    if input["rotate"] == true {
        db.execute(
            "UPDATE cadre_flow_definitions SET token=?1 WHERE name=?2 AND hook IS NOT NULL",
            params![Uuid::new_v4().simple().to_string(), name],
        )?;
    }
    let path:String=db.query_row("SELECT '/api/hooks/' || hook || '/' || token FROM cadre_flow_definitions WHERE name=?1 AND hook IS NOT NULL",[name],|r|r.get(0)).context("Not a webhook")?;
    Ok(json!({"path":path}))
}
