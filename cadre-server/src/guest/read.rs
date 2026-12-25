use super::*;
use crate::{assets, turn};
use pulldown_cmark::{Event as Mark, Parser, Tag};
use std::{collections::HashSet, path::Path, sync::Mutex};

/// Images are eligible only after their assistant reply has been delivered to this share.
#[derive(Default)]
pub(crate) struct Media(Mutex<HashMap<String, HashSet<[u8; 32]>>>);
impl Media {
    pub(super) fn remember(&self, share: &str, item: &Value) {
        if item["type"] != "assistant_message" || item["streaming"] == true {
            return;
        }
        let Some(text) = item["text"].as_str().filter(|s| s.contains("![")) else {
            return;
        };
        let paths = Parser::new(text)
            .filter_map(|e| {
                let Mark::Start(Tag::Image { dest_url, .. }) = e else {
                    return None;
                };
                let path = if dest_url.starts_with("file:") {
                    url::Url::parse(&dest_url).ok()?.to_file_path().ok()?
                } else {
                    Path::new(dest_url.as_ref()).to_path_buf()
                };
                path.is_absolute()
                    .then(|| Sha256::digest(path.as_os_str().as_encoded_bytes()).into())
            })
            .take(128)
            .collect::<Vec<[u8; 32]>>();
        if paths.is_empty() {
            return;
        }
        let Ok(mut map) = self.0.lock() else { return };
        if map.len() >= 256 && !map.contains_key(share) {
            map.clear()
        }
        let saved = map.entry(share.to_owned()).or_default();
        saved.extend(
            paths
                .into_iter()
                .take(1024usize.saturating_sub(saved.len())),
        );
    }
    pub(super) fn rows(&self, share: &str, rows: &Value) {
        if let Some(rows) = rows.as_array() {
            for row in rows {
                self.remember(share, &row["item"])
            }
        }
    }
    fn contains(&self, share: &str, path: &str) -> bool {
        let key: [u8; 32] = Sha256::digest(path.as_bytes()).into();
        self.0
            .lock()
            .is_ok_and(|map| map.get(share).is_some_and(|paths| paths.contains(&key)))
    }
}

fn can_download(app: &App, s: &Session, id: &str) -> Result<bool> {
    let db = app.store.connection()?;
    let t = detail::thread(&db, &s.thread)?;
    ensure!(valid(&t, &s.id, &s.host), "Share ended");
    if t["guestShare"]["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|m| {
            m["status"] != "dismissed"
                && m["attachments"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|file| file["id"] == id)
        })
    {
        return Ok(true);
    }
    detail::history::includes_attachment(&db, &s.thread, id, &s.id)
}

fn read(app: &App, s: &Session, route: &str, q: &HashMap<String, String>) -> Result<Response> {
    let param = |key: &str| {
        q.get(key)
            .filter(|v| !v.is_empty() && v.len() <= 4096)
            .context("Missing query parameter")
    };
    match route {
        "history" => {
            let mut page = app
                .store
                .bounded(s.thread.clone(), Some(param("cursor")?))?;
            for row in page["items"].as_array_mut().context("Invalid page")? {
                scrub(&mut row["item"], &s.id)
            }
            for message in page["messages"]
                .as_array_mut()
                .context("Invalid messages")?
            {
                scrub(message, &s.id)
            }
            page["subagents"] = json!([]);
            app.guest_media.rows(&s.id, &page["items"]);
            Ok(Json(page).into_response())
        }
        "item" => {
            let mut item =
                detail::history::shared_item(&*app.store.connection()?, &s.thread, param("item")?)?;
            scrub(&mut item, &s.id);
            Ok(Json(json!({"item":item})).into_response())
        }
        "attachment" => {
            let id = param("id")?;
            ensure!(can_download(app, s, id)?, "Unknown attachment");
            let (meta, bytes) = app.assets.load(app, id)?;
            Ok(assets::file_response(meta, bytes, true))
        }
        "media" => {
            let path = param("path")?;
            ensure!(app.guest_media.contains(&s.id, path), "Unknown image");
            let path = Path::new(path);
            let mime = match path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase()
                .as_str()
            {
                "jpeg" | "jpg" => "image/jpeg",
                "gif" => "image/gif",
                "webp" => "image/webp",
                "png" => "image/png",
                _ => anyhow::bail!("Unsupported media"),
            };
            let info = path.symlink_metadata()?;
            const MAX: u64 = 50 * 1024 * 1024;
            ensure!(
                info.is_file() && info.len() <= MAX && path.canonicalize()? == path,
                "Invalid media"
            );
            use std::io::Read;
            let mut bytes = Vec::new();
            std::fs::File::open(path)?
                .take(MAX + 1)
                .read_to_end(&mut bytes)?;
            let meta = json!({"mimeType":mime,"name":"image"});
            ensure!(
                bytes.len() <= MAX as usize && assets::image_matches(&meta, &bytes),
                "Invalid image"
            );
            Ok(assets::file_response(meta, bytes, true))
        }
        "render" => {
            let item =
                detail::history::shared_item(&*app.store.connection()?, &s.thread, param("item")?)?;
            ensure!(
                item["type"] == "dynamic_tool" && item["output"]["isError"] != true,
                "Not a render"
            );
            let reference = &item["output"]["htmlRender"];
            let id = required(reference, "attachmentId")?;
            ensure!(
                can_download(app, s, id)?,
                "Render does not belong to the share"
            );
            let (meta, bytes) = app.assets.load(app, id)?;
            ensure!(meta["mimeType"] == "text/html", "Invalid render");
            Ok(([(header::CONTENT_TYPE,"text/html; charset=utf-8"),(header::REFERRER_POLICY,"no-referrer"),
                (header::CONTENT_SECURITY_POLICY,"sandbox allow-scripts; default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; base-uri 'none'; form-action 'none'"),
                (header::X_CONTENT_TYPE_OPTIONS,"nosniff")],bytes).into_response())
        }
        _ => anyhow::bail!("Unknown route"),
    }
}

