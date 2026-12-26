use super::*;
use crate::{assets, command::Event, files, turn};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{io::Read, path::Path};

const MAX: usize = 8 * 1024 * 1024;
fn read(root: &Path, path: &Path) -> Result<Vec<u8>> {
    let relative = if path.is_absolute() {
        path.strip_prefix(root)?
    } else {
        path
    };
    let f = files::open_asset(root, relative)?;
    ensure!(
        f.metadata()?.is_file() && f.metadata()?.len() <= MAX as u64,
        "Invalid HTML asset"
    );
    let mut bytes = vec![];
    f.take(MAX as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= MAX, "HTML asset too large");
    Ok(bytes)
}

fn prepare(root: &Path, args: &Value) -> Result<String> {
    let (body, base) = match (args["html"].as_str(), args["path"].as_str()) {
        (Some(raw), None) => (raw.to_string(), root),
        (None, Some(raw)) => {
            let path = Path::new(raw);
            (
                String::from_utf8(read(root, path)?)?,
                path.parent().unwrap_or(root),
            )
        }
        _ => anyhow::bail!("Provide one HTML source"),
    };
    ensure!(!body.trim().is_empty() && body.len() <= MAX, "Invalid HTML");
    let pattern = regex::Regex::new(r#"(?i)(<img\b[^>]*?\bsrc\s*=\s*["'])([^"']+)(["'])"#)?;
    let mut html = String::new();
    let mut at = 0;
    for m in pattern.captures_iter(&body) {
        let src = m.get(2).unwrap();
        if src.as_str().starts_with("data:") || src.as_str().contains("://") {
            continue;
        }
        let path = base.join(src.as_str());
        let mime = files::image_type(&path).context("Unknown image type")?;
        let bytes = read(root, &path)?;
        ensure!(
            html.len() + src.start() - at + bytes.len() * 4 / 3 < MAX,
            "Page too large"
        );
        html.push_str(&body[at..src.start()]);
        html.push_str(&format!("data:{mime};base64,{}", STANDARD.encode(bytes)));
        at = src.end();
    }
    html.push_str(&body[at..]);
    ensure!(html.len() <= MAX, "Page too large");
    let boot = include_str!("frame.html");
    if let Some(head) = regex::Regex::new("(?i)<head(?:\\s[^>]*)?>")?.find(&html) {
        html.insert_str(head.end(), boot);
    } else {
        html.insert_str(0, boot);
    }
    Ok(html)
}

pub(super) async fn call(
    app: &App,
    thread: &str,
    run: &str,
    name: &str,
    args: &Value,
) -> Result<Value> {
    let root = {
        let db = app.store.connection()?;
        let t = crate::detail::thread(&db, thread)?;
        let root:String=db.query_row("SELECT workspace_root FROM projection_projects WHERE project_id=?1 AND deleted_at IS NULL",[required(&t,"projectId")?],|r|r.get(0))?;
        crate::project::managed::cwd(&db, &t, root, false)?
    };
    let input = args.clone();
    let source = tokio::task::spawn_blocking(move || prepare(Path::new(&root), &input)).await??;
    if name == "html_preview" {
        let host = &app.preview.host;
        let _slot = host.slots.clone().try_acquire_owned()?;
        let binary = host.binary.as_ref().context("Browser unavailable")?;
        let width = args["width"].as_u64().unwrap_or(728).clamp(240, 1600);
        let appearance = if args["appearance"] == "dark" {
            "dark"
        } else {
            "light"
        };
        return tokio::time::timeout(
            Duration::from_secs(30),
            preview(binary, &source, width, appearance),
        )
        .await?;
    }
    let title = required(args, "title")?
        .chars()
        .take(200)
        .collect::<String>();
    let height = args["height"]
        .as_u64()
        .context("Missing height")?
        .clamp(80, 2000);
    let file =
        assets::GuestFile::stage(app, "render.html", "text/html", source.into_bytes()).await?;
    let mut guard = assets::Incoming::default();
    let mut output = Value::Null;
    app.store.commit_thread(thread,None,|db,now|{
        delegation::active(db,thread,run)?;
        let meta=file.save(&mut guard,db,&app.assets)?;
        let id=required(&meta,"id")?;
        db.execute("UPDATE cadre_attachments SET pending_since=NULL,metadata=json_set(metadata,'$.cadreRender',1) WHERE id=?1",[id])?;
        output=json!({"htmlRender":{"attachmentId":id,"title":title,"height":height}});
        let mut item=turn::new_item(db,thread,run,now)?;
        item["type"]=json!("dynamic_tool");
        item["toolName"]=json!("html_render");
        item["input"]=json!({"height":height,"title":title});
        item["status"]=json!("completed");
        item["output"]=output.clone();
        turn::save_item(db,&item,true)?;
        Ok(vec![Event::new("turn-item.updated",item,Some(run))])
    })?;
    guard.committed();
    Ok(output)
}

async fn preview(binary: &Path, source: &str, width: u64, appearance: &str) -> Result<Value> {
    let mut browser = pipe::Browser::new(binary).await?;
    browser.request("Network.enable", json!({})).await?;
    browser
        .request(
            "Network.setBlockedURLs",
            json!({"urls":["http://*","https://*","file://*","ws://*","wss://*"]}),
        )
        .await?;
    browser
        .request(
            "Emulation.setDeviceMetricsOverride",
            json!({"width":width,"height":80,"deviceScaleFactor":2,"mobile":false}),
        )
        .await?;
    browser
        .request(
            "Emulation.setEmulatedMedia",
            json!({"features":[{"name":"prefers-color-scheme","value":appearance}]}),
        )
        .await?;
    let tree = browser.request("Page.getFrameTree", json!({})).await?;
    browser
        .request(
            "Page.setDocumentContent",
            json!({"frameId":tree["frameTree"]["frame"]["id"],"html":source}),
        )
        .await?;
    let size=browser.request("Runtime.evaluate",json!({"expression":"Promise.all(Array.from(document.images,i=>i.decode().catch(()=>{}))).then(()=>document.fonts.ready).then(()=>new Promise(resolve=>requestAnimationFrame(()=>resolve(document.documentElement.scrollHeight))))","awaitPromise":true,"returnByValue":true})).await?;
    let height = size["result"]["value"]
        .as_u64()
        .context("Invalid content height")?;
    let h = height.clamp(80, 2000);
    // Keep CSS layout stable and leave room for base64 and framing on the 16 MiB CDP pipe.
    let scale = (2_900_000.0 / (4 * width * h) as f64).sqrt().min(1.0);
    let img=browser.request("Page.captureScreenshot",json!({"format":"png","captureBeyondViewport":true,"clip":{"x":0,"y":0,"width":width,"height":h,"scale":scale}})).await?;
    browser.close().await;
    Ok(
        json!({"width":width,"capturedHeight":h,"contentHeight":height,"_cadrePng":required(&img,"data")?}),
    )
}

#[cfg(test)]
#[tokio::test]
async fn html_preview_keeps_css_width_at_retina_density() -> Result<()> {
    let Some(binary) = stream::Host::detect(None).binary else {
        return Ok(());
    };
    let page = preview(
        &binary,
        "<!doctype html><style>body{height:120px;margin:0}</style>Cadre 한글",
        509,
        "light",
    )
    .await?;
    assert_eq!(page["width"], 509);
    assert_eq!(page["capturedHeight"], 120);
    let png = STANDARD.decode(required(&page, "_cadrePng")?)?;
    assert_eq!(&png[16..20], &1018u32.to_be_bytes());
    assert_eq!(&png[20..24], &240u32.to_be_bytes());
    Ok(())
}
