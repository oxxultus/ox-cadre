use super::*;
use crate::{
    command::{self, Event},
    detail,
};
use chrono::{SecondsFormat, Utc};
use rusqlite::{Connection, params};
use uuid::Uuid;

pub(crate) fn enabled(app: &App) -> bool {
    app.store.can_edit() && app.git.as_ref().is_some_and(|g| g.github.is_some())
}

fn matches(link: &Value, name: &str, n: u64) -> bool {
    link["host"] == "github.com"
        && link["repository"]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case(name))
        && link["number"] == n
}

pub(crate) fn set(db: &Connection, thread: &mut Value, input: &Value, now: &str) -> Result<()> {
    command::allow_only(
        input,
        &[
            "host",
            "repository",
            "number",
            "watching",
            "checksPending",
            "until",
            "expectedEndedWatch",
            "link",
        ],
    )?;
    let id = required(thread, "id")?.to_string();
    let name = required(input, "repository")?.to_ascii_lowercase();
    let n = read::number_of(input)?;
    let watching = input["watching"].as_bool().context("Missing watch flag")?;
    ensure!(
        input["host"] == "github.com"
            && repository(&format!("https://github.com/{name}"))? == name
            && thread["archivedAt"].is_null()
            && thread["guestShare"].is_null(),
        "Invalid PR target"
    );
    if watching && let Some(link) = input.get("link") {
        let mut add = link.clone();
        ensure!(add.is_object(), "Invalid link");
        for key in ["host", "repository", "number"] {
            add[key] = input[key].clone()
        }
        add["type"] = json!("thread.pull-request.link");
        change_link(thread, &add, now)?;
    }
    let link = thread["pullRequests"]
        .as_array_mut()
        .and_then(|links| links.iter_mut().find(|l| matches(l, &name, n)))
        .context("Missing linked pull request")?;
    if !watching {
        if let Some(watch) = link.as_object_mut().unwrap().remove("watch") {
            link["endedWatch"] = watch
        }
        db.execute(
            "DELETE FROM cadre_pr_watches WHERE thread_id=?1 AND repository=?2 AND number=?3",
            params![id, name, n],
        )?;
        return Ok(());
    }
    ensure!(
        input.get("checksPending").is_none_or(Value::is_boolean),
        "Invalid checks flag"
    );
    if !link["watch"].is_object() {
        ensure!(
            input
                .get("expectedEndedWatch")
                .is_none_or(|v| v == &link["endedWatch"]["startedAt"]),
            "Watch changed"
        );
        let mut watch=link.as_object_mut().unwrap().remove("endedWatch").unwrap_or_else(||json!({
            "headSha":null,"failedChecks":[],"passedChecks":[],"passed":false,"conflicting":false,"awaitingBaseline":"all"
        }));
        watch
            .as_object_mut()
            .context("Invalid previous watch")?
            .remove("stoppedAt");
        watch["startedAt"] = json!(now);
        watch["remarksThrough"] = json!(now);
        watch["remarkIds"] = json!([]);
        watch["wakes"] = json!(0);
        if let Some(pending) = input.get("checksPending") {
            watch["checksPending"] = pending.clone()
        }
        link["watch"] = watch;
    }
    if let Some(until) = input.get("until") {
        match until.as_str() {
            Some("merged") => link["watch"]["until"] = json!("merged"),
            Some("checks") => {
                link["watch"].as_object_mut().unwrap().remove("until");
            }
            _ => bail!("Invalid watch duration"),
        }
    }
    db.execute("INSERT OR REPLACE INTO cadre_pr_watches(thread_id,repository,number,generation) VALUES(?1,?2,?3,?4)",
        params![id,name,n,Uuid::new_v4().to_string()])?;
    Ok(())
}

struct Target {
    thread: String,
    name: String,
    number: u64,
    generation: String,
    cwd: PathBuf,
    previous: Value,
}

