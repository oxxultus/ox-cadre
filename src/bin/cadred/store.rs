use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::HashSet, path::Path};
pub fn id() -> String {
    uuid::Uuid::new_v4().to_string()
}
pub fn key(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars()
            .all(|c| c.is_alphanumeric() || c == '-' || c == '_')
}
#[derive(Clone, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct Profile {
    pub name: String,
    pub provider: String,
    pub model: String,
    pub instructions: String,
    pub skills: Vec<String>,
    pub servers: Vec<String>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Server {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub path: String,
    pub base: Profile,
    pub agents: Vec<Profile>,
    pub servers: Vec<Server>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Workspace {
    pub id: String,
    pub name: String,
    pub projects: Vec<String>,
    pub panes: Vec<String>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Skill {
    pub id: String,
    pub repo: String,
    pub sha: String,
    pub path: String,
    pub name: String,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Config {
    pub rev: u64,
    pub projects: Vec<Project>,
    pub workspaces: Vec<Workspace>,
    pub skills: Vec<Skill>,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            rev: 0,
            projects: vec![],
            skills: vec![],
            workspaces: vec![Workspace {
                id: id(),
                name: "내 작업공간".into(),
                projects: vec![],
                panes: vec![],
            }],
        }
    }
}
pub fn unique(items: &[String]) -> bool {
    items.iter().collect::<HashSet<_>>().len() == items.len()
}
impl Config {
    pub fn project(&self, pid: &str) -> Result<&Project> {
        self.projects
            .iter()
            .find(|p| p.id == pid)
            .context("프로젝트를 찾을 수 없습니다.")
    }
    pub fn add(&mut self, path: &str, workspace: &str) -> Result<String> {
        let dir = Path::new(path).canonicalize()?;
        ensure!(dir.is_dir(), "폴더를 선택하세요.");
        let path = dir.to_str().context("UTF-8 경로가 필요합니다.")?.to_owned();
        let pid = if let Some(p) = self.projects.iter().find(|p| p.path == path) {
            p.id.clone()
        } else {
            let pid = id();
            let name = dir
                .file_name()
                .context("루트 폴더는 선택할 수 없습니다.")?
                .to_string_lossy()
                .into_owned();
            self.projects.push(Project {
                id: pid.clone(),
                name,
                path,
                base: Profile {
                    provider: "codex".into(),
                    ..Default::default()
                },
                agents: vec![],
                servers: vec![],
            });
            pid
        };
        let w = self
            .workspaces
            .iter_mut()
            .find(|w| w.id == workspace)
            .context("잘못된 작업공간입니다.")?;
        if !w.projects.contains(&pid) {
            w.projects.push(pid.clone())
        }
        if !w.panes.contains(&pid) {
            if w.panes.len() >= 4 {
                w.panes.pop();
            }
            w.panes.push(pid.clone())
        }
        Ok(pid)
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(!self.workspaces.is_empty(), "작업공간이 필요합니다.");
        let mut ids = HashSet::new();
        for w in &self.workspaces {
            ensure!(
                ids.insert(&w.id)
                    && !w.name.trim().is_empty()
                    && unique(&w.projects)
                    && unique(&w.panes)
                    && w.panes.len() <= 4
                    && w.panes.iter().all(|id| w.projects.contains(id)),
                "작업공간 구성을 확인하세요."
            );
            for p in &w.projects {
                self.project(p)?;
            }
        }
        for p in &self.projects {
            let mut names = HashSet::new();
            for s in &p.servers {
                ensure!(
                    key(&s.name)
                        && s.name.is_ascii()
                        && names.insert(&s.name)
                        && s.command.starts_with('/'),
                    "MCP 이름은 영문·숫자·-·_로 구분하고 실행 파일의 절대 경로를 입력하세요."
                );
            }
            let mut agents = HashSet::new();
            for a in &p.agents {
                ensure!(
                    key(&a.name) && agents.insert(a.name.to_lowercase()),
                    "에이전트 이름을 중복 없이 입력하세요. 공백은 사용할 수 없습니다."
                )
            }
            for a in p.agents.iter().chain([&p.base]) {
                ensure!(
                    matches!(a.provider.as_str(), "claude" | "codex" | "gemini"),
                    "지원하지 않는 제공자입니다."
                );
                ensure!(
                    a.model.is_empty()
                        || (!a.model.starts_with('-')
                            && a.model.len() <= 160
                            && !a.model.contains(char::is_whitespace)),
                    "모델 ID를 확인하세요."
                );
                ensure!(
                    a.servers.iter().all(|s| names.contains(s))
                        && a.skills
                            .iter()
                            .all(|id| self.skills.iter().any(|s| s.id == *id)),
                    "등록된 도구만 선택할 수 있습니다."
                );
            }
        }
        Ok(())
    }
}
#[derive(Serialize, Deserialize, Clone)]
pub struct Answer {
    pub name: String,
    pub provider: String,
    pub model: String,
    pub task: String,
    pub status: String,
    pub text: String,
}
#[derive(Serialize, Deserialize, Clone)]
pub struct Turn {
    pub prompt: String,
    pub provider: String,
    pub model: String,
    pub status: String,
    pub answers: Vec<Answer>,
    pub summary: String,
}
#[derive(Serialize, Deserialize, Clone)]
pub struct Chat {
    pub id: String,
    pub project: String,
    pub turns: Vec<Turn>,
}
pub struct Store {
    db: Connection,
    pub config: Config,
}
impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path)?;
        db.execute_batch("PRAGMA journal_mode=WAL;
        CREATE TABLE IF NOT EXISTS config(id INTEGER PRIMARY KEY,data TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS skills(id TEXT PRIMARY KEY, body TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS chats(id TEXT PRIMARY KEY, project TEXT NOT NULL, title TEXT, status TEXT, updated INTEGER, data TEXT NOT NULL);")?;
        let raw: Option<String> = db
            .query_row("SELECT data FROM config WHERE id=1", [], |r| r.get(0))
            .optional()?;
        let config = match raw {
            Some(raw) => serde_json::from_str(&raw)?,
            None => {
                let cfg = Config::default();
                db.execute(
                    "INSERT INTO config VALUES(1,?1)",
                    [serde_json::to_string(&cfg)?],
                )?;
                cfg
            }
        };
        let store = Self { db, config };
        let running = store
            .db
            .prepare("SELECT id FROM chats WHERE status='running'")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        for id in running {
            let mut chat = store.chat(&id)?;
            chat.stop("interrupted", "서비스 재시작으로 중단되었습니다.");
            store.save(&chat)?;
        }
        Ok(store)
    }
    pub fn mutate<T>(&mut self, f: impl FnOnce(&mut Config) -> Result<T>) -> Result<T> {
        let mut cfg = self.config.clone();
        let value = f(&mut cfg)?;
        cfg.validate()?;
        cfg.rev += 1;
        self.db.execute(
            "UPDATE config SET data=? WHERE id=1",
            [serde_json::to_string(&cfg)?],
        )?;
        self.config = cfg;
        Ok(value)
    }
    pub fn install(&mut self, skill: Skill, body: &str) -> Result<()> {
        self.db.execute(
            "INSERT OR IGNORE INTO skills VALUES(?1,?2)",
            params![skill.id, body],
        )?;
        if !self.config.skills.iter().any(|s| s.id == skill.id) {
            self.mutate(|cfg| {
                cfg.skills.push(skill);
                Ok(())
            })?;
        }
        Ok(())
    }
    pub fn skill(&self, id: &str) -> Result<String> {
        Ok(self
            .db
            .query_row("SELECT body FROM skills WHERE id=?", [id], |r| r.get(0))?)
    }
    pub fn chat(&self, id: &str) -> Result<Chat> {
        let data: String = self
            .db
            .query_row("SELECT data FROM chats WHERE id=?", [id], |r| r.get(0))
            .context("대화를 찾을 수 없습니다.")?;
        Ok(serde_json::from_str(&data)?)
    }
    pub fn save(&self, c: &Chat) -> Result<()> {
        let t = c.turns.last().context("대화가 비어 있습니다.")?;
        let title = c.turns[0].prompt.chars().take(64).collect::<String>();
        self.db.execute("INSERT INTO chats VALUES(?1,?2,?3,?4,unixepoch('subsec'),?5) ON CONFLICT(id) DO UPDATE SET status=excluded.status,updated=excluded.updated,data=excluded.data",params![c.id,c.project,title,t.status,serde_json::to_string(c)?])?;
        Ok(())
    }
    pub fn overview(&self) -> Result<Value> {
        let mut stmt = self
            .db
            .prepare("SELECT id,project,title,status FROM chats ORDER BY updated DESC")?;
        let chats=stmt.query_map([],|r|Ok(json!({"id":r.get::<_,String>(0)?,"project":r.get::<_,String>(1)?,"title":r.get::<_,String>(2)?,"status":r.get::<_,String>(3)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(json!({"config":self.config,"chats":chats}))
    }
}
impl Chat {
    pub fn stop(&mut self, status: &str, msg: &str) {
        if let Some(t) = self.turns.last_mut() {
            t.status = status.into();
            t.summary = msg.into();
            for a in &mut t.answers {
                if a.status == "running" {
                    a.status = status.into()
                }
            }
        }
    }
}
