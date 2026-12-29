use super::*;
use crate::{App, command::required, turn::delegation};
use std::time::Duration;
mod html;

pub(crate) fn schemas(available: bool, items: &mut Vec<Value>) {
    let text = json!({"type":"string"});
    let flag = json!({"type":"boolean"});
    let number = json!({"type":"integer"});
    let mut add = |name: &str, description: &str, mut fields: Value, required: &[&str]| {
        if name.starts_with("preview_") && name != "preview_open" || name == "t3_preview_close" {
            fields["tabId"] = text.clone();
        }
        items.push(json!({"name":name,"description":description,"inputSchema":{"type":"object","properties":fields,"required":required,"additionalProperties":false}}));
    };
    add(
        "html_render",
        "Show a self-contained HTML page in this conversation. Supply inline html or a file path inside the current workspace.",
        json!({"title":text,"height":number,"html":text,"path":text}),
        &["title", "height"],
    );
    if !available {
        return;
    }
    add(
        "html_preview",
        "Check inline html or a workspace file before displaying it. Returns a PNG and the content height.",
        json!({"width":number,"appearance":{"enum":["dark","light"]},"html":text,"path":text}),
        &[],
    );
    add(
        "t3_preview_list",
        "List preview tabs for this thread. Only server tabs can be automated.",
        json!({"cursor":number,"limit":number}),
        &[],
    );
    add(
        "preview_recording_start",
        "Start a silent recording of this server browser tab.",
        json!({}),
        &[],
    );
    add(
        "preview_recording_stop",
        "Stop the recording and return its local WebM file, up to 50 MiB.",
        json!({}),
        &[],
    );
    add(
        "preview_status",
        "List server browser tabs belonging to this thread.",
        json!({}),
        &[],
    );
    add(
        "preview_open",
        "Open a fresh browser tab in this thread. Use its tabId for later calls.",
        json!({"url":text,"show":flag,"target":{"type":"object"}}),
        &[],
    );
    add(
        "t3_preview_close",
        "Close one server browser tab in this thread.",
        json!({}),
        &["tabId"],
    );
    add(
        "preview_navigate",
        "Navigate to an HTTP or HTTPS URL.",
        json!({"url":text,"target":{"type":"object"},"readiness":text,"timeoutMs":number}),
        &[],
    );
    add(
        "preview_snapshot",
        "Read visible text and controls with CSS selectors. Set includeImage for a PNG.",
        json!({"includeImage":flag}),
        &[],
    );
    add(
        "preview_act",
        "Interact with a control by selector or locator. For type supply text, for press supply key.",
        json!({"action":{"enum":["click","type","press","hover","select","scroll","drag"]},"selector":text,"locator":{"type":"object"},"text":text,"key":text,"clear":flag,"deltaX":number,"deltaY":number,"values":{"type":"array","items":text},"source":{"type":"object"},"target":{"type":"object"},"button":text,"clickCount":number}),
        &["action"],
    );
    add(
        "preview_evaluate",
        "Evaluate a JavaScript expression in this page.",
        json!({"expression":text,"awaitPromise":flag}),
        &["expression"],
    );
    add(
        "preview_wait_for",
        "Wait for visible text, a selector or a URL fragment.",
        json!({"selector":text,"locator":{"type":"object"},"text":text,"urlIncludes":text,"timeoutMs":number}),
        &[],
    );
    add(
        "preview_resize",
        "Set the viewport width and height in CSS pixels.",
        json!({"width":number,"height":number}),
        &["width", "height"],
    );
    add(
        "preview_set_appearance",
        "Set the preferred color scheme.",
        json!({"colorScheme":{"enum":["system","dark","light"]}}),
        &["colorScheme"],
    );
    add(
        "preview_dialog",
        "Respond to the active JavaScript dialog.",
        json!({"accept":flag,"promptText":text}),
        &["accept"],
    );
}

fn address(input: &Value) -> Result<Option<String>> {
    let target = &input["target"];
    let raw = if target["kind"] == "environment-port" {
        let port = target["port"]
            .as_u64()
            .filter(|p| (1..=65535).contains(p))
            .context("Invalid port")?;
        let protocol = if target["protocol"] == "https" {
            "https"
        } else {
            "http"
        };
        let path = target["path"].as_str().unwrap_or("/");
        ensure!(path.starts_with('/'), "Invalid path");
        format!("{protocol}://127.0.0.1:{port}{path}")
    } else if let Some(s) = input["url"].as_str().or_else(|| target["url"].as_str()) {
        s.to_owned()
    } else {
        return Ok(None);
    };
    Ok(Some(url(&raw).map_err(|_| anyhow::anyhow!("Invalid URL"))?))
}

