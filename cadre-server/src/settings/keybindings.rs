use super::*;
use serde::Deserialize;
use std::sync::LazyLock;

// The client contract test checks this static snapshot against both TypeScript exports.
#[derive(Deserialize)]
struct Catalog {
    defaults: Vec<Value>,
    commands: Vec<String>,
}
static CATALOG: LazyLock<Catalog> =
    LazyLock::new(|| serde_json::from_str(include_str!("keybindings.json")).unwrap());

struct Condition<'a>(&'a str);
impl Condition<'_> {
    fn eat(&mut self, token: &str) -> bool {
        self.0 = self.0.trim_start();
        if let Some(rest) = self.0.strip_prefix(token) {
            self.0 = rest;
            true
        } else {
            false
        }
    }
    fn parse(&mut self, min: u8, depth: u8) -> Result<Value> {
        ensure!(depth <= 64, "Condition too deep");
        let mut left = if self.eat("!") {
            json!({"type":"not","node":self.parse(3,depth+1)?})
        } else if self.eat("(") {
            let node = self.parse(1, depth + 1)?;
            ensure!(self.eat(")"), "Unclosed condition");
            node
        } else {
            ensure!(
                self.0
                    .starts_with(|c: char| c.is_ascii_alphabetic() || c == '_'),
                "Missing identifier"
            );
            let end = self
                .0
                .find(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '.' | '-'))
                .unwrap_or(self.0.len());
            let (name, rest) = self.0.split_at(end);
            self.0 = rest;
            json!({"type":"identifier","name":name})
        };
        loop {
            let (op, priority) = if min <= 2 && self.eat("&&") {
                ("and", 2)
            } else if min <= 1 && self.eat("||") {
                ("or", 1)
            } else {
                break;
            };
            left = json!({"type":op,"left":left,"right":self.parse(priority+1,depth+1)?});
        }
        Ok(left)
    }
}

fn rule(input: &Value) -> Result<Value> {
    let command = required(input, "command")?;
    let script = command
        .strip_prefix("script.")
        .and_then(|s| s.strip_suffix(".run"))
        .is_some_and(|s| {
            (1..=24).contains(&s.len())
                && !s.starts_with('-')
                && s.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        });
    ensure!(
        script || CATALOG.commands.iter().any(|s| s == command),
        "Invalid command"
    );
    let key = required(input, "key")?;
    ensure!(key.encode_utf16().count() <= 64, "Invalid key");
    let mut value = json!({"key":key,"command":command});
    if input.get("when").is_some() {
        let when = required(input, "when")?;
        ensure!(when.encode_utf16().count() <= 256, "Bad condition");
        value["when"] = json!(when);
    }
    Ok(value)
}

fn resolve(input: &Value) -> Result<Value> {
    let mut shortcut =
        json!({"metaKey":false,"ctrlKey":false,"shiftKey":false,"altKey":false,"modKey":false});
    let raw = required(input, "key")?.to_lowercase();
    let mut tokens: Vec<_> = raw.split('+').map(str::trim).collect();
    if tokens.ends_with(&["", ""]) {
        tokens.truncate(tokens.len() - 2);
        tokens.push("+");
    }
    for token in tokens {
        let modifier = match token {
            "cmd" | "meta" => "metaKey",
            "ctrl" | "control" => "ctrlKey",
            "shift" => "shiftKey",
            "alt" | "option" => "altKey",
            "mod" => "modKey",
            key => {
                ensure!(
                    !key.is_empty()
                        && !key.contains(char::is_whitespace)
                        && shortcut["key"].is_null(),
                    "Invalid shortcut"
                );
                shortcut["key"] = json!(match key {
                    "space" => " ",
                    "esc" => "escape",
                    _ => key,
                });
                continue;
            }
        };
        shortcut[modifier] = json!(true);
    }
    ensure!(!shortcut["key"].is_null(), "Missing key");
    let mut result = json!({"command":input["command"],"shortcut":shortcut});
    if let Some(when) = input["when"].as_str() {
        let mut condition = Condition(when);
        result["whenAst"] = condition.parse(1, 0)?;
        ensure!(condition.0.trim().is_empty(), "Invalid condition");
    }
    Ok(result)
}

pub(super) fn compile(custom: &[Value]) -> Result<Value> {
    ensure!(custom.len() <= 256, "Too many shortcuts");
    for item in custom {
        ensure!(rule(item)? == *item, "Invalid rule");
    }
    let mut list = CATALOG
        .defaults
        .iter()
        .filter(|d| !custom.iter().any(|r| r["command"] == d["command"]))
        .chain(custom)
        .map(resolve)
        .collect::<Result<Vec<_>>>()?;
    list.drain(..list.len().saturating_sub(256));
    Ok(Value::Array(list))
}

pub(super) fn edit(current: &[Value], input: &Value, remove: bool) -> Result<Vec<Value>> {
    let target = rule(input)?;
    let replace = input.get("replace").map(rule).transpose()?;
    let retain = |r: &&Value| **r != target && replace.as_ref() != Some(*r);
    let mut next = current.iter().filter(retain).cloned().collect::<Vec<_>>();
    if !remove {
        if !current.iter().any(|r| r["command"] == target["command"]) {
            next.extend(
                CATALOG
                    .defaults
                    .iter()
                    .filter(retain)
                    .filter(|r| r["command"] == target["command"])
                    .cloned(),
            );
        }
        next.push(target);
    }
    Ok(next)
}
