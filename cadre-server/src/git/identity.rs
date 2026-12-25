//! Resolve project metadata with the configured Git, outside SQLite transactions.
//! Never publish credentials, remote helper invocations, query strings or local paths.
use super::*;
use futures_util::{StreamExt, stream};
use std::{
    collections::{BTreeMap, HashMap},
    sync::Mutex,
    time::Instant,
};
use tokio::sync::{OnceCell, Semaphore};
use url::Url;

struct Entry {
    value: Arc<OnceCell<Value>>,
    expires: Instant,
    stamp: Option<(std::time::SystemTime, u64)>,
}

pub(super) struct Cache {
    entries: Mutex<HashMap<String, Entry>>,
    slots: Semaphore,
}
impl Default for Cache {
    fn default() -> Self {
        Self {
            entries: Mutex::default(),
            slots: Semaphore::new(4),
        }
    }
}

struct Remote {
    host: String,
    path: String,
    key: String,
    url: String,
}

fn parse(value: &str) -> Option<Remote> {
    let raw = value.trim();
    if raw.chars().any(char::is_control) || raw.len() > 4096 || raw.contains('\\') {
        return None;
    }
    let scp = !raw.contains("://");
    let mut url = if scp {
        let (authority, path) = raw.split_once(':')?;
        if authority.len() < 2 || authority.contains('/') || path.starts_with(':') {
            return None;
        }
        Url::parse(&format!(
            "ssh://{authority}/{}",
            path.trim_start_matches('/')
        ))
        .ok()?
    } else {
        Url::parse(raw).ok()?
    };
    if !matches!(url.scheme(), "http" | "https" | "ssh" | "git") {
        return None;
    }
    url.set_fragment(None);
    url.set_query(None);
    url.set_password(None).ok()?;
    if url.scheme() != "ssh" || url.username() != "git" {
        url.set_username("").ok()?;
    }
    let host = url.host_str()?.to_lowercase();
    let parts: Vec<_> = url.path().split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() < 2 {
        return None;
    }
    let mut path = parts.join("/");
    if path.to_ascii_lowercase().ends_with(".git") {
        path.truncate(path.len() - 4);
    }
    if path.ends_with('/') {
        return None;
    }
    let key = format!("{host}/{}", path.to_lowercase());
    let url = if scp {
        let user = if url.username() == "git" { "git@" } else { "" };
        format!("{user}{host}:{}", url.path().trim_start_matches('/'))
    } else {
        url.to_string()
    };
    Some(Remote {
        host,
        path,
        key,
        url,
    })
}

fn identify(root: &str, config: &str) -> Option<Value> {
    let mut remotes = BTreeMap::new();
    let mut marks = Vec::new();
    for pair in config.split_terminator('\0') {
        let (key, value) = pair.split_once('\n')?;
        let (name, field) = key.strip_prefix("remote.")?.rsplit_once('.')?;
        if name.is_empty()
            || name.len() > 256
            || name.contains(['@', ':', '?', '#'])
            || name.chars().any(char::is_whitespace)
        {
            continue;
        }
        if field == "url"
            && let Some(remote) = parse(value)
        {
            remotes.entry(name).or_insert(remote);
        } else if field == "gh-resolved" && !value.is_empty() {
            marks.push((name, value));
        }
    }
    let mut valid = marks
        .into_iter()
        .filter(|(name, _)| remotes.contains_key(name));
    let marked = valid
        .next()
        .filter(|_| valid.next().is_none())
        .and_then(|(name, mark)| {
            let remote = remotes.get(name)?;
            if mark == "base" {
                return Some(name);
            }
            remotes
                .iter()
                .find(|(_, r)| r.host == remote.host && r.path.eq_ignore_ascii_case(mark))
                .map(|(k, _)| *k)
        });
    let name = marked
        .or_else(|| {
            ["upstream", "origin"]
                .into_iter()
                .find(|n| remotes.contains_key(n))
        })
        .or_else(|| remotes.keys().next().copied())?;
    let remote = &remotes[name];
    let mut value = json!({"canonicalKey":remote.key,"rootPath":root,"displayName":remote.path,
        "owner":remote.path.split('/').next(),"name":remote.path.rsplit('/').next(),
        "locator":{"source":"git-remote","remoteName":name,"remoteUrl":remote.url}});
    if let Some(kind) = match remote.host.as_str() {
        "github.com" | "ssh.github.com" => Some("github"),
        "gitlab.com" => Some("gitlab"),
        "bitbucket.org" => Some("bitbucket"),
        _ => None,
    } {
        value["provider"] = json!(kind);
    }
    if let Some(fork) = remotes.get("origin").filter(|o| o.key != remote.key) {
        value["origin"] =
            json!({"canonicalKey":fork.key,"remoteUrl":fork.url,"displayName":fork.path});
    }
    Some(value)
}

impl Git {
    async fn identity(&self, root: &str) -> Value {
        let path = Path::new(root);
        if !path.is_absolute() || tokio::fs::canonicalize(path).await.as_deref().ok() != Some(path)
        {
            return Value::Null;
        }
        let stamp = tokio::fs::symlink_metadata(path.join(".git/config"))
            .await
            .ok()
            .and_then(|m| Some((m.modified().ok()?, m.len())));
        let cell = {
            let now = Instant::now();
            let mut map = self
                .identities
                .entries
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if map.len() >= 1024 {
                map.retain(|_, e| e.expires > now);
            }
            if let Some(entry) = map
                .get(root)
                .filter(|v| v.expires > now && v.stamp == stamp)
            {
                entry.value.clone()
            } else {
                let value = Arc::new(OnceCell::new());
                if map.len() < 1024 {
                    map.insert(
                        root.to_string(),
                        Entry {
                            stamp,
                            value: value.clone(),
                            expires: now + Duration::from_secs(15),
                        },
                    );
                }
                value
            }
        };
        cell.get_or_init(|| async {
            let Ok(_slot) = self.identities.slots.acquire().await else {
                return Value::Null;
            };
            let cmd = self.run(
                path,
                &[
                    "config",
                    "--local",
                    "--no-includes",
                    "--null",
                    "--get-regexp",
                    r"^remote\..*\.(url|gh-resolved)$",
                ],
                false,
                256 * 1024,
            );
            if let Ok(Ok((true, bytes))) = tokio::time::timeout(Duration::from_secs(1), cmd).await
                && let Ok(s) = std::str::from_utf8(&bytes)
            {
                identify(root, s).unwrap_or_default()
            } else {
                Value::Null
            }
        })
        .await
        .clone()
    }
}

pub(crate) async fn project(app: &App, project: &mut Value) {
    if let Some(git) = &app.git
        && let Some(root) = project["workspaceRoot"].as_str()
    {
        project["repositoryIdentity"] = git.identity(root).await;
    }
}

pub(crate) async fn projects(app: &App, result: &mut Value) {
    if app.git.is_some()
        && let Some(items) = result.get_mut("projects").and_then(Value::as_array_mut)
    {
        let job = stream::iter(items.iter_mut()).for_each_concurrent(4, |row| project(app, row));
        let _ = tokio::time::timeout(Duration::from_secs(2), job).await;
    }
}