pub(crate) async fn call(
    app: &App,
    thread: &str,
    run: &str,
    name: &str,
    args: &Value,
) -> Result<Value> {
    delegation::active(&*app.store.connection()?, thread, run)?;
    if matches!(name, "html_render" | "html_preview") {
        return html::call(app, thread, run, name, args).await;
    }
    let call = |method: &str, mut value: Value| -> Result<Value> {
        value["threadId"] = json!(thread);
        Ok(app
            .preview
            .call(
                &app.preview.viewer(),
                &Value::Null,
                Permissions {
                    preview: true,
                    ..Default::default()
                },
                method,
                value,
            )
            .map_err(|_| anyhow::anyhow!("Browser operation failed"))?
            .0)
    };
    let sessions = call("preview.list", json!({}))?;
    if name == "t3_preview_list" {
        let mut result = sessions;
        let list = result["sessions"].as_array_mut().context("Invalid tabs")?;
        let start = (args["cursor"].as_u64().unwrap_or(0) as usize).min(list.len());
        let end =
            (start + args["limit"].as_u64().unwrap_or(20).clamp(1, 50) as usize).min(list.len());
        let next = (end < list.len()).then_some(end);
        *list = list.drain(start..end).collect();
        result["nextCursor"] = json!(next);
        return Ok(result);
    }
    let tabs: Vec<_> = sessions["sessions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| t["runtime"] == "server")
        .collect();
    if name == "preview_open" {
        let mut input = json!({"runtime":"server","reveal":args["show"]!=false});
        if let Some(url) = address(args)? {
            input["url"] = json!(url);
        }
        let tab = call("preview.open", input)?;
        let target = serde_json::from_value(tab.clone())?;
        if stream::actor(app, &target, true).is_err() {
            call("preview.close", json!({"tabId":tab["tabId"]}))?;
            anyhow::bail!("No available browser slot");
        }
        return Ok(tab);
    }
    let selected = if let Some(key) = args.get("tabId") {
        tabs.iter().find(|t| t["tabId"] == *key).copied()
    } else {
        tabs.last().copied()
    };
    if name == "preview_status" {
        let tab = selected.unwrap_or(&Value::Null);
        return Ok(
            json!({"tabs":tabs,"tabId":tab["tabId"],"viewport":tab["viewport"],"url":tab["navStatus"]["url"],"title":tab["navStatus"]["title"],"loading":tab["navStatus"]["_tag"]=="Loading"}),
        );
    }
    let tab = selected.context("Missing browser tab")?;
    ensure!(
        tab["loginMode"] != true,
        "The user is signing in. Wait for them to resume sharing this tab."
    );
    let id = required(tab, "tabId")?;
    if name == "t3_preview_close" {
        required(args, "tabId")?;
        call("preview.close", json!({"tabId":id}))?;
        return Ok(json!({"closed":true}));
    }
    if name == "preview_resize" {
        return call(
            "preview.resize",
            json!({"tabId":id,"viewport":{"_tag":"freeform","width":args["width"],"height":args["height"]}}),
        );
    }
    let mut args = args.clone();
    if name == "preview_recording_stop" {
        args = json!({"threadId":thread,"runId":run});
    }
    if name == "preview_navigate" {
        args["url"] = json!(address(&args)?.context("Missing URL")?);
    }
    let target = serde_json::from_value(tab.clone())?;
    let sender = stream::actor(app, &target, true).map_err(|_| anyhow::anyhow!("No active tab"))?;
    let (tx, rx) = tokio::sync::oneshot::channel();
    sender
        .try_send(stream::Action::Agent {
            name: name.to_owned(),
            args,
            reply: tx,
        })
        .map_err(|_| anyhow::anyhow!("Browser busy"))?;
    let mut result = tokio::time::timeout(Duration::from_secs(40), rx).await???;
    result["tabId"] = json!(id);
    Ok(result)
}