fn targets(store: &Store) -> Result<Vec<Target>> {
    let db = store.connection()?;
    let mut stmt=db.prepare("SELECT w.thread_id,w.repository,w.number,w.generation,p.workspace_root,l.value
        FROM cadre_pr_watches w JOIN orchestration_v2_projection_threads t USING(thread_id)
        JOIN projection_projects p USING(project_id),json_each(t.payload_json,'$.pullRequests') l
        WHERE t.archived_at IS NULL AND t.deleted_at IS NULL AND p.deleted_at IS NULL AND p.archived_at IS NULL
        AND json_extract(l.value,'$.host')='github.com' AND lower(json_extract(l.value,'$.repository'))=w.repository
        AND json_extract(l.value,'$.number')=w.number AND json_type(l.value,'$.watch')='object'")?;
    let mut rows = stmt.query([])?;
    let mut result = vec![];
    while let Some(r) = rows.next()? {
        result.push(Target {
            thread: r.get(0)?,
            name: r.get(1)?,
            number: r.get(2)?,
            generation: r.get(3)?,
            cwd: PathBuf::from(r.get::<_, String>(4)?),
            previous: serde_json::from_str(r.get_ref(5)?.as_str()?)?,
        });
    }
    Ok(result)
}

pub(crate) struct Change {
    target: Target,
    watch: Value,
    snapshot: Value,
    end: bool,
}

impl Change {
    pub(crate) fn apply(&self, db: &Connection, id: &str, now: &str) -> Result<Event> {
        let t = &self.target;
        let mut thread = detail::thread(db, id)?;
        ensure!(
            id == t.thread
                && thread["archivedAt"].is_null()
                && thread["guestShare"].is_null()
                && crate::peers::handoff::writable(&thread),
            "Invalid watch target"
        );
        let key = params![id, t.name, t.number, t.generation];
        ensure!(
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM cadre_pr_watches WHERE thread_id=?1 AND repository=?2
            AND number=?3 AND generation=?4)",
                key,
                |r| r.get::<_, bool>(0)
            )?,
            "Stale watch"
        );
        let link = thread["pullRequests"]
            .as_array_mut()
            .and_then(|ls| ls.iter_mut().find(|l| matches(l, &t.name, t.number)))
            .context("PR unlinked")?;
        ensure!(link["watch"] == t.previous["watch"], "Watch changed");
        link["snapshot"] = self.snapshot.clone();
        link["snapshot"]["syncedAt"] = json!(now);
        if self.end {
            link.as_object_mut().unwrap().remove("watch");
            link["endedWatch"] = self.watch.clone();
            db.execute("DELETE FROM cadre_pr_watches WHERE thread_id=?1 AND repository=?2 AND number=?3 AND generation=?4",key)?;
        } else {
            link["watch"] = self.watch.clone()
        }
        db.execute(
            "UPDATE orchestration_v2_projection_threads SET payload_json=?2 WHERE thread_id=?1",
            params![id, thread.to_string()],
        )?;
        Ok(Event::new("thread.pull-request-synced", thread, None))
    }
}

