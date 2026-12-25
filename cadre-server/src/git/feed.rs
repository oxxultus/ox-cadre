use super::*;
use notify::{EventKind, RecursiveMode, Watcher};
use std::{collections::HashMap, sync::Weak};
use tokio::sync::{Mutex, Notify};

#[derive(Clone, Hash, Eq, PartialEq)]
struct Key {
    cwd: PathBuf,
    branch: bool,
    omit: bool,
}

struct Feed {
    snapshot: Mutex<Option<Value>>,
    changes: broadcast::Sender<Arc<Value>>,
    dirty: Arc<Notify>,
}

#[derive(Default)]
pub(super) struct Feeds(Mutex<HashMap<Key, Weak<Feed>>>);

impl Feeds {
    pub async fn invalidate(&self, cwd: &Path) {
        for feed in self
            .0
            .lock()
            .await
            .iter()
            .filter(|(key, _)| key.cwd == cwd)
            .filter_map(|(_, feed)| feed.upgrade())
        {
            feed.dirty.notify_one();
        }
    }

    pub async fn subscribe(
        &self,
        app: &App,
        repo: &Repo<'_>,
        method: &str,
        input: &Value,
    ) -> Result<Reply> {
        let key = Key {
            cwd: repo.cwd.to_owned(),
            branch: method == "subscribeVcsBranch",
            omit: input["omitWorkingTreeFiles"] == true,
        };
        let mut feeds = self.0.lock().await;
        feeds.retain(|_, f| f.strong_count() != 0);
        if let Some(feed) = feeds.get(&key).and_then(Weak::upgrade)
            && feed.changes.receiver_count() > 0
        {
            let current = feed.snapshot.lock().await;
            if let Some(snapshot) = &*current {
                return Ok((snapshot.clone(), Some(feed.changes.subscribe())));
            }
        }
        ensure!(feeds.len() < 64, "Too many repository subscriptions");
        let feed = Arc::new(Feed {
            snapshot: Mutex::new(None),
            changes: broadcast::channel(16).0,
            dirty: Arc::new(Notify::new()),
        });
        let rx = feed.changes.subscribe();
        let watcher = watch(&key, feed.dirty.clone()).await?;
        let snapshot = key.read(repo).await?;
        *feed.snapshot.lock().await = Some(snapshot.clone());
        feeds.insert(key.clone(), Arc::downgrade(&feed));
        let server = Arc::downgrade(app);
        tokio::spawn(async move {
            let _watcher = watcher;
            loop {
                tokio::select! {
                    _=feed.changes.closed()=>break,
                    _=feed.dirty.notified()=>{}
                }
                tokio::time::sleep(Duration::from_millis(120)).await;
                let Some(app) = server.upgrade() else { break };
                let Some(git) = &app.git else { break };
                let _lock = git.access.read().await;
                let Ok((cwd, base)) = registered(&app, key.cwd.to_str().unwrap_or("")).await else {
                    break;
                };
                if cwd != key.cwd {
                    break;
                }
                let Ok(next) = key
                    .read(&Repo {
                        git,
                        cwd: &cwd,
                        base: base.as_deref(),
                    })
                    .await
                else {
                    continue;
                };
                let mut current = feed.snapshot.lock().await;
                if current.as_ref() != Some(&next) {
                    *current = Some(next.clone());
                    let _ = feed.changes.send(Arc::new(next));
                }
            }
        });
        Ok((snapshot, Some(rx)))
    }
}

impl Key {
    async fn read(&self, repo: &Repo<'_>) -> Result<Value> {
        if self.branch {
            return repo.branch().await;
        }
        let mut local = repo.status(self.omit).await?;
        let mut remote = json!({});
        for key in [
            "hasUpstream",
            "aheadCount",
            "behindCount",
            "pr",
            "refsRevision",
        ] {
            if let Some(value) = local.as_object_mut().unwrap().remove(key) {
                remote[key] = value;
            }
        }
        local.as_object_mut().unwrap().remove("refsDigest");
        Ok(json!({"_tag":"snapshot","local":local,"remote":remote}))
    }
}

async fn watch(key: &Key, dirty: Arc<Notify>) -> Result<notify::RecommendedWatcher> {
    let cwd = key.cwd.clone();
    let branch = key.branch;
    tokio::task::spawn_blocking(move || {
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                if event.is_ok_and(|e| !matches!(e.kind, EventKind::Access(_))) {
                    dirty.notify_one();
                }
            })?;
        let dot = cwd.join(".git");
        let metadata = if dot.is_file() {
            let contents = std::fs::read_to_string(&dot)?;
            cwd.join(
                contents
                    .trim()
                    .strip_prefix("gitdir: ")
                    .context("Invalid Git pointer")?,
            )
        } else {
            dot
        };
        if branch && metadata.is_dir() {
            watcher.watch(&metadata, RecursiveMode::NonRecursive)?;
        } else {
            watcher.watch(&cwd, RecursiveMode::Recursive)?;
            if !metadata.starts_with(&cwd) && metadata.is_dir() {
                watcher.watch(&metadata, RecursiveMode::NonRecursive)?;
            }
        }
        Ok(watcher)
    })
    .await?
}
