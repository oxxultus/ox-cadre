mod models;
mod providers;
mod run;
mod skills;
mod store;
mod terminal;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    os::unix::fs::PermissionsExt,
    sync::{Arc, Mutex},
};
use store::{Profile, Server, Store, Workspace};
use terminal::{Terminal, size};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    sync::{Semaphore, oneshot},
};

struct App {
    store: Mutex<Store>,
    cancels: Mutex<HashMap<String, oneshot::Sender<()>>>,
    permits: Arc<Semaphore>,
    status_checks: Semaphore,
    catalogs: Mutex<HashMap<String, (std::time::Instant, Vec<models::Model>)>>,
    terms: Mutex<HashMap<String, Terminal>>,
}
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
enum Op {
    Overview,
    SaveProvider {
        rev: u64,
        entry: providers::Provider,
        primary: bool,
    },
    ProviderModels {
        id: String,
    },
    SearchChats {
        query: String,
        workspace: String,
    },
    EditChat {
        id: String,
        change: store::ChatChange,
    },
    ProviderStatus {
        id: String,
    },
    AuthOpen {
        id: String,
        logout: bool,
        rows: u16,
        cols: u16,
    },
    Add {
        path: String,
        workspace: String,
    },
    SetWorkspace {
        project: String,
        root: String,
        chat: Option<String>,
        repo: Option<String>,
    },
    AddFolder {
        project: String,
        path: String,
    },
    Layout {
        rev: u64,
        workspaces: Vec<Workspace>,
    },
    Configure {
        rev: u64,
        project: String,
        base: Profile,
        agents: Vec<Profile>,
        servers: Vec<Server>,
    },
    Discover {
        repo: String,
    },
    Install {
        repo: String,
        sha: String,
        path: String,
    },
    Skill {
        id: String,
    },
    Chat {
        id: String,
    },
    Send(run::Request),
    Cancel {
        id: String,
    },
    TermOpen {
        project: String,
        session: Option<u16>,
        command: Option<String>,
        rows: u16,
        cols: u16,
    },
    TermRead {
        project: String,
        offset: usize,
    },
    TermWrite {
        project: String,
        data: String,
    },
    TermResize {
        project: String,
        rows: u16,
        cols: u16,
    },
    TermClose {
        project: String,
    },
    Shutdown,
}
async fn dispatch(app: Arc<App>, op: Op) -> Result<Value> {
    use Op::*;
    match op {
        Discover { repo } => return skills::list(&repo).await,
        Install { repo, sha, path } => {
            let (s, body) = skills::fetch(&repo, &sha, &path).await?;
            app.store.lock().unwrap().install(s, &body)?;
        }
        Overview => return app.store.lock().unwrap().overview(),
        SaveProvider {
            rev,
            entry,
            primary,
        } => {
            let id = app.store.lock().unwrap().mutate(|c| {
                ensure!(c.rev == rev, "설정이 변경됐습니다. 다시 시도하세요.");
                c.providers.save(entry, primary)
            })?;
            return Ok(json!(id));
        }
        ProviderModels { id } => {
            let provider = app.store.lock().unwrap().config.provider(&id)?.clone();
            return Ok(json!(app.list_models(&provider).await?));
        }
        SearchChats { query, workspace } => {
            let ids = app
                .store
                .lock()
                .unwrap()
                .config
                .workspaces
                .iter()
                .find(|w| w.id == workspace)
                .context("프로젝트 그룹 없음")?
                .projects
                .clone();
            return tokio::task::spawn_blocking(move || store::search(&query, &ids)).await?;
        }
        EditChat { id, change } => app.store.lock().unwrap().edit_chat(&id, change)?,
        ProviderStatus { id } => {
            let _permit = app.status_checks.acquire().await?;
            let provider = app.store.lock().unwrap().config.providers.get(&id)?.clone();
            return Ok(json!(provider.status().await?));
        }
        AuthOpen {
            id,
            logout,
            rows,
            cols,
        } => {
            let provider = app.store.lock().unwrap().config.provider(&id)?.clone();
            let key = format!("auth-{}", store::id());
            {
                let mut terms = app.terms.lock().unwrap();
                ensure!(
                    !terms.keys().any(|k| k.starts_with("auth-")),
                    "이미 진행 중인 로그인이 있습니다."
                );
                terms.insert(key.clone(), provider.auth(logout, size(rows, cols))?);
            }
            app.catalogs.lock().unwrap().remove(&id);
            let owner = Arc::downgrade(&app);
            let session = key.clone();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(600)).await;
                if let Some(app) = owner.upgrade() {
                    app.terms.lock().unwrap().remove(&session);
                }
            });
            return Ok(json!(key));
        }
        SetWorkspace {
            project,
            root,
            chat,
            repo,
        } => {
            app.store.lock().unwrap().set_workspace(
                &project,
                &root,
                chat.as_deref(),
                repo.as_deref(),
            )?;
        }
        AddFolder { project, path } => {
            let key = app
                .store
                .lock()
                .unwrap()
                .mutate(|c| c.add_folder(&project, &path))?;
            return Ok(json!(key));
        }
        Add { path, workspace } => {
            return Ok(json!(
                app.store
                    .lock()
                    .unwrap()
                    .mutate(|c| c.add(&path, &workspace))?
            ));
        }
        Layout { rev, workspaces } => app.store.lock().unwrap().mutate(|c| {
            ensure!(rev == c.rev, "설정이 변경됐습니다. 다시 시도하세요.");
            c.workspaces = workspaces;
            Ok(())
        })?,
        Configure {
            rev,
            project,
            base,
            agents,
            servers,
        } => app.store.lock().unwrap().mutate(|c| {
            ensure!(
                rev == c.rev,
                "설정이 변경됐습니다. 설정 창을 다시 열어 주세요."
            );
            let p = c
                .projects
                .iter_mut()
                .find(|p| p.id == project)
                .context("프로젝트 없음")?;
            p.base = base;
            p.agents = agents;
            p.servers = servers;
            Ok(())
        })?,
        Skill { id } => return Ok(json!(app.store.lock().unwrap().skill(&id)?)),
        Chat { id } => return Ok(json!(app.store.lock().unwrap().chat(&id)?)),
        Send(request) => return Ok(json!(run::launch(app, request)?)),
        Cancel { id } => {
            if let Some(tx) = app.cancels.lock().unwrap().remove(&id) {
                let _ = tx.send(());
            }
        }
        TermOpen {
            project,
            session,
            command,
            rows,
            cols,
        } => {
            let path = app
                .store
                .lock()
                .unwrap()
                .config
                .folder_path(&project)?
                .to_owned();
            let key = match session.unwrap_or(1) {
                0 => anyhow::bail!("잘못된 터미널 번호입니다."),
                1 => project,
                n => format!("{project}:{n}"),
            };
            let mut terms = app.terms.lock().unwrap();
            let sz = size(rows, cols);
            if let Some(command) = command {
                ensure!(
                    !command.trim().is_empty()
                        && command.len() <= 8192
                        && !command.contains(['\n', '\r', '\0']),
                    "스크립트 명령을 확인하세요."
                );
                ensure!(
                    !terms.contains_key(&key),
                    "이미 열린 터미널입니다. 새 터미널에서 실행하세요."
                );
                let mut terminal = Terminal::open(&path, sz)?;
                terminal.write(&format!("{command}\r"))?;
                terms.insert(key.clone(), terminal);
                return Ok(json!(key));
            }
            match terms.get(&key) {
                Some(t) => t.resize(sz)?,
                None => {
                    terms.insert(key.clone(), Terminal::open(&path, sz)?);
                }
            }
            return Ok(json!(key));
        }
        TermRead { project, offset } => {
            return app
                .terms
                .lock()
                .unwrap()
                .get_mut(&project)
                .context("터미널 없음")?
                .read(offset);
        }
        TermWrite { project, data } => app
            .terms
            .lock()
            .unwrap()
            .get_mut(&project)
            .context("터미널 없음")?
            .write(&data)?,
        TermResize {
            project,
            rows,
            cols,
        } => app
            .terms
            .lock()
            .unwrap()
            .get(&project)
            .context("터미널 없음")?
            .resize(size(rows, cols))?,
        TermClose { project } => {
            app.terms.lock().unwrap().remove(&project);
        }
        Shutdown => unreachable!(),
    }
    Ok(Value::Null)
}
async fn client(
    app: Arc<App>,
    mut socket: UnixStream,
    stop: Arc<tokio::sync::Notify>,
) -> Result<()> {
    let mut line = String::new();
    BufReader::new((&mut socket).take(1_048_576))
        .read_line(&mut line)
        .await?;
    let op = serde_json::from_str::<Op>(&line);
    let shutdown = matches!(op, Ok(Op::Shutdown));
    let res = match op {
        Ok(Op::Shutdown) => Ok(json!(null)),
        Ok(other) => dispatch(app, other).await,
        Err(e) => Err(e.into()),
    };
    let mut output = match res {
        Ok(data) => json!({"data":data}),
        Err(e) => json!({"error":format!("{e:#}")}),
    }
    .to_string();
    output.push('\n');
    socket.write_all(output.as_bytes()).await?;
    if shutdown {
        stop.notify_one()
    }
    Ok(())
}
#[tokio::main]
async fn main() -> Result<()> {
    let home = cadre::home();
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&home)?;
    let meta = fs::symlink_metadata(&home)?;
    ensure!(
        meta.is_dir() && meta.uid() == unsafe { libc::geteuid() },
        "전용 사용자 데이터 폴더가 필요합니다."
    );
    if meta.mode() & 0o077 != 0 {
        ensure!(
            home.file_name().is_some_and(|name| name == ".cadre")
                || fs::read_dir(&home)?.next().is_none(),
            "CADRE_HOME must be a private directory (0700)"
        );
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700))?;
    }
    let lock = fs::File::create(home.join("cadred.lock"))?;
    if lock.try_lock().is_err() {
        return Ok(());
    }
    let path = home.join("cadred.sock");
    let _ = fs::remove_file(&path);
    let app = Arc::new(App {
        store: Mutex::new(Store::open(&home.join("cadre.db"))?),
        cancels: Mutex::default(),
        permits: Arc::new(Semaphore::new(4)),
        status_checks: Semaphore::new(3),
        catalogs: Mutex::default(),
        terms: Mutex::default(),
    });
    let listener = UnixListener::bind(&path)?;
    let stop = Arc::new(tokio::sync::Notify::new());
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    loop {
        tokio::select! {
            _=stop.notified()=>break,
            _=tokio::signal::ctrl_c()=>break,
            _=term.recv()=>break,
            s=listener.accept()=>{let (s,_)=s?;tokio::spawn(client(app.clone(),s,stop.clone()));}
        }
    }
    let _ = fs::remove_file(&path);
    Ok(())
}
