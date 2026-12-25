use super::*;

fn reference(db: &Connection, thread: &str, ordinal: u64) -> Result<(String, String, String, u64)> {
    let (scope,root,reference,n):(String,String,String,u64)=db.query_row(
        "SELECT s.scope_id,json_extract(s.payload_json,'$.cwd'),json_extract(c.payload_json,'$.ref'),c.ordinal_within_scope
         FROM orchestration_v2_projection_checkpoints c JOIN orchestration_v2_projection_checkpoint_scopes s
         ON c.scope_id=s.scope_id AND c.thread_id=s.thread_id
         JOIN orchestration_v2_projection_runs r ON r.thread_id=c.thread_id AND r.run_id=c.run_id
         WHERE r.status!='rolled_back' AND c.thread_id=?1 AND c.app_run_ordinal=?2 AND c.status='ready' AND s.kind='root_run'
         AND c.run_id IS NOT NULL ORDER BY c.captured_at DESC LIMIT 1",params![thread,ordinal],
         |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
    Ok((scope, root, reference, n))
}
pub(super) fn range(
    db: &Connection,
    thread: &str,
    from: u64,
    to: u64,
) -> Result<(String, String, String)> {
    let (scope, root, end, n) = reference(db, thread, to)?;
    let start = if from == 0 || from + 1 == to {
        let baseline = if from == 0 {
            let (s, path, _, _) = reference(db, thread, 1)?;
            ensure!(path == root, "Workspace changed");
            s
        } else {
            scope
        };
        let parent = if from == 0 {
            0
        } else {
            n.checked_sub(1).context("Missing parent")?
        };
        db.query_row(
            "SELECT json_extract(payload_json,'$.ref') FROM orchestration_v2_projection_checkpoints
          WHERE thread_id=?1 AND scope_id=?2 AND ordinal_within_scope=?3 AND status='ready'",
            params![thread, baseline, parent],
            |r| r.get::<_, String>(0),
        )?
    } else {
        let (_, path, start, _) = reference(db, thread, from)?;
        ensure!(root == path, "Workspace changed");
        start
    };
    Ok((root, start, end))
}

struct Comparison {
    root: String,
    refs: Option<(String, String)>,
    repository: Option<(String, String)>,
}

fn comparisons(db: &Connection, thread: &str, from: u64, to: u64) -> Result<Vec<Comparison>> {
    let missing:Option<String>=db.query_row(
        "SELECT json_extract(s.payload_json,'$.cwd') FROM orchestration_v2_projection_checkpoints c
         JOIN orchestration_v2_projection_checkpoint_scopes s USING (thread_id,scope_id)
         JOIN orchestration_v2_projection_runs r ON r.thread_id=c.thread_id AND r.run_id=c.run_id
         WHERE c.thread_id=?1 AND c.app_run_ordinal=?2 AND c.status='missing' AND s.kind='root_run' AND r.status!='rolled_back'",
        params![thread,to],|r|r.get(0)).optional()?;
    let mut result = vec![if let Some(root) = missing {
        Comparison {
            root,
            refs: None,
            repository: None,
        }
    } else {
        let (root, start, end) = range(db, thread, from, to)?;
        Comparison {
            root,
            refs: Some((start, end)),
            repository: None,
        }
    }];
    // An imported T3 scope can span many turns. Cadre gives each capture a fresh
    // pair of refs. Compare the first baseline and last changed turn per checkout.
    let mut q=db.prepare("WITH items AS (
        SELECT s.scope_id,json_extract(s.payload_json,'$.cwd') AS path,
        json_extract(s.payload_json,'$.repositoryPath') AS source,json_extract(s.payload_json,'$.label') AS label,
        c.ordinal_within_scope AS n,c.run_id,json_extract(c.payload_json,'$.ref') AS ref
        FROM orchestration_v2_projection_checkpoint_scopes s JOIN orchestration_v2_projection_checkpoints c USING(thread_id,scope_id)
        LEFT JOIN orchestration_v2_projection_runs r ON r.thread_id=c.thread_id AND r.run_id=c.run_id
        WHERE s.thread_id=?1 AND json_extract(s.payload_json,'$.repositoryPath') IS NOT NULL
        AND c.status='ready' AND c.ordinal_within_scope BETWEEN ?2 AND ?3 AND r.status IS NOT 'rolled_back'
    ), spans AS (
        SELECT scope_id,min(n) AS a,max(n) FILTER (WHERE run_id IS NOT NULL) AS b
        FROM items GROUP BY scope_id HAVING b>a
    )
    SELECT i.path,i.source,i.label,i.ref,j.ref FROM spans
    JOIN items i ON i.scope_id=spans.scope_id AND i.n=spans.a
    JOIN items j ON j.scope_id=spans.scope_id AND j.n=spans.b
    ORDER BY spans.a,spans.b,i.source")?;
    let mut rows = q.query(params![thread, from, to])?;
    while let Some(row) = rows.next()? {
        let root: String = row.get(0)?;
        let source: String = row.get(1)?;
        let end: String = row.get(4)?;
        if let Some((_, prev)) = result
            .iter_mut()
            .find(|c| {
                c.root == root
                    && c.repository
                        .as_ref()
                        .is_some_and(|(path, _)| path == &source)
            })
            .and_then(|c| c.refs.as_mut())
        {
            *prev = end;
            continue;
        }
        let label = row.get::<_, Option<String>>(2)?.unwrap_or_else(|| {
            Path::new(&root)
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        });
        ensure!(result.len() <= 128, "Too many repositories");
        result.push(Comparison {
            root,
            refs: Some((row.get(3)?, end)),
            repository: Some((source, label)),
        });
    }
    Ok(result)
}

fn relative_path(base: &Path, path: &Path) -> Result<String> {
    let shared = base
        .ancestors()
        .find(|dir| path.starts_with(dir))
        .context("Different workspace volumes")?;
    let mut parts = vec![".."; base.strip_prefix(shared)?.iter().count()];
    for component in path.strip_prefix(shared)? {
        parts.push(component.to_str().context("Invalid repository path")?);
    }
    Ok(parts.join("/"))
}

const TRUNCATED: &str = "\n\n[truncated]";

async fn patch(
    app: &App,
    item: &Comparison,
    ignore_whitespace: bool,
    limit: usize,
) -> Result<String> {
    let (cwd, _) = registered(app, &item.root).await?;
    ensure!(cwd == Path::new(&item.root), "Workspace changed");
    let Some((start, end)) = &item.refs else {
        return Ok(String::new());
    };
    for name in [start, end] {
        ensure!(
            name.len() <= 512
                && (name.starts_with("refs/cadre/checkpoints/")
                    || name.starts_with("refs/t3/orchestration-v2/checkpoints/")
                    || name.starts_with("refs/t3/checkpoints/"))
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_/=".contains(&b)),
            "Invalid checkpoint ref"
        );
    }
    let git = app.git.as_ref().context("Git unavailable")?;
    let _access = git.access.read().await;
    let mut args = vec!["diff", "--no-ext-diff", "--no-textconv", "--no-color"];
    if ignore_whitespace {
        args.push("--ignore-all-space")
    }
    args.extend([start.as_str(), end.as_str(), "--"]);
    let (ok, bytes) = git
        .read_output(&cwd, &args, false, limit, None, true)
        .await?;
    ensure!(ok, "Diff unavailable");
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if text.len() > limit {
        text.truncate(text.floor_char_boundary(limit.saturating_sub(TRUNCATED.len())));
        text.push_str(TRUNCATED);
    }
    Ok(text)
}

pub(in crate::git) async fn diff(app: &App, method: &str, input: &Value) -> Result<Value> {
    let thread = required(input, "threadId")?;
    let from = if method == "orchestration.getFullThreadDiff" {
        0
    } else {
        input["fromTurnCount"].as_u64().context("Invalid start")?
    };
    let to = input["toTurnCount"].as_u64().context("Invalid end")?;
    ensure!(from <= to, "Invalid range");
    let mut result = json!({"threadId":thread,"fromTurnCount":from,"toTurnCount":to,"diff":""});
    if from == to {
        return Ok(result);
    }
    let owner = app.clone();
    let id = thread.to_owned();
    let comparisons = tokio::task::spawn_blocking(move || {
        comparisons(&*owner.store.connection()?, &id, from, to)
    })
    .await??;
    let mut remaining = 2 * 1024 * 1024;
    let mut rows = Vec::new();
    for item in &comparisons {
        let diff = match patch(app, item, input["ignoreWhitespace"] != false, remaining).await {
            Ok(diff) => diff,
            // A detached or removed repository does not invalidate the root patch.
            Err(_) if item.repository.is_some() => continue,
            Err(error) => return Err(error),
        };
        let truncated = diff.ends_with(TRUNCATED);
        remaining = remaining.saturating_sub(diff.len());
        if let Some((source, label)) = &item.repository {
            if !diff.is_empty() {
                let path = relative_path(Path::new(&comparisons[0].root), Path::new(&item.root))?;
                rows.push(
                    json!({"repositoryPath":source,"name":label,"relativePath":path,"diff":diff}),
                );
            }
        } else {
            result["diff"] = json!(diff);
        }
        if truncated {
            break;
        }
    }
    if comparisons.len() > 1 {
        result["repositories"] = Value::Array(rows);
    }
    ensure!(
        serde_json::to_vec(&result)?.len() < 4 * 1024 * 1024 - 1024,
        "Diff exceeds wire budget"
    );
    Ok(result)
}
