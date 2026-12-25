use super::*;
use regex::RegexBuilder;
use std::collections::{BTreeSet, HashSet};
use walkdir::WalkDir;

const FILES: usize = 50_000;
const MAX_OUTPUT: usize = 2 * 1024 * 1024;

pub(super) fn run(root: &Path, tag: &str, input: &Value, git: Option<&str>) -> Result<Value> {
    let query = input["query"].as_str().unwrap_or_default();
    ensure!(query.encode_utf16().count() <= 256, "Invalid query");
    let filter = query.to_lowercase();
    let mut truncated = false;
    if tag == "projects.listEntries" {
        let dir = match input.get("directoryPath").and_then(Value::as_str) {
            Some(raw) if !raw.is_empty() && raw != "." => root.join(relative(raw)?),
            _ => root.to_owned(),
        };
        ensure!(dir.canonicalize()? == dir, "Linked directory");
        let ignored: HashSet<_> = git
            .unwrap_or("")
            .split_terminator('\0')
            .map(|p| p.trim_end_matches('/'))
            .collect();
        let mut values = Vec::new();
        let mut size = 0;
        for file in fs::read_dir(dir)? {
            let file = file?;
            let ty = file.file_type()?;
            let full = file.path();
            let Some(path) = full.strip_prefix(root)?.to_str() else {
                continue;
            };
            if !(ty.is_file() || ty.is_dir()) || relative(path).is_err() {
                continue;
            }
            let kind = if ty.is_dir() { "directory" } else { "file" };
            let item = json!({"kind":kind,"path":path,"ignored":ignored.contains(path)});
            size += item.to_string().len();
            if values.len() >= 4096 || size > MAX_OUTPUT {
                truncated = true;
                break;
            }
            values.push((ty.is_file(), path.to_lowercase(), item));
        }
        values.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let entries = values
            .into_iter()
            .map(|(_, _, item)| item)
            .collect::<Vec<_>>();
        return Ok(json!({"entries":entries,"truncated":truncated}));
    }
    if tag == "projects.listIgnoredFiles" {
        let mut files = Vec::new();
        let mut size = 0;
        for path in git.unwrap_or("").split_terminator('\0') {
            if !path.to_lowercase().contains(&filter) || relative(path).is_err() {
                continue;
            }
            let full = root.join(path);
            if !full.canonicalize().is_ok_and(|p| p == full) {
                continue;
            }
            let Ok(meta) = full.symlink_metadata() else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let item = json!({"path":path,"byteLength":meta.len()});
            size += item.to_string().len();
            if files.len() >= 4096 || size > MAX_OUTPUT {
                truncated = true;
                break;
            }
            files.push(item);
        }
        return Ok(json!({"files":files,"truncated":truncated}));
    }
    let limit = input["limit"]
        .as_u64()
        .filter(|v| *v > 0)
        .context("Missing limit")? as usize;
    let mut paths = BTreeSet::new();
    if let Some(files) = git {
        for raw in files.split_terminator('\0') {
            if paths.len() >= FILES {
                truncated = true;
                break;
            }
            let Ok(path) = relative(raw) else {
                continue;
            };
            paths.insert((path.to_owned(), false));
            if tag == "projects.searchEntries" {
                for dir in path
                    .ancestors()
                    .skip(1)
                    .filter(|p| !p.as_os_str().is_empty())
                {
                    if !paths.insert((dir.to_owned(), true)) {
                        break;
                    }
                }
            }
        }
    } else {
        let walk = WalkDir::new(root)
            .min_depth(1)
            .max_depth(64)
            .into_iter()
            .filter_entry(|entry| {
                !entry.file_type().is_symlink()
                    && !matches!(
                        entry.file_name().to_str(),
                        Some(".git" | "node_modules" | "target" | ".cache")
                    )
            });
        for row in walk.flatten() {
            if paths.len() >= FILES {
                truncated = true;
                break;
            }
            if row.file_type().is_dir() || row.file_type().is_file() {
                let path = row.path().strip_prefix(root)?;
                if path.to_str().is_some_and(|s| relative(s).is_ok()) {
                    paths.insert((path.to_owned(), row.file_type().is_dir()));
                }
            }
        }
    }
    if tag == "projects.searchEntries" {
        ensure!(limit <= 200, "Search limit");
        let mut entries = Vec::new();
        for (path, dir) in paths {
            let kind = if dir { "directory" } else { "file" };
            if input.get("kind").is_some_and(|k| k != kind)
                || (input["imageOnly"] == true && (dir || image_type(&path).is_none()))
            {
                continue;
            }
            let key = path.to_string_lossy().to_lowercase();
            if !key.contains(&filter) {
                continue;
            }
            let title = name(&path).to_lowercase();
            let rank = if title == filter {
                0
            } else if title.starts_with(&filter) {
                1
            } else if title.contains(&filter) {
                2
            } else {
                3
            };
            entries.push((rank, key, path, kind));
        }
        entries.sort_unstable();
        truncated |= entries.len() > limit;
        let entries = entries
            .into_iter()
            .take(limit)
            .map(|(_, _, path, kind)| json!({"path":path,"kind":kind}))
            .collect::<Vec<_>>();
        return Ok(json!({"entries":entries,"truncated":truncated}));
    }
    ensure!(!query.is_empty() && limit <= 500, "Invalid content search");
    let build = |source: &str| {
        RegexBuilder::new(source)
            .case_insensitive(input["caseSensitive"] != true)
            .size_limit(2 * 1024 * 1024)
            .build()
    };
    let mut result = json!({});
    let pattern = if input["useRegex"] == true {
        match build(query) {
            Ok(pattern) => pattern,
            Err(_) => {
                result["regexFallbackError"] =
                    json!("Invalid or unsupported regular expression. Showing literal matches.");
                build(&regex::escape(query))?
            }
        }
    } else {
        build(&regex::escape(query))?
    };
    let mut matches = Vec::new();
    let mut scanned = 0;
    let mut size = 0;
    let word = |c: char| c == '_' || c.is_alphanumeric();
    'files: for (path, dir) in paths {
        if dir {
            continue;
        }
        let Ok(text) = text::search_text(root, &path) else {
            continue;
        };
        scanned += text.len();
        if scanned > 64 * 1024 * 1024 {
            truncated = true;
            break;
        }
        for (i, line) in text.lines().enumerate() {
            if line.len() > 16384 {
                truncated = true;
                continue;
            }
            let mut ranges = Vec::new();
            let (mut last, mut end) = (0, 0);
            for m in pattern.find_iter(line).filter(|m| !m.is_empty()) {
                if input["wholeWord"] == true
                    && (line[..m.start()].chars().next_back().is_some_and(word)
                        || line[m.end()..].chars().next().is_some_and(word))
                {
                    continue;
                }
                if ranges.len() >= 256 {
                    truncated = true;
                    break;
                }
                // Client offsets count UTF-16 code units, while regex reports UTF-8 byte offsets.
                let start = end + line[last..m.start()].encode_utf16().count();
                end = start + m.as_str().encode_utf16().count();
                last = m.end();
                ranges.push(json!({"start":start,"end":end}));
            }
            if ranges.is_empty() {
                continue;
            }
            let row = json!({"path":path,"lineNumber":i+1,"lineContent":line,"matchRanges":ranges});
            size += row.to_string().len();
            if matches.len() >= limit || size > MAX_OUTPUT {
                truncated = true;
                break 'files;
            }
            matches.push(row);
        }
    }
    result["matches"] = Value::Array(matches);
    result["truncated"] = json!(truncated);
    Ok(result)
}