pub(crate) async fn load(
    State(app): State<App>,
    headers: HeaderMap,
    Query(q): Params,
    uri: axum::http::Uri,
) -> Response {
    let Some(s) = session(&app, &headers, &q) else {
        return disabled();
    };
    let Ok(permit) = app.readers.clone().try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let local = app.clone();
    let params = q.clone();
    let Ok(Ok(mut reply)) = spawn_blocking(move || {
        let _permit = permit;
        read(
            &local,
            &s,
            uri.path().rsplit('/').next().unwrap_or_default(),
            &params,
        )
    })
    .await
    else {
        return disabled();
    };
    if session(&app, &headers, &q).is_none() {
        return disabled();
    }
    reply.headers_mut().insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("private, no-store"),
    );
    reply
}

pub(crate) async fn output(
    State(app): State<App>,
    headers: HeaderMap,
    Query(q): Params,
) -> Response {
    let Some(id) = q.get("item") else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some(mut changes) = app.store.changes.as_ref().map(|c| c.subscribe()) else {
        return disabled();
    };
    let mut config = app.settings.events.subscribe();
    let Some(s) = session(&app, &headers, &q) else {
        return disabled();
    };
    let deadline = tokio::time::Instant::now() + s.expires;
    let Ok(item) = app
        .store
        .connection()
        .and_then(|db| detail::history::shared_item(&db, &s.thread, id))
    else {
        return disabled();
    };
    if item["type"] != "command_execution" {
        return disabled();
    }
    let Ok((mut frame, updates)) = turn::output::subscribe(
        app.clone(),
        json!({"threadId":item["threadId"],"itemId":id}),
    )
    .await
    else {
        return disabled();
    };
    if session(&app, &headers, &q).is_none() {
        return disabled();
    }
    let (tx, rx) = mpsc::channel(2);
    tokio::spawn(async move {
        let forward = async {
            frame["savedOutputPath"] = Value::Null;
            if !send(&tx, frame).await {
                return;
            }
            let Some(mut updates) = updates else { return };
            loop {
                tokio::select! {biased;
                    _=tokio::time::sleep_until(deadline)=>return,
                    e=config.recv()=>if e.is_err()||!app.settings.guests(){return},
                    e=changes.recv()=>{
                        let Ok(change)=e else{return};
                        if change.event.as_ref().is_some_and(|e|e["threadId"]==s.thread && e["type"].as_str().is_some_and(|k|k.starts_with("thread."))) && session(&app,&headers,&q).is_none(){return}
                    }
                    v=updates.recv()=>{
                        let Ok(value)=v else{return};
                        if active_host(&app).as_ref()!=Some(&s.host){return}
                        let mut frame=(*value).clone();
                        frame["savedOutputPath"]=Value::Null;
                        if !send(&tx,frame).await{return}
                    }
                }
            }
        };
        tokio::select! {_=tx.closed()=>{},_=forward=>{}}
    });
    Sse::new(ReceiverStream::new(rx))
        .keep_alive(KeepAlive::default())
        .into_response()
}
