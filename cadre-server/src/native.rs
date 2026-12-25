//! Native Antigravity sessions are read-only. A matching planner call and its
//! invoke record must prove ownership before any child transcript is opened.
use crate::{App, detail};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

pub type Profiles = BTreeMap<String, PathBuf>;
pub fn profiles(args: Vec<String>) -> Result<Profiles> {
    let mut profiles = Profiles::new();
    for arg in args {
        let (instance, path) = arg
            .split_once('=')
            .context("Expected instance=/path/to/profile")?;
        let path = Path::new(path);
        ensure!(
            !instance.is_empty()
                && path.is_absolute()
                && path.is_dir()
                && profiles
                    .insert(instance.to_owned(), path.canonicalize()?)
                    .is_none(),
            "Invalid Antigravity profile"
        );
    }
    Ok(profiles)
}

fn managed(root: &Path, rel: &str) -> Option<PathBuf> {
    let file = root.join("antigravity-acp").join(rel);
    let meta = file.symlink_metadata().ok()?;
    if !meta.is_file() || file.canonicalize().ok()? != file {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 {
            return None;
        }
    }
    Some(file)
}
fn native_id(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.bytes().all(|v| v.is_ascii_alphanumeric() || v == b'-')
}

fn varint(data: &mut &[u8]) -> Option<usize> {
    let mut val = 0u64;
    for shift in (0..64).step_by(7) {
        let (&b, tail) = data.split_first()?;
        *data = tail;
        if shift == 63 && b > 1 {
            return None;
        }
        val |= u64::from(b & 127) << shift;
        if b < 128 {
            return usize::try_from(val).ok();
        }
    }
    None
}
fn fields(mut data: &[u8], number: usize) -> Option<Vec<&[u8]>> {
    let mut values = vec![];
    while !data.is_empty() {
        let key = varint(&mut data)?;
        if key < 8 {
            return None;
        }
        let length = match key & 7 {
            0 => {
                varint(&mut data)?;
                continue;
            }
            1 => 8,
            2 => varint(&mut data)?,
            5 => 4,
            _ => return None,
        };
        let (bytes, next) = data.split_at_checked(length)?;
        if key & 7 == 2 && key >> 3 == number {
            if values.len() >= 256 {
                return None;
            }
            values.push(bytes)
        }
        data = next;
    }
    Some(values)
}
fn one(data: &[u8], number: usize) -> Option<&[u8]> {
    let fields = fields(data, number)?;
    let [v] = fields.as_slice() else { return None };
    Some(*v)
}
fn text(data: &[u8], number: usize) -> Option<&str> {
    std::str::from_utf8(one(data, number)?).ok()
}
fn clip(v: &str, limit: usize) -> String {
    v.chars().take(limit).collect()
}

