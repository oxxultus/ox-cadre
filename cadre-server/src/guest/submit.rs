use super::*;
use crate::assets::{GuestFile, Incoming};
use axum::extract::{FromRequest, Request};
use serde::Deserialize;

const MAX_TOTAL: usize = 10 * 1024 * 1024;
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Message {
    share_id: String,
    text: String,
}

fn malformed() -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"message":"Invalid guest message."})),
    )
        .into_response()
}
fn too_large() -> Response {
    (
        StatusCode::PAYLOAD_TOO_LARGE,
        Json(json!({"message":"Guest messages allow up to four files and 10 MiB."})),
    )
        .into_response()
}

async fn parse(app: &App, request: Request) -> Result<(Message, Vec<GuestFile>), Response> {
    if !request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| s.starts_with("multipart/form-data"))
    {
        let data = axum::body::to_bytes(request.into_body(), 32768)
            .await
            .map_err(|_| too_large())?;
        let msg = serde_json::from_slice(&data).map_err(|_| malformed())?;
        return Ok((msg, Vec::new()));
    }
    let mut form = Multipart::from_request(request, app)
        .await
        .map_err(|_| malformed())?;
    let (mut share, mut text, mut files, mut remaining) = (None, None, Vec::new(), MAX_TOTAL);
    while let Some(mut part) = form.next_field().await.map_err(|e| e.into_response())? {
        match part.name() {
            Some("shareId" | "text") if part.file_name().is_none() => {
                let is_id = part.name() == Some("shareId");
                let mut data = Vec::new();
                while let Some(chunk) = part.chunk().await.map_err(|e| e.into_response())? {
                    if data.len() + chunk.len() > 16384 {
                        return Err(too_large());
                    }
                    data.extend_from_slice(&chunk);
                }
                let value = String::from_utf8(data).map_err(|_| malformed())?;
                if is_id && share.is_none() {
                    share = Some(value)
                } else if !is_id && text.is_none() {
                    text = Some(value.replace("\r\n", "\n"))
                } else {
                    return Err(malformed());
                }
            }
            Some("file") => {
                if files.len() >= 4 {
                    return Err(too_large());
                }
                let name = part.file_name().ok_or_else(malformed)?.to_owned();
                let mime = part
                    .content_type()
                    .unwrap_or("application/octet-stream")
                    .to_owned();
                let mut data = Vec::new();
                while let Some(chunk) = part.chunk().await.map_err(|e| e.into_response())? {
                    remaining = remaining.checked_sub(chunk.len()).ok_or_else(too_large)?;
                    data.extend_from_slice(&chunk)
                }
                let file = GuestFile::stage(app, &name, &mime, data)
                    .await
                    .map_err(|_| malformed())?;
                files.push(file);
            }
            _ => return Err(malformed()),
        }
    }
    Ok((
        Message {
            share_id: share.ok_or_else(malformed)?,
            text: text.unwrap_or_default(),
        },
        files,
    ))
}

pub(crate) async fn submit(State(app): State<App>, Query(q): Params, request: Request) -> Response {
    let headers = request.headers().clone();
    if !same_site(&app, &headers) {
        return disabled();
    }
    let Some(s) = session(&app, &headers, &q) else {
        return disabled();
    };
    let Ok(_permit) = app.readers.clone().try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let (msg, files) = match parse(&app, request).await {
        Ok(v) => v,
        Err(err) => return err,
    };
    let text = msg.text.trim();
    if msg.share_id != s.id
        || (text.is_empty() && files.is_empty())
        || text.encode_utf16().count() > 4000
        || text.contains('\0')
    {
        return malformed();
    }
    if session(&app, &headers, &q).is_none() {
        return disabled();
    }
    let mut incoming = Incoming::default();
    let saved = app.store.commit_thread(&s.thread, None, |db, now| {
        let mut t = detail::thread(db, &s.thread)?;
        ensure!(
            valid(&t, &s.id, &s.host) && app.settings.guests(),
            "Share ended"
        );
        let entries = t["guestShare"]["messages"]
            .as_array_mut()
            .context("Missing guest messages")?;
        let pending = entries.iter().filter(|m| m["status"] == "pending");
        ensure!(pending.clone().count() < 3, "Pending limit reached");
        let used: u64 = pending
            .filter_map(|m| m["attachments"].as_array())
            .flatten()
            .map(|a| a["sizeBytes"].as_u64().unwrap_or_default())
            .sum();
        ensure!(
            used + files.iter().map(GuestFile::len).sum::<u64>() <= 2 * MAX_TOTAL as u64,
            "Pending upload limit reached"
        );
        let mut entry =
            json!({"id":Uuid::new_v4(),"text":text,"status":"pending","submittedAt":now});
        if !files.is_empty() {
            entry["attachments"] = Value::Array(
                files
                    .into_iter()
                    .map(|f| f.save(&mut incoming, db, &app.assets))
                    .collect::<Result<Vec<_>>>()?,
            );
        }
        entries.push(entry);
        t["settledOverride"] = Value::Null;
        t["settledAt"] = Value::Null;
        t["unsettledAt"] = json!(now);
        Ok(vec![save(db, &mut t, now)?])
    });
    if saved.is_ok() {
        incoming.committed();
        StatusCode::NO_CONTENT.into_response()
    } else {
        (
            StatusCode::CONFLICT,
            Json(json!({"message":"The share ended or its pending message limit was reached."})),
        )
            .into_response()
    }
}
