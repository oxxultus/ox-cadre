use anyhow::{Result, ensure};
use regex::{Regex, RegexBuilder};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::LazyLock};

pub(super) fn pattern(query: &str) -> Result<Regex> {
    ensure!(query.encode_utf16().count() <= 200, "Query too long");
    Ok(RegexBuilder::new(&regex::escape(query))
        .case_insensitive(true)
        .build()?)
}

// Withhold the credential before matching, including JSON-escaped webhook URLs.
static WEBHOOK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(/(?:v1\\*/hooks\\*/[0-9a-f]{16}|api\\*/hooks)\\*/[^/\s"'\\]+\\*/)(?:[A-Za-z0-9_-]|%[\da-fA-F]{2})+"#).unwrap()
});

fn snippet(text: &str, offset: usize) -> String {
    let begin = text[..offset]
        .char_indices()
        .rev()
        .nth(63)
        .map_or(0, |(i, _)| i);
    let mut len = 0;
    text[begin..]
        .chars()
        .take_while(|c| {
            len += c.len_utf16();
            len <= 240
        })
        .collect()
}

pub(super) fn find(
    db: &rusqlite::Connection,
    query: &str,
    limit: u64,
    projects: Option<String>,
) -> Result<Value> {
    let phrase = pattern(query)?;
    let words = query
        .split_whitespace()
        .map(pattern)
        .collect::<Result<Vec<_>>>()?;
    let mut hits = HashMap::<String, (u32, usize, Value)>::new();
    let mut stmt=db.prepare("SELECT m.thread_id, t.project_id, m.message_id, m.role,m.created_at,
        coalesce(m.search_text,json_extract(m.payload_json,'$.text'),'')
        FROM orchestration_v2_projection_messages m
        JOIN orchestration_v2_projection_threads t ON t.thread_id=m.thread_id
        JOIN projection_projects p ON p.project_id=t.project_id
        WHERE m.role IN ('user','assistant') AND t.archived_at IS NULL AND t.deleted_at IS NULL
        AND p.deleted_at IS NULL AND json_extract(t.payload_json,'$.lineage.relationshipToParent') IS NOT 'subagent'
        AND json_extract(t.payload_json,'$.lineage.sideChat') IS NOT 1
        AND json_extract(t.payload_json,'$.lineage.workflowStep') IS NOT 1
        AND json_type(t.payload_json,'$.delegatedFrom') IS NOT 'object'
        AND json_extract(t.payload_json,'$.handoff.state') IS NOT 'departed'
        AND (?1 IS NULL OR p.project_id IN (SELECT value FROM json_each(?1)))
        ORDER BY m.rowid DESC LIMIT 4096")?;
    let mut rows = stmt.query([projects])?;
    let mut bytes = 0;
    let mut order = 0;
    while let Some(row) = rows.next()? {
        let raw = row.get_ref(5)?.as_str()?;
        bytes += raw.len();
        if bytes > 16 * 1024 * 1024 {
            break;
        }
        let text = WEBHOOK.replace_all(raw, "$1[withheld]");
        let (score, offset) = if let Some(found) = phrase.find(&text) {
            let word = |c: char| c == '_' || c.is_alphanumeric();
            let left = text[..found.start()].chars().next_back().is_some_and(word);
            let right = text[found.end()..].chars().next().is_some_and(word);
            let score = if left {
                30
            } else if right {
                80
            } else {
                100
            };
            (score + if words.len() > 1 { 25 } else { 0 }, found.start())
        } else if words.len() > 1 && words.iter().all(|w| w.is_match(&text)) {
            (30, words[0].find(&text).unwrap().start())
        } else {
            continue;
        };
        order += 1;
        let id: String = row.get(0)?;
        if let Some((best, _, value)) = hits.get_mut(&id)
            && *best >= score
        {
            if *best == score {
                value["hits"] = json!(value["hits"].as_u64().unwrap() + 1);
            }
            continue;
        }
        let hit = json!({"threadId":id,"projectId":row.get::<_,String>(1)?,"messageId":row.get::<_,String>(2)?,
            "source":row.get::<_,String>(3)?,"messageCreatedAt":row.get::<_,String>(4)?,
            "snippet":snippet(&text,offset),"quality":score as f64/100.0,"hits":1});
        hits.insert(id, (score, order, hit));
    }
    let mut ranked: Vec<_> = hits.into_values().collect();
    ranked.sort_unstable_by_key(|(score, order, _)| (std::cmp::Reverse(*score), *order));
    let matches: Vec<_> = ranked
        .into_iter()
        .take(limit as usize)
        .map(|(_, _, hit)| hit)
        .collect();
    Ok(json!({"matches":matches}))
}