async fn refresh(app: &App, t: Target) -> Result<()> {
    let git = app.git.as_ref().context("Missing Git")?;
    let repo = Repo {
        git,
        cwd: &t.cwd,
        base: None,
    };
    let name = repo.github_repo().await?;
    ensure!(name.eq_ignore_ascii_case(&t.name), "Repository changed");
    let data = repo
        .gh(&[
            "pr",
            "view",
            &t.number.to_string(),
            "--repo",
            &format!("github.com/{name}"),
            "--json",
            &format!("{FIELDS},statusCheckRollup,comments,reviews"),
        ])
        .await?;
    let pr = summary(&data, &name)?;
    ensure!(
        data["number"] == t.number && data["statusCheckRollup"].is_array(),
        "Incomplete PR"
    );
    let old = &t.previous["watch"];
    let mut watch = old.clone();
    let head = required(&data, "headRefOid")?;
    let mut failed = vec![];
    let mut passed = vec![];
    let mut pending = false;
    let checks = read::checks(&data);
    let empty = checks.is_empty();
    for check in checks {
        match check["status"].as_str() {
            Some("failure" | "cancelled" | "action-required") => {
                failed.push(required(&check, "name")?.to_owned())
            }
            Some("success" | "skipped" | "neutral") => {
                passed.push(required(&check, "name")?.to_owned())
            }
            _ => pending = true,
        }
    }
    failed.sort();
    passed.sort();
    let now = Utc::now();
    if empty {
        if old["headSha"] != head || old["checksAwaitedSince"].is_null() {
            watch["checksAwaitedSince"] = json!(now.to_rfc3339_opts(SecondsFormat::Millis, true));
        }
        pending = now
            .signed_duration_since(chrono::DateTime::parse_from_rfc3339(required(
                &watch,
                "checksAwaitedSince",
            )?)?)
            .num_seconds()
            < 180;
    } else {
        watch["checksAwaitedSince"] = Value::Null;
    }
    let conflict = data["mergeable"] == "CONFLICTING";
    let clean = !pending && failed.is_empty();
    let baseline = old.get("awaitingBaseline").is_some() && old["checksPending"] != true;
    let changed_head = old["headSha"].is_string() && old["headSha"] != head;
    let mut news = vec![];
    if pr["state"] != "open" {
        news.push(if pr["state"] == "merged" {
            "merged"
        } else {
            "closed"
        })
    } else if !baseline {
        if conflict && old["conflicting"] != true {
            news.push("merge conflict")
        }
        if !failed.is_empty() && (changed_head || old["failedChecks"] != json!(failed)) {
            news.push("checks failed or require attention")
        }
        if clean && (changed_head || old["passed"] != true) {
            news.push(if empty {
                "no checks reported"
            } else {
                "checks passed"
            })
        }
    }
    let mut latest = chrono::DateTime::parse_from_rfc3339(required(old, "remarksThrough")?)?;
    let mut ids: Vec<String> = serde_json::from_value(old["remarkIds"].clone())?;
    let mut remarks = false;
    for field in ["comments", "reviews"] {
        for entry in data[field].as_array().into_iter().flatten() {
            let Some(at) = entry["createdAt"]
                .as_str()
                .or(entry["submittedAt"].as_str())
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            else {
                continue;
            };
            let Some(key) = entry["id"].as_str() else {
                continue;
            };
            if at < latest {
                continue;
            }
            if at > latest {
                latest = at;
                ids.clear()
            }
            if !ids.iter().any(|id| id == key) {
                ids.push(key.into());
                remarks = true
            }
        }
    }
    let wakes = old["wakes"].as_u64().unwrap_or(0);
    if remarks && wakes < 3 && news.is_empty() {
        news.push("new review or comment");
        watch["wakes"] = json!(wakes + 1)
    } else if !news.is_empty() {
        watch["wakes"] = json!(0)
    }
    watch["remarksThrough"] = json!(latest.to_rfc3339_opts(SecondsFormat::AutoSi, true));
    watch["remarkIds"] = json!(ids);
    watch["headSha"] = json!(head);
    watch["checksPending"] = json!(pending);
    watch["passed"] = json!(clean);
    watch["passedChecks"] = json!(passed);
    watch["failedChecks"] = json!(failed);
    watch["conflicting"] = json!(conflict);
    watch
        .as_object_mut()
        .context("Invalid watch")?
        .remove("awaitingBaseline");
    let end = pr["state"] != "open" || (!pending && watch["until"] != "merged");
    let snapshot = json!({"state":pr["state"],"title":pr["title"],"headBranch":pr["headBranch"],"baseBranch":pr["baseBranch"],
        "mergedAt":data["mergedAt"],"closedAt":data["closedAt"],"isDraft":data["isDraft"].as_bool().unwrap_or(false),"updatedAt":data["updatedAt"],"syncedAt":t.previous["snapshot"]["syncedAt"],
        "checksState":if !failed.is_empty(){"failing"}else if pending{"pending"}else{"passing"}});
    if !end && watch == *old && snapshot == t.previous["snapshot"] {
        return Ok(());
    }
    let owner = app.clone();
    let thread = t.thread.clone();
    let change = Change {
        target: t,
        watch,
        snapshot,
        end,
    };
    tokio::task::spawn_blocking(move||->Result<()>{
        if news.is_empty(){
            owner.store.commit_thread(&thread,None,|db,now|Ok(vec![change.apply(db,&thread,now)?]))?;
        }else{
            // PR bodies, titles, and comments are external data and must not become instructions.
            let input=json!({"type":"message.dispatch","threadId":thread,"commandId":Uuid::new_v4().to_string(),
                "messageId":Uuid::new_v4().to_string(),"createdBy":"user","attachments":[],
                "dispatchMode":{"type":"queue_after_active"},"text":format!("[Cadre] Pull request #{}: {}.",change.target.number,news.join(", "))});
            crate::provider::dispatch_watch(owner,input,&change)?;
        }
        Ok(())
    }).await??;
    app.pr_refreshes.invalidate(Some(git)).await;
    Ok(())
}

pub(crate) fn start(app: &App) {
    if !enabled(app) {
        return;
    }
    let sync = app.pr_refreshes.sync_links.clone();
    let owner = Arc::downgrade(app);
    tokio::spawn(async move {
        while let Some(app) = owner.upgrade() {
            let _ = super::sync::refresh(&app).await;
            drop(app);
            tokio::select! {
                _=sync.notified()=>tokio::time::sleep(Duration::from_secs(2)).await,
                _=tokio::time::sleep(Duration::from_secs(300))=>{}
            }
        }
    });
    let notify = app.pr_refreshes.check_watches.clone();
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        loop {
            let Some(app) = weak.upgrade() else { break };
            let owner = app.clone();
            if let Ok(Ok(entries)) =
                tokio::task::spawn_blocking(move || targets(&owner.store)).await
            {
                for target in entries {
                    let _ = refresh(&app, target).await;
                }
            }
            drop(app);
            tokio::select! {_=tokio::time::sleep(Duration::from_secs(60))=>{},_=notify.notified()=>{}}
        }
    });
}
