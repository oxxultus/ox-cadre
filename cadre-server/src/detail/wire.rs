//! Opt-in encodings shared by HTTP history and WebSocket snapshots.
use serde_json::{Value, json};
use std::collections::HashMap;

#[derive(Clone, Copy, Default)]
pub(crate) struct Options {
    pub bodies: bool,
    pub visible: bool,
    pub ids: bool,
}

// Don't hide output used by cards, inline renders or the command failure heuristic.
pub(crate) fn defer_output(item: &mut Value) -> bool {
    if !matches!(
        item["status"].as_str(),
        Some("completed" | "failed" | "interrupted")
    ) {
        return false;
    }
    let output = &item["output"];
    let omit = match item["type"].as_str() {
        Some("command_execution") => {
            item["exitCode"].is_i64() && output.as_str().is_some_and(|s| !s.is_empty())
        }
        Some("dynamic_tool") if item["viewedImagePath"].is_null() => {
            let tool = item["toolName"].as_str().unwrap_or_default();
            ![
                "html_render",
                "send_to_user",
                "preview_recording_stop",
                "code_mode",
            ]
            .iter()
            .any(|name| tool.ends_with(name))
                && !tool.contains("t3_thread")
                && (output.as_str().is_some_and(|s| s.len() > 4096)
                    || output.as_array().is_some_and(|blocks| {
                        blocks
                            .iter()
                            .all(|b| matches!(b["type"].as_str(), Some("text" | "image")))
                            && blocks.iter().any(|b| {
                                b["text"]
                                    .as_str()
                                    .or_else(|| b["data"].as_str())
                                    .is_some_and(|s| s.len() > 4096)
                            })
                    }))
        }
        _ => false,
    };
    if !omit {
        return false;
    }
    let fields = item.as_object_mut().unwrap();
    fields.remove("output");
    fields.insert("outputOmitted".into(), Value::Bool(true));
    true
}

impl Options {
    pub(super) fn encode(self, page: &mut Value) {
        if self.visible && page["projection"].is_object() {
            let p = &mut page["projection"];
            let local = p["visibleTurnItems"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|row| row["visibility"] == "local")
                .map(|row| &row["item"]);
            let items = p["turnItems"].as_array().unwrap();
            let count = local.clone().count();
            // The decoder prepends the visible rows. A hidden row in the middle
            // would change the order, so only omit an exact prefix.
            if count > 0 && local.eq(items.iter().take(count)) {
                p["turnItems"].as_array_mut().unwrap().drain(..count);
                page["turnItemsOmitLocalVisible"] = json!(true);
            }
        }
        if self.ids {
            let mut table = IdTable::default();
            let records = if page["projection"].is_object() {
                &mut page["projection"]
            } else {
                &mut *page
            };
            for field in records.as_object_mut().unwrap().values_mut() {
                match field {
                    Value::Array(rows) => rows.iter_mut().for_each(|row| table.record(row)),
                    Value::Object(_) => table.record(field),
                    _ => {}
                }
            }
            page["ids"] = Value::Array(table.ids);
        }
    }
}

// Match orchestrationV2IdTable.ts exactly. Nested tool inputs and output are opaque.
#[derive(Default)]
struct IdTable {
    index: HashMap<Value, usize>,
    ids: Vec<Value>,
}
impl IdTable {
    fn intern(&mut self, value: &mut Value) {
        if value.is_string() || value.is_number() {
            let pos = self.index.entry(value.take()).or_insert_with_key(|key| {
                self.ids.push(key.clone());
                self.ids.len() - 1
            });
            *value = Value::from(*pos);
        }
    }
    fn record(&mut self, record: &mut Value) {
        let Some(fields) = record.as_object_mut() else {
            return;
        };
        for (key, value) in fields {
            if key == "id" || key.ends_with("Id") {
                self.intern(value);
            } else if key.ends_with("Ids")
                && let Some(values) = value.as_array_mut()
            {
                values.iter_mut().for_each(|v| self.intern(v));
            } else if key == "item" {
                self.record(value);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_snapshots_restore_only_visible_prefixes_and_keep_opaque_ids() {
        let mut item = json!({"id":"item","threadId":"t","type":"command_execution","output":"hello","exitCode":0,"status":"running","input":{"id":"private"}});
        assert!(!defer_output(&mut item));
        item["status"] = json!("completed");
        assert!(defer_output(&mut item));
        assert!(item.get("output").is_none() && item["outputOmitted"] == true);
        let mut page = json!({"projection":{"turnItems":[item,{"id":"hidden"}],"visibleTurnItems":[{"visibility":"local","sourceItemId":"item","item":item}]}});
        let mut hidden_first = page.clone();
        hidden_first["projection"]["turnItems"]
            .as_array_mut()
            .unwrap()
            .reverse();
        let options = Options {
            bodies: true,
            ids: true,
            visible: true,
        };
        options.encode(&mut hidden_first);
        assert!(hidden_first.get("turnItemsOmitLocalVisible").is_none());
        options.encode(&mut page);
        let row = &page["projection"]["visibleTurnItems"][0];
        assert_eq!(row["item"]["id"], row["sourceItemId"]);
        assert_eq!(
            page["ids"][row["sourceItemId"].as_u64().unwrap() as usize],
            "item"
        );
        assert_eq!(row["item"]["input"]["id"], "private");
        assert_eq!(page["turnItemsOmitLocalVisible"], true);
        assert_eq!(page["projection"]["turnItems"].as_array().unwrap().len(), 1);
        let mut rich = json!({"type":"dynamic_tool","status":"completed","toolName":"html_render","output":{"htmlRender":{"attachmentId":"abc"}}});
        assert!(!defer_output(&mut rich));
    }
}
