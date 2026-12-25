//! Only a user-selected, built client may be served. Never fall back to the workspace.
use super::*;
use axum::{
    extract::State,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};

use std::io::{Read, Seek, SeekFrom};
use std::sync::Mutex;

const MAX_ASSET: u64 = 64 * 1024 * 1024;

pub enum Root {
    Directory(PathBuf),
    Archive {
        file: Mutex<fs::File>,
        client: Value,
        start: u64,
        length: u64,
    },
}

pub fn validate(root: PathBuf, private: &Path) -> Result<Arc<Root>> {
    ensure!(root.is_absolute(), "Expected an absolute web root");
    let root = root.canonicalize()?;
    ensure!(
        !root.starts_with(private) && !private.starts_with(&root),
        "Unsafe web root"
    );
    if root.is_dir() {
        ensure!(
            root.join("index.html").symlink_metadata()?.is_file() && root.join("assets").is_dir(),
            "Expected a built web client"
        );
        return Ok(Arc::new(Root::Directory(root)));
    }
    ensure!(
        root.is_file() && root.extension().is_some_and(|s| s == "asar"),
        "Expected an ASAR file"
    );
    let mut file = fs::File::open(root)?;
    let length = file.metadata()?.len();
    // ASAR stores two little-endian Pickles. File offsets start after the padded JSON Pickle.
    let mut header = [0; 16];
    file.read_exact(&mut header)?;
    let [size, block, payload, json_len] = std::array::from_fn(|i| {
        u32::from_le_bytes(header[i * 4..i * 4 + 4].try_into().unwrap()) as u64
    });
    let start = 8 + block;
    ensure!(
        size == 4
            && block == payload + 4
            && payload == 4 + json_len.next_multiple_of(4)
            && json_len <= 16 * 1024 * 1024
            && start <= length,
        "Invalid ASAR header"
    );
    let mut buf = vec![0; json_len as usize];
    file.read_exact(&mut buf)?;
    let mut index: Value = serde_json::from_slice(&buf)?;
    let client = index
        .pointer_mut("/files/cadre-desktop/files/web/files/dist")
        .context("Missing bundled web client")?
        .take();
    ensure!(
        client["files"]["assets"]["files"].is_object()
            && entry(&client, "index.html", start, length).is_some(),
        "Invalid bundled web client"
    );
    Ok(Arc::new(Root::Archive {
        file: Mutex::new(file),
        client,
        start,
        length,
    }))
}

fn entry(client: &Value, path: &str, start: u64, length: u64) -> Option<(u64, usize)> {
    let item = path
        .split('/')
        .try_fold(client, |dir, name| dir.get("files")?.get(name))?;
    if item.get("link").is_some() || item.get("unpacked").is_some() {
        return None;
    }
    let offset = start.checked_add(item.get("offset")?.as_str()?.parse().ok()?)?;
    let size = item.get("size")?.as_u64()?;
    (size <= MAX_ASSET && offset.checked_add(size)? <= length).then_some((offset, size as usize))
}

fn load(root: &Root, path: &str, html: bool) -> Option<(&'static str, Vec<u8>)> {
    let path = path.strip_prefix('/')?;
    if matches!(
        path.split('/').next(),
        Some("api" | "ws" | "oauth" | ".well-known")
    ) || path.contains(['\\', '%', '\0', ':'])
        || path.split('/').any(|p| p.starts_with('.'))
    {
        return None;
    }
    let fallback = html && !path.starts_with("assets/");
    let path = if path.is_empty() { "index.html" } else { path };
    match root {
        Root::Directory(dir) => {
            let path = if fallback && !dir.join(path).is_file() {
                "index.html"
            } else {
                path
            };
            let mime = content_type(path)?;
            let file = dir.join(path);
            if !file.starts_with(dir) || file.canonicalize().ok()? != file {
                return None;
            }
            let meta = file.metadata().ok()?;
            if !meta.is_file() || meta.len() > MAX_ASSET {
                return None;
            }
            Some((mime, fs::read(file).ok()?))
        }
        Root::Archive {
            file,
            client,
            start,
            length,
        } => {
            let lookup = |name| entry(client, name, *start, *length).map(|range| (name, range));
            let (name, (offset, size)) =
                lookup(path).or_else(|| if fallback { lookup("index.html") } else { None })?;
            let mime = content_type(name)?;
            let mut buf = vec![0; size];
            let mut file = file.lock().ok()?;
            file.seek(SeekFrom::Start(offset)).ok()?;
            file.read_exact(&mut buf).ok()?;
            Some((mime, buf))
        }
    }
}

fn content_type(name: &str) -> Option<&'static str> {
    Some(match Path::new(name).extension()?.to_str()? {
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "html" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "webmanifest" => "application/manifest+json",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "wasm" => "application/wasm",
        "mp3" => "audio/mpeg",
        "glb" => "model/gltf-binary",
        "zst" | "bcmap" | "pfb" => "application/octet-stream",
        _ => return None,
    })
}

pub async fn serve(
    State(app): State<App>,
    uri: axum::http::Uri,
    headers: axum::http::HeaderMap,
) -> Response {
    let Some(root) = app.web_root.clone() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let html = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| s.contains("text/html"));
    let Ok(_permit) = app.readers.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    match tokio::task::spawn_blocking(move || load(&root, uri.path(), html)).await {
        Ok(Some((mime, bytes))) => (
            [
                (header::CONTENT_TYPE, mime),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                (header::X_FRAME_OPTIONS, "DENY"),
                (header::REFERRER_POLICY, "no-referrer"),
            ],
            bytes,
        )
            .into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}