fn transcript(
    root: &Path,
    id: &str,
    prompt: &str,
    uri: Option<&str>,
    cap: u64,
) -> Option<(Vec<Value>, bool)> {
    let path = managed(
        root,
        &format!("brain/{id}/.system_generated/logs/transcript.jsonl"),
    )?;
    if let Some(uri) = uri
        && url::Url::parse(uri).ok()?.to_file_path().ok()? != path
    {
        return None;
    }
    let mut file = File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    let skip = length.saturating_sub(cap);
    file.seek(SeekFrom::Start(skip.saturating_sub(1))).ok()?;
    let mut raw = Vec::new();
    file.take(cap + 1).read_to_end(&mut raw).ok()?;
    let mut steps = vec![];
    for bytes in raw.split(|v| *v == b'\n').skip(usize::from(skip > 0)) {
        if bytes.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_slice::<Value>(bytes) else {
            continue;
        };
        let (Some(index), Some(kind)) = (v["step_index"].as_u64(), v["type"].as_str()) else {
            continue;
        };
        let content = v["content"].as_str().or_else(|| v["error"].as_str());
        if index == 0
            && kind == "SYSTEM_MESSAGE"
            && !prompt.is_empty()
            && content.is_some_and(|s| s.contains(prompt))
        {
            continue;
        }
        let calls = v["tool_calls"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|tool| {
                let name = tool["name"].as_str()?;
                Some(json!({"name":name,"input":clip(&tool["args"].to_string(),1000)}))
            })
            .collect::<Vec<_>>();
        steps.push(json!({"index":index,"type":kind,"status":v["status"].as_str(),"text":content.map(|v|clip(v,4000)),"toolCalls":calls}));
    }
    Some((steps, skip > 0))
}
fn children(root: &Path, session: &str, task: &str) -> Option<Vec<Value>> {
    let (owner, step) = task.rsplit_once(':')?;
    if !native_id(session) || owner != session || !step.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let index = step.parse::<i64>().ok()?;
    let path = managed(root, &format!("conversations/{session}.db"))?;
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .ok()?;
    db.pragma_update(None, "trusted_schema", false).ok()?;
    let tx = db.unchecked_transaction().ok()?;
    let payload:Vec<u8>=tx.query_row("SELECT step_payload FROM steps WHERE idx=?1 AND step_format=0 AND length(step_payload)<=1048576",[index],|row|row.get(0)).ok()?;
    let calls = fields(one(&payload, 20)?, 7)?
        .into_iter()
        .filter(|v| text(v, 2) == Some("invoke_subagent"))
        .collect::<Vec<_>>();
    let [call] = calls.as_slice() else {
        return None;
    };
    let expected = text(call, 1).filter(|v| !v.is_empty())?;
    let mut stmt=tx.prepare("SELECT CASE WHEN length(step_payload)<=1048576 THEN step_payload END FROM steps WHERE step_type=127 AND step_format=0 AND idx>?1 ORDER BY idx LIMIT 200").ok()?;
    let mut cursor = stmt.query([index]).ok()?;
    let mut budget = 8 * 1024 * 1024usize;
    while let Some(row) = cursor.next().ok()? {
        let record: Vec<u8> = row.get(0).ok()?;
        budget = budget.checked_sub(record.len())?;
        let Some(tool) = one(&record, 5).and_then(|meta| one(meta, 4)) else {
            continue;
        };
        if text(tool, 1) != Some(expected) {
            continue;
        }
        let invoke = one(&record, 143)?;
        let launches = fields(invoke, 9)?;
        let results = fields(invoke, 10)?;
        if results.len() != launches.len() || !(1..=16).contains(&results.len()) {
            return None;
        }
        let limit = 262144.min(524288 / results.len() as u64);
        let mut children = vec![];
        for (launch, result) in launches.into_iter().zip(results) {
            let child = text(result, 1).filter(|id| native_id(id))?;
            let role = text(launch, 2).unwrap_or_default();
            let prompt = text(launch, 3).unwrap_or_default();
            let (steps, truncated) = transcript(root, child, prompt, text(result, 2), limit)
                .map(|(steps, truncated)| (json!(steps), truncated))
                .unwrap_or((Value::Null, false));
            children.push(json!({"conversationId":child,"role":role,"prompt":prompt,"steps":steps,"truncated":truncated}));
        }
        return Some(children);
    }
    None
}

pub fn read(app: &App, id: &str) -> Result<Value> {
    let binding = {
        let db = app.store.connection()?;
        let thread = detail::thread(&db, id)?;
        let lineage = &thread["lineage"];
        if thread["creationSource"] != "provider"
            || lineage["relationshipToParent"] != "subagent"
            || thread["forkedFrom"]["type"] != "node"
        {
            return Ok(json!({"children":[]}));
        }
        db.query_row("SELECT s.provider_instance_id, json_extract(s.payload_json,'$.nativeTaskRef.nativeId'),
            coalesce(json_extract(a.payload_json,'$.nativeThreadId'),json_extract(p.payload_json,'$.nativeThreadRef.nativeId'))
            FROM orchestration_v2_projection_subagents s
            JOIN orchestration_v2_projection_runs r ON r.run_id=s.run_id AND r.thread_id=s.thread_id
            JOIN orchestration_v2_projection_provider_threads p ON p.provider_thread_id=r.provider_thread_id AND p.provider_instance_id=s.provider_instance_id AND p.thread_id=s.thread_id
            LEFT JOIN orchestration_v2_projection_run_attempts a ON a.run_id=r.run_id AND a.thread_id=r.thread_id AND a.attempt_id=json_extract(r.payload_json,'$.activeAttemptId')
            WHERE s.thread_id=?1 AND s.subagent_id=?2 AND s.child_thread_id=?3 AND s.origin='provider_native' AND s.driver='antigravity'",
            params![lineage["parentThreadId"].as_str(),thread["forkedFrom"]["nodeId"].as_str(),id],
            |r|Ok((r.get::<_,Option<String>>(0)?,r.get::<_,Option<String>>(1)?,r.get::<_,Option<String>>(2)?))).optional()?
    };
    let data = binding
        .and_then(|(instance, task, root)| {
            children(app.native_profiles.get(&instance?)?, &root?, &task?)
        })
        .unwrap_or_default();
    Ok(json!({"children":data}))
}
