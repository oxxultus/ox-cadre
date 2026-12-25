use super::*;
use crate::{command::Event, detail};
use rusqlite::params;

struct Target {
    thread: Value,
    root: String,
}

fn targets(app: &App) -> Result<Vec<Target>> {
    let db = app.store.connection()?;
    let mut stmt=db.prepare("SELECT t.payload_json,p.workspace_root FROM orchestration_v2_projection_threads t JOIN projection_projects p USING(project_id)
        WHERE t.archived_at IS NULL AND t.deleted_at IS NULL AND p.archived_at IS NULL AND p.deleted_at IS NULL
        AND (json_array_length(t.payload_json,'$.pullRequests')>0 OR json_type(t.payload_json,'$.branch')='text' OR json_type(t.payload_json,'$.linkedPullRequest')='object')
        ORDER BY t.updated_at DESC")?;
    let mut rows = stmt.query([])?;
    let mut result = vec![];
    while let Some(r) = rows.next()? {
        let thread: Value = serde_json::from_str(r.get_ref(0)?.as_str()?)?;
        if crate::peers::handoff::writable(&thread) {
            result.push(Target {
                thread,
                root: r.get(1)?,
            });
        }
    }
    Ok(result)
}

fn save(
    app: &App,
    target: &Target,
    repo: &str,
    branch: Option<Value>,
    snapshots: &HashMap<u64, Value>,
) -> Result<()> {
    let before = &target.thread;
    let id = required(before, "id")?;
    app.store.commit_thread(id,None,|tx,now|{
        let mut t=detail::thread(tx,id)?;
        ensure!(t["archivedAt"].is_null() && crate::peers::handoff::writable(&t)
            && ["projectId","branch","worktreePath","linkedPullRequest","branchPullRequest","pullRequests"].iter().all(|k|t[*k]==before[*k]) &&
            tx.query_row("SELECT workspace_root=?2 FROM projection_projects WHERE project_id=?1 AND deleted_at IS NULL AND archived_at IS NULL",params![required(&t,"projectId")?,target.root],|r|r.get::<_,bool>(0))?,"Checkout or links changed");
        if let Some(pr)=branch {t["branchPullRequest"]=pr;}
        if let Some(links)=t["pullRequests"].as_array_mut(){
            for l in links {
                if !l["watch"].is_null() || !belongs(l,repo) {continue}
                if let Some(snapshot)=l["number"].as_u64().and_then(|n|snapshots.get(&n)) {
                    let mut previous=l["snapshot"].clone();
                    if let Some(o)=previous.as_object_mut(){o.remove("syncedAt");}
                    if previous!=*snapshot {
                        l["snapshot"]=snapshot.clone();
                        l["snapshot"]["syncedAt"]=json!(now);
                    }
                }
            }
        }
        ensure!(t["pullRequests"]!=before["pullRequests"] || t["branchPullRequest"]!=before["branchPullRequest"],"Unchanged PR state");
        tx.execute("UPDATE orchestration_v2_projection_threads SET payload_json=?2 WHERE thread_id=?1",params![id,t.to_string()])?;
        Ok(vec![Event::new("thread.pull-request-synced",t,None)])
    })?;
    Ok(())
}
fn belongs(l: &Value, repo: &str) -> bool {
    l["host"] == "github.com"
        && l["repository"]
            .as_str()
            .is_some_and(|r| r.eq_ignore_ascii_case(repo))
        && l["source"] != "stack-dismissed"
}

pub(super) async fn refresh(app: &App) -> Result<()> {
    let git = app.git.as_ref().context("Missing Git")?;
    let owner = app.clone();
    let targets = tokio::task::spawn_blocking(move || targets(&owner)).await??;
    let mut repos = HashMap::new();
    let mut branches = HashMap::new();
    let mut links = HashMap::new();
    for target in targets {
        let repo = Repo {
            git,
            cwd: Path::new(&target.root),
            base: None,
        };
        if !repos.contains_key(&target.root) {
            repos.insert(target.root.clone(), repo.github_repo().await.ok());
        }
        let Some(name) = repos[&target.root].as_deref() else {
            continue;
        };
        let t = &target.thread;
        let mut snapshots = HashMap::new();
        for l in t["pullRequests"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|l| belongs(l, name) && l["watch"].is_null())
        {
            let Some(n) = l["number"].as_u64() else {
                continue;
            };
            let key = (name.to_owned(), n);
            if !links.contains_key(&key) {
                let snapshot = repo.view(name, n).await.ok().and_then(|row| {
                    let mut s = summary(&row, name).ok()?;
                    s.as_object_mut()?.remove("url");
                    s.as_object_mut()?.remove("number");
                    s["isDraft"] = json!(row["isDraft"].as_bool().unwrap_or(false));
                    for k in ["updatedAt", "mergedAt", "closedAt"] {
                        s[k] = json!(row[k].as_str());
                    }
                    for k in ["additions", "deletions", "changedFiles"] {
                        if let Some(v) = row[k].as_u64() {
                            s[k] = json!(v);
                        }
                    }
                    Some(s)
                });
                links.insert(key.clone(), snapshot);
            }
            if let Some(s) = &links[&key] {
                snapshots.insert(n, s.clone());
            }
        }
        let mut branch = None;
        if let Some(head) = t["branch"]
            .as_str()
            .filter(|s| !s.starts_with('-') && !s.is_empty())
        {
            let key = (name.to_owned(), head.to_owned());
            if !branches.contains_key(&key) {
                let mut status = json!({"refName":head});
                repo.refresh_pr(&mut status).await;
                branches.insert(key.clone(), status.get("pr").cloned());
            }
            if let Some(pr) = &branches[&key] {
                branch = Some(if pr.is_null() {
                    Value::Null
                } else {
                    json!({"projectId":t["projectId"],"repository":name,"number":pr["number"],"url":pr["url"]})
                });
            }
        }
        if snapshots.is_empty() && branch.as_ref().is_none_or(|v| *v == t["branchPullRequest"]) {
            continue;
        }
        let owner = app.clone();
        let repo = name.to_owned();
        tokio::task::spawn_blocking(move || save(&owner, &target, &repo, branch, &snapshots))
            .await?
            .ok();
    }
    Ok(())
}
