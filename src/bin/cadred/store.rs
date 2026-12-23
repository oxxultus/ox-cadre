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
    pub effort: Option<String>,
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
pub struct Folder {
    pub id: String,
    pub path: String,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub path: String,
    #[serde(default)]
    pub folders: Vec<Folder>,
    pub base: Profile,
    pub agents: Vec<Profile>,
    pub servers: Vec<Server>,
}
impl Project {
    pub fn root(&self, id: &str) -> Result<&str> {
        if id == self.id {
            return Ok(&self.path);
        }
        self.folders
            .iter()
            .find(|f| f.id == id)
            .map(|f| f.path.as_str())
            .context("이 프로젝트에 등록된 작업 폴더를 선택하세요.")
    }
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
    #[serde(default)]
    pub providers: crate::providers::Registry,
    pub rev: u64,
    pub projects: Vec<Project>,
    pub workspaces: Vec<Workspace>,
    pub skills: Vec<Skill>,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            rev: 0,
            providers: Default::default(),
            projects: vec![],
            skills: vec![],
            workspaces: vec![Workspace {
                id: id(),
                name: "내 프로젝트".into(),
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
    pub fn folder_path(&self, id: &str) -> Result<&str> {
        self.projects
            .iter()
            .find_map(|p| p.root(id).ok())
            .context("등록되지 않은 작업 폴더입니다.")
    }
    pub fn add_folder(&mut self, project: &str, path: &str) -> Result<String> {
        let dir = Path::new(path).canonicalize()?;
        ensure!(
            dir.is_dir() && dir.parent().is_some(),
            "작업 폴더를 선택하세요."
        );
        let path = dir.to_str().context("UTF-8 경로가 필요합니다.")?;
        let p = self
            .projects
            .iter_mut()
            .find(|p| p.id == project)
            .context("프로젝트 없음")?;
        if p.path == path {
            return Ok(p.id.clone());
        }
        if let Some(f) = p.folders.iter().find(|f| f.path == path) {
            return Ok(f.id.clone());
        }
        let id = id();
        p.folders.push(Folder {
            id: id.clone(),
            path: path.into(),
        });
        Ok(id)
    }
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
                folders: vec![],
                base: Profile {
                    provider: self.providers.primary.clone(),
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
            .context("잘못된 프로젝트 그룹입니다.")?;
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
        ensure!(!self.workspaces.is_empty(), "프로젝트 그룹이 필요합니다.");
        let mut ids = HashSet::new();
        for w in &self.workspaces {
            ensure!(
                ids.insert(&w.id)
                    && !w.name.trim().is_empty()
                    && unique(&w.projects)
                    && unique(&w.panes)
                    && w.panes.len() <= 4
                    && w.panes.iter().all(|id| w.projects.contains(id)),
                "프로젝트 그룹 구성을 확인하세요."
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
                let provider = self.providers.get(&a.provider)?;
                crate::providers::check_selection(provider.kind, &a.model, a.effort.as_deref())?;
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
    #[serde(default)]
    pub effort: Option<String>,
    pub task: String,
    pub status: String,
    pub text: String,
}
#[derive(Serialize, Deserialize, Clone)]
pub struct Turn {
    pub prompt: String,
    pub provider: String,
    pub model: String,
    #[serde(default)]
    pub effort: Option<String>,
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
#[derive(Deserialize, Serialize, Clone)]
pub struct LinkedItem {
    repo: String,
    kind: String,
    number: u32,
    title: String,
}
fn valid_repo(repo: &str) -> bool {
    let Some((owner, name)) = repo.split_once('/') else {
        return false;
    };
    (1..=39).contains(&owner.len())
        && owner.as_bytes()[0].is_ascii_alphanumeric()
        && owner
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && (1..=100).contains(&name.len())
        && !matches!(name, "." | "..")
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}
impl LinkedItem {
    fn validate(&self) -> Result<()> {
        ensure!(
            valid_repo(&self.repo)
                && matches!(self.kind.as_str(), "pull" | "issue")
                && self.number > 0
                && self.title.len() <= 2048
                && !self.title.contains(char::is_control),
            "GitHub 항목을 확인하세요."
        );
        Ok(())
    }
    fn matches(&self, other: &Self) -> bool {
        self.repo.eq_ignore_ascii_case(&other.repo)
            && self.number == other.number
            && self.kind == other.kind
    }
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ChatChange {
    Title(String),
    Pinned(bool),
    Archived(bool),
    Link(LinkedItem),
    Unlink(LinkedItem),
}

pub fn search(query: &str, projects: &[String]) -> Result<Value> {
    ensure!(
        !query.trim().is_empty() && query.len() <= 1024,
        "검색어를 확인하세요."
    );
    let db = Connection::open_with_flags(
        cadre::home().join("cadre.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let mut stmt=db.prepare("SELECT id FROM chats WHERE project IN (SELECT value FROM json_each(?1))
        AND (instr(lower(title),lower(?2))>0 OR EXISTS (SELECT 1 FROM json_tree(chats.data,'$.turns')
          WHERE key IN ('prompt','text','summary') AND instr(lower(value),lower(?2))>0)) ORDER BY updated DESC")?;
    let ids = stmt
        .query_map(
            params![serde_json::to_string(projects)?, query.trim()],
            |r| r.get::<_, String>(0),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!(ids))
}
impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path)?;
        db.execute_batch("PRAGMA journal_mode=WAL;
        CREATE TABLE IF NOT EXISTS config(id INTEGER PRIMARY KEY,data TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS skills(id TEXT PRIMARY KEY, body TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS chat_flags(id TEXT PRIMARY KEY,pinned INTEGER NOT NULL DEFAULT 0,archived INTEGER NOT NULL DEFAULT 0);
        CREATE TABLE IF NOT EXISTS folder_repos(root TEXT PRIMARY KEY, repo TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS chat_context(id TEXT PRIMARY KEY REFERENCES chats(id) ON DELETE CASCADE, root TEXT, links TEXT NOT NULL DEFAULT '[]');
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
    pub fn chat_root(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row(
                "SELECT root FROM chat_context WHERE id=? AND root IS NOT NULL",
                [id],
                |row| row.get(0),
            )
            .optional()?)
    }
    pub fn begin_chat(&self, c: &Chat, root: &str, links: &[LinkedItem]) -> Result<()> {
        ensure!(
            links.len() <= 100,
            "대화당 최대 100개까지 연결할 수 있습니다."
        );
        for (i, item) in links.iter().enumerate() {
            item.validate()?;
            ensure!(
                !links[..i].iter().any(|other| item.matches(other)),
                "중복된 연결입니다."
            );
        }
        let tx = self.db.unchecked_transaction()?;
        self.save(c)?;
        tx.execute(
            "INSERT INTO chat_context(id,root,links) VALUES(?,?,?)",
            params![c.id, root, serde_json::to_string(links)?],
        )?;
        tx.commit()?;
        Ok(())
    }
    pub fn set_workspace(
        &self,
        project: &str,
        root: &str,
        chat: Option<&str>,
        repo: Option<&str>,
    ) -> Result<()> {
        self.config.project(project)?.root(root)?;
        let tx = self.db.unchecked_transaction()?;
        if let Some(id) = chat {
            let status: String = tx
                .query_row(
                    "SELECT status FROM chats WHERE id=? AND project=?",
                    params![id, project],
                    |row| row.get(0),
                )
                .context("이 프로젝트의 대화를 찾을 수 없습니다.")?;
            ensure!(
                status != "running",
                "진행 중인 대화의 작업 폴더는 바꿀 수 없습니다."
            );
            tx.execute("INSERT INTO chat_context(id,root) VALUES(?,?) ON CONFLICT(id) DO UPDATE SET root=excluded.root",params![id,root])?;
        }
        if let Some(name) = repo {
            if name.is_empty() {
                tx.execute("DELETE FROM folder_repos WHERE root=?", [root])?;
            } else {
                ensure!(
                    valid_repo(name),
                    "GitHub 저장소를 owner/repo 형식으로 입력하세요."
                );
                tx.execute("INSERT INTO folder_repos VALUES(?,?) ON CONFLICT(root) DO UPDATE SET repo=excluded.repo",params![root,name])?;
            }
        }
        tx.commit()?;
        Ok(())
    }
    pub fn edit_chat(&self, id: &str, change: ChatChange) -> Result<()> {
        let status: String = self
            .db
            .query_row("SELECT status FROM chats WHERE id=?", [id], |row| {
                row.get(0)
            })
            .context("대화를 찾을 수 없습니다.")?;
        match change {
            ChatChange::Link(ref item) | ChatChange::Unlink(ref item) => {
                item.validate()?;
                let raw: Option<String> = self
                    .db
                    .query_row("SELECT links FROM chat_context WHERE id=?", [id], |r| {
                        r.get(0)
                    })
                    .optional()?;
                let mut links: Vec<LinkedItem> =
                    serde_json::from_str(raw.as_deref().unwrap_or("[]"))?;
                links.retain(|other| !other.matches(item));
                if matches!(change, ChatChange::Link(_)) {
                    ensure!(
                        links.len() < 100,
                        "대화당 최대 100개까지 연결할 수 있습니다."
                    );
                    links.insert(0, item.clone());
                }
                self.db.execute("INSERT INTO chat_context(id,links) VALUES(?,?) ON CONFLICT(id) DO UPDATE SET links=excluded.links",params![id,serde_json::to_string(&links)?])?;
            }
            ChatChange::Title(s) => {
                let title = s.trim();
                ensure!(
                    !title.is_empty()
                        && title.chars().count() <= 120
                        && !title.contains(char::is_control),
                    "제목은 1~120자로 입력하세요."
                );
                self.db
                    .execute("UPDATE chats SET title=? WHERE id=?", params![title, id])?;
            }
            ChatChange::Pinned(v) => {
                self.db.execute("INSERT INTO chat_flags(id,pinned) VALUES(?,?) ON CONFLICT(id) DO UPDATE SET pinned=excluded.pinned",params![id,v])?;
            }
            ChatChange::Archived(v) => {
                ensure!(
                    !v || status != "running",
                    "진행 중인 대화는 보관할 수 없습니다."
                );
                self.db.execute("INSERT INTO chat_flags(id,archived) VALUES(?,?) ON CONFLICT(id) DO UPDATE SET archived=excluded.archived",params![id,v])?;
            }
        }
        Ok(())
    }
    pub fn overview(&self) -> Result<Value> {
        let mut stmt = self
            .db
            .prepare("SELECT id,project,title,status,coalesce(pinned,0),coalesce(archived,0),coalesce(root,project),coalesce(links,'[]') FROM chats LEFT JOIN chat_flags USING(id) LEFT JOIN chat_context USING(id) ORDER BY updated DESC")?;
        let chats = stmt
            .query_map([], |r| {
                Ok(json!({
                    "id":r.get::<_,String>(0)?,
                    "project":r.get::<_,String>(1)?,
                    "title":r.get::<_,String>(2)?,
                    "status":r.get::<_,String>(3)?,
                    "pinned":r.get::<_,bool>(4)?,
                    "archived":r.get::<_,bool>(5)?,
                    "root":r.get::<_,String>(6)?,
                    "links":serde_json::from_str::<Vec<LinkedItem>>(&r.get::<_,String>(7)?).map_err(|e| rusqlite::Error::FromSqlConversionFailure(7,rusqlite::types::Type::Text,Box::new(e)))?,
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let repositories = self
            .db
            .prepare("SELECT root,repo FROM folder_repos")?
            .query_map([], |r| {
                Ok((r.get::<_, String>(0)?, Value::String(r.get(1)?)))
            })?
            .collect::<rusqlite::Result<serde_json::Map<_, _>>>()?;
        let installed = self
            .config
            .providers
            .entries
            .iter()
            .filter(|p| p.kind.executable().is_some())
            .map(|p| &p.id)
            .collect::<Vec<_>>();
        Ok(
            json!({"apiVersion":5,"repositories":repositories,"config":self.config,"chats":chats,"providers":installed}),
        )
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
