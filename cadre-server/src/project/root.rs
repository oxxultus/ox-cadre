use super::*;
use crate::{command, detail};

// An explicit working directory belongs to the thread. Switching the default must not
// redirect a resumed provider session, terminal or checkpoint into another folder.
pub(super) fn change(
    tx: &Connection,
    input: &mut Value,
    id: &str,
    now: &str,
    command: &str,
) -> Result<Vec<Change>> {
    let current = load(tx, id)?;
    let previous = required(&current, "workspaceRoot")?;
    let next = required(input, "workspaceRoot")?.to_owned();
    if previous == next {
        return Ok(vec![]);
    }
    let path = Path::new(&next);
    let scratch = managed::scratch(tx)?;
    let home = scratch.parent().context("Missing home")?;
    ensure!(
        path.parent().is_some()
            && Path::new(previous) != scratch
            && !home.starts_with(path)
            && (!path.starts_with(home) || path.parent() == Some(home.join("projects").as_path()))
            && !path.iter().any(|part| part.eq_ignore_ascii_case(".git")),
        "Reserved folder"
    );
    ensure!(
        !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM projection_projects
        WHERE deleted_at IS NULL AND project_id<>?1 AND workspace_root=?2)",
            params![id, next],
            |r| r.get::<_, bool>(0)
        )?,
        "Duplicate workspace"
    );
    let mut query=tx.prepare("SELECT thread_id FROM orchestration_v2_projection_threads WHERE project_id=?1 AND deleted_at IS NULL ORDER BY rowid")?;
    let ids = query
        .query_map([id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    ensure!(
        ids.is_empty() || input["expectedWorkspaceRoot"] == previous,
        "Confirm the previous folder"
    );
    let mut changes = Vec::new();
    let mut retain = false;
    for thread_id in ids {
        command::ensure_idle(tx, &thread_id)?;
        let thread = detail::thread(tx, &thread_id)?;
        let target = match thread["worktreePath"].as_str() {
            None => {
                retain = true;
                json!(previous)
            }
            Some(dir) if dir == next => Value::Null,
            Some(dir) => {
                if managed::owned_worktree(tx, previous, dir)?
                    || Path::new(dir).starts_with(previous)
                {
                    retain = true;
                }
                continue;
            }
        };
        changes.push(command::retain_thread_folder(
            tx, thread, target, now, command,
        )?);
    }
    if let Some(change) = changes.last() {
        ensure!(tx.execute("UPDATE orchestration_v2_projection_metadata SET last_sequence=?1,updated_at=?2 WHERE projection_name='thread-projections' AND last_sequence<?1",params![change.sequence,now])?==1,"Projection cursor mismatch");
    }
    let mut folders = extra_folders(input, &current, previous)?;
    let rows = folders.as_array_mut().context("Invalid folders")?;
    rows.retain(|entry| entry["path"] != next && entry["discovered"] != true);
    if retain {
        let name = Path::new(previous)
            .file_name()
            .and_then(|f| f.to_str())
            .unwrap_or("Previous folder");
        rows.push(json!({"path":previous,"name":name.chars().take(64).collect::<String>()}));
    }
    let fields = input.as_object_mut().context("Invalid update")?;
    fields.remove("trackFolders");
    fields.remove("untrackFolders");
    fields.insert("trackedFolders".into(), folders);
    Ok(changes)
}

// Includes archived conversations, which are resumable but absent from the active client list.
pub(crate) fn used_folders(
    db: &Connection,
    id: &str,
    root: &Path,
    folders: &[Value],
) -> Result<std::collections::HashSet<String>> {
    let mut used = std::collections::HashSet::new();
    if folders.is_empty() {
        return Ok(used);
    }
    let mut stmt = db.prepare(
        "SELECT DISTINCT json_extract(t.payload_json,'$.worktreePath') AS cwd,w.source
        FROM orchestration_v2_projection_threads t
        LEFT JOIN cadre_git_worktrees w ON w.path=json_extract(t.payload_json,'$.worktreePath')
        WHERE t.project_id=?1 AND t.deleted_at IS NULL AND cwd IS NOT NULL",
    )?;
    let mut rows = stmt.query([id])?;
    while let Some(row) = rows.next()? {
        let path = row.get::<_, String>(0)?;
        let source = row.get::<_, Option<String>>(1)?;
        let cwd = Path::new(&path);
        if cwd.starts_with(root) || source.as_deref() == root.to_str() {
            continue;
        }
        for tracked in folders {
            let other = required(tracked, "path")?;
            if cwd.starts_with(other) || source.as_deref() == Some(other) {
                used.insert(other.to_owned());
            }
        }
    }
    Ok(used)
}

pub(super) fn check_removed(
    db: &Connection,
    id: &str,
    current: &Value,
    root: &Value,
    folders: &Value,
) -> Result<()> {
    let old = current["trackedFolders"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let kept = folders.as_array().context("Missing folders")?;
    if old
        .iter()
        .all(|item| item["path"] == *root || kept.iter().any(|f| f["path"] == item["path"]))
    {
        return Ok(());
    }
    let used = used_folders(
        db,
        id,
        Path::new(root.as_str().context("Missing folder")?),
        old,
    )?;
    ensure!(
        used.iter()
            .all(|path| kept.iter().any(|f| f["path"] == *path)),
        "Folder in use by previous threads"
    );
    Ok(())
}
