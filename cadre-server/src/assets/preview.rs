use super::*;
use crate::files;
use axum::body::Bytes;

pub(super) const HTML: &str = "text/html; charset=utf-8";
const PDF: &str = "application/pdf";

pub(super) fn file_type(path: &Path) -> Option<&'static str> {
    Some(
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "htm" | "html" => HTML,
            "pdf" => PDF,
            "woff" => "font/woff",
            "woff2" => "font/woff2",
            "ttf" => "font/ttf",
            "otf" => "font/otf",
            "apng" => "image/apng",
            "jfif" => "image/jpeg",
            "heic" => "image/heic",
            "heif" => "image/heif",
            "tif" | "tiff" => "image/tiff",
            "mp3" => "audio/mpeg",
            "wav" => "audio/wav",
            "ogg" | "oga" | "opus" => "audio/ogg",
            "flac" => "audio/flac",
            "aac" => "audio/aac",
            "m4a" => "audio/mp4",
            "aiff" => "audio/aiff",
            "weba" | "webm-audio" => "audio/webm",
            "mp4" | "m4v" => "video/mp4",
            "webm" => "video/webm",
            "mov" => "video/quicktime",
            "ogv" => "video/ogg",
            "avi" => "video/x-msvideo",
            "m2t" | "m2ts" => "video/mp2t",
            "mkv" => "video/x-matroska",
            _ => files::image_type(path)?,
        },
    )
}

pub(super) fn related_type(path: &Path) -> Option<&'static str> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "css" => Some("text/css; charset=utf-8"),
        "js" | "mjs" => Some("text/javascript; charset=utf-8"),
        _ => file_type(path).filter(|mime| *mime != PDF),
    }
}

pub(super) fn signed_file(
    meta: Value,
    bytes: Vec<u8>,
    inline: bool,
    range: Option<&str>,
) -> Response {
    // Keep generated renders on their stricter, self-contained document policy.
    if inline
        && meta["cadreRender"] != 1
        && let Some(mime) = meta["name"].as_str().and_then(|s| file_type(Path::new(s)))
        && (mime != PDF || bytes.starts_with(b"%PDF-"))
    {
        return render(bytes, mime, range);
    }
    file_response(meta, bytes, inline)
}

pub(super) fn page(file: fs::File, mime: &'static str, range: Option<&str>) -> Result<Response> {
    let mut bytes = Vec::new();
    file.take(50 * MIB + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= 50 * MIB, "File too large");
    let mut response = render(bytes, mime, range);
    if mime != HTML {
        response.headers_mut().insert(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            header::HeaderValue::from_static("null"),
        );
    }
    Ok(response)
}

fn render(bytes: Vec<u8>, mime: &'static str, range: Option<&str>) -> Response {
    let policy = match mime {
        HTML => concat!(
            "sandbox allow-scripts; default-src 'none'; base-uri 'none'; form-action 'none'; ",
            "script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; ",
            "img-src 'self' data: blob:; font-src 'self' data:; media-src 'self' data: blob:"
        ),
        // Chromium's built-in PDF viewer will not run in a sandbox.
        PDF => "default-src 'none'; object-src 'self' blob:; base-uri 'none'; form-action 'none'",
        _ => "sandbox; default-src 'none'; style-src 'unsafe-inline'",
    };
    let body = if mime.starts_with("audio/") || mime.starts_with("video/") || mime == PDF {
        ranged(Bytes::from(bytes), range)
    } else {
        bytes.into_response()
    };
    (
        [
            (header::CONTENT_TYPE, mime),
            (header::CONTENT_DISPOSITION, "inline"),
            (header::CONTENT_SECURITY_POLICY, policy),
            (header::CACHE_CONTROL, "private, no-store"),
            (header::REFERRER_POLICY, "no-referrer"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        body,
    )
        .into_response()
}

fn ranged(bytes: Bytes, range: Option<&str>) -> Response {
    let size = bytes.len();
    let headers = [(header::ACCEPT_RANGES, "bytes")];
    let Some((a, b)) = range
        .and_then(|s| s.strip_prefix("bytes="))
        .filter(|s| !s.contains(','))
        .and_then(|s| s.split_once('-'))
    else {
        return (headers, bytes).into_response();
    };
    let start = if a.is_empty() {
        size.saturating_sub(b.parse().unwrap_or(0))
    } else {
        a.parse().unwrap_or(size)
    };
    let end = if b.is_empty() || a.is_empty() {
        size
    } else {
        b.parse::<usize>()
            .map_or(0, |n| n.saturating_add(1).min(size))
    };
    if start >= end {
        return (
            StatusCode::RANGE_NOT_SATISFIABLE,
            headers,
            [(header::CONTENT_RANGE, format!("bytes */{size}"))],
        )
            .into_response();
    }
    (
        StatusCode::PARTIAL_CONTENT,
        headers,
        [(
            header::CONTENT_RANGE,
            format!("bytes {start}-{}/{size}", end - 1),
        )],
        bytes.slice(start..end),
    )
        .into_response()
}
