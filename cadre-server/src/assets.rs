//! Opaque, short-lived grants for individual uploads and immutable attachments.
mod document;
mod preview;
mod workspace;
use crate::{
    App,
    auth::{self, Permissions},
    command::required,
};
use anyhow::{Context, Result, ensure};
use axum::{
    body::Body,
    extract::{Path as Param, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::Utc;
pub(crate) use document::app_policy;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{io::AsyncWriteExt, sync::Semaphore};
use tokio_stream::StreamExt;
use uuid::Uuid;

const MIB: u64 = 1024 * 1024;
const TTL: i64 = 600_000;
#[derive(Clone)]
enum Grant {
    Upload(Value),
    Document { id: String, proof: String },
    Workspace(workspace::Workspace),
    Read { id: String, inline: bool },
}
#[derive(Clone)]
struct Token {
    claimed: bool,
    owner: Uuid,
    expires: i64,
    grant: Grant,
}

pub struct Assets {
    dir: PathBuf,
    grants: Mutex<HashMap<String, Token>>,
    transfers: Arc<Semaphore>,
}

impl Assets {
    pub fn new(root: &Path, editable: bool) -> Result<Self> {
        let dir = root.join("attachments");
        if editable {
            fs::create_dir_all(&dir)?;
            ensure!(
                dir.symlink_metadata()?.is_dir() && dir.canonicalize()? == dir,
                "Invalid attachment directory"
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
            }
        }
        Ok(Self {
            dir,
            grants: Mutex::new(HashMap::new()),
            transfers: Arc::new(Semaphore::new(2)),
        })
    }

    fn issue(&self, owner: Uuid, grant: Grant) -> Result<Value> {
        let now = Utc::now().timestamp_millis();
        let expires = now + TTL;
        let token = auth::random_token();
        let mut grants = self
            .grants
            .lock()
            .map_err(|_| anyhow::anyhow!("Unavailable"))?;
        grants.retain(|_, entry| entry.expires > now);
        ensure!(grants.len() < 4096, "Grant limit reached");
        let result = match &grant {
            Grant::Upload(meta) => {
                json!({"attachmentId":meta["id"],"relativeUrl":format!("/api/attachments/upload/{token}"),"expiresAt":expires})
            }
            Grant::Workspace(workspace) => {
                let key: String =
                    url::form_urlencoded::byte_serialize(workspace.key().as_bytes()).collect();
                json!({"relativeUrl":format!("/api/assets/{token}/{}", key.replace('+', "%20")),"expiresAt":expires})
            }
            Grant::Document { id, proof } => {
                json!({"relativeUrl":format!("/api/assets/{token}/{id}"),"expiresAt":expires,"mcpAppDocumentProof":proof})
            }
            Grant::Read { id, .. } => {
                json!({"relativeUrl":format!("/api/assets/{token}/{id}"),"expiresAt":expires})
            }
        };
        grants.insert(
            token,
            Token {
                claimed: false,
                owner,
                expires,
                grant,
            },
        );
        Ok(result)
    }

    fn token(&self, key: &str, upload: bool) -> Option<Token> {
        let mut grants = self.grants.lock().ok()?;
        let entry = grants.get_mut(key)?;
        if entry.claimed
            || entry.expires <= Utc::now().timestamp_millis()
            || matches!(entry.grant, Grant::Upload(_)) != upload
        {
            return None;
        }
        entry.claimed = upload;
        Some(entry.clone())
    }

    pub(crate) fn path(&self, meta: &Value) -> Result<PathBuf> {
        let id = required(meta, "id")?;
        ensure!(
            Uuid::parse_str(id)?.to_string() == id && self.dir.canonicalize()? == self.dir,
            "Invalid attachment path"
        );
        let ext = match meta["mimeType"].as_str() {
            Some("image/jpeg") => "jpg",
            Some("image/png") => "png",
            Some("image/gif") => "gif",
            Some("image/webp") => "webp",
            _ => meta["name"]
                .as_str()
                .and_then(|name| Path::new(name).extension()?.to_str())
                .filter(|s| {
                    s.len() <= 12 && !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric())
                })
                .unwrap_or("bin"),
        };
        Ok(self.dir.join(format!("{id}.{ext}")))
    }

    pub(crate) fn load(&self, app: &App, id: &str) -> Result<(Value, Vec<u8>)> {
        let (meta, digest) = metadata(&*app.store.connection()?, id)?;
        self.read_verified(meta, digest)
    }
    fn read_verified(&self, meta: Value, digest: Vec<u8>) -> Result<(Value, Vec<u8>)> {
        let path = self.path(&meta)?;
        ensure!(path.symlink_metadata()?.is_file(), "Missing attachment");
        let mut bytes = Vec::new();
        fs::File::open(path)?
            .take(size(&meta)? + 1)
            .read_to_end(&mut bytes)?;
        ensure!(
            size(&meta)? == bytes.len() as u64 && Sha256::digest(&bytes)[..] == digest,
            "Attachment changed"
        );
        Ok((meta, bytes))
    }
}

fn size(meta: &Value) -> Result<u64> {
    meta["sizeBytes"]
        .as_u64()
        .filter(|n| (1..=50 * MIB).contains(n))
        .context("Invalid attachment size")
}
fn prepare(input: &Value) -> Result<Value> {
    let kind = input
        .get("type")
        .map_or(Some("image"), Value::as_str)
        .context("Invalid type")?;
    let mime = required(input, "mimeType")?;
    let name = required(input, "name")?;
    let len = size(input)?;
    ensure!(
        name.chars().count() <= 255
            && !name.contains(char::is_control)
            && mime.len() <= 100
            && !mime.contains(char::is_control),
        "Invalid attachment metadata"
    );
    ensure!(
        kind == "file"
            || kind == "image"
                && len <= 10 * MIB
                && matches!(
                    mime,
                    "image/jpeg" | "image/png" | "image/webp" | "image/gif"
                ),
        "Unsupported upload"
    );
    Ok(json!({"id":Uuid::new_v4(),"type":kind,"mimeType":mime,"name":name,"sizeBytes":len}))
}
pub(crate) fn image_matches(meta: &Value, bytes: &[u8]) -> bool {
    match meta["mimeType"].as_str() {
        Some("image/png") => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        Some("image/gif") => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        Some("image/webp") => bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"),
        Some("image/jpeg") => bytes.starts_with(b"\xff\xd8\xff"),
        _ => false,
    }
}
fn metadata(db: &Connection, id: &str) -> Result<(Value, Vec<u8>)> {
    let (raw, digest): (String, Vec<u8>) = db.query_row(
        "SELECT metadata,digest FROM cadre_attachments WHERE id=?1",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let meta: Value = serde_json::from_str(&raw)?;
    ensure!(meta["id"] == id, "Attachment ID mismatch");
    Ok((meta, digest))
}

struct Staged {
    meta: Value,
    temp: tempfile::TempPath,
    digest: Vec<u8>,
}

fn publish(app: &App, items: Vec<Staged>, upload: Option<&str>) -> Result<bool> {
    let mut db = app.store.connection()?;
    // Serialize the last check with draft deletion, including a cancellation mid-transfer.
    if let Some(key) = upload {
        let grant = app
            .assets
            .grants
            .lock()
            .map_err(|_| anyhow::anyhow!("Unavailable"))?
            .remove(key);
        if !grant.is_some_and(|token| token.claimed && app.auth.active_mcp(token.owner)) {
            return Ok(false);
        }
    }
    let tx = db.transaction()?;
    let mut created = Vec::new();
    let saved = (|| -> Result<()> {
        for Staged { meta, temp, digest } in items {
            let path = app.assets.path(&meta)?;
            tx.execute("INSERT INTO cadre_attachments(id,metadata,digest,pending_since) VALUES(?1,?2,?3,unixepoch())",
                params![required(&meta,"id")?,meta.to_string(),digest])?;
            temp.persist_noclobber(&path)?;
            created.push(path);
        }
        tx.commit()?;
        Ok(())
    })();
    if saved.is_err() {
        for path in created {
            let _ = fs::remove_file(path);
        }
    }
    saved.map(|()| true)
}

fn remove_draft(app: &App, id: &str, expired_only: bool) -> Result<()> {
    // Share the lock with claim() through unlink so a simultaneous send can never lose a pinned file.
    let db = app.store.connection()?;
    if !expired_only {
        app.assets
            .grants
            .lock()
            .map_err(|_| anyhow::anyhow!("Unavailable"))?
            .retain(|_, token| !matches!(&token.grant, Grant::Upload(meta) if meta["id"] == id));
    }
    let removable: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM cadre_attachments
        WHERE id=?1 AND pending_since IS NOT NULL AND (?2=0 OR pending_since<=unixepoch()-86400))",
        params![id, expired_only],
        |r| r.get(0),
    )?;
    if !removable {
        return Ok(());
    }
    let (meta, _) = metadata(&db, id)?;
    let path = app.assets.path(&meta)?;
    if let Err(e) = fs::remove_file(path)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        return Err(e.into());
    }
    db.execute(
        "DELETE FROM cadre_attachments WHERE id=?1 AND pending_since IS NOT NULL",
        [id],
    )?;
    Ok(())
}

fn sweep(app: &App) -> Result<()> {
    let expired = {
        let db = app.store.connection()?;
        let mut q=db.prepare("SELECT id FROM cadre_attachments WHERE pending_since<=unixepoch()-86400 ORDER BY pending_since LIMIT 512")?;
        q.query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for id in expired {
        remove_draft(app, &id, true)?;
    }
    Ok(())
}

pub fn start_cleanup(app: &App) {
    if !app.store.can_edit() {
        return;
    }
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        let mut timer = tokio::time::interval(Duration::from_secs(3600));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            timer.tick().await;
            let Some(owner) = weak.upgrade() else { break };
            if !matches!(
                tokio::task::spawn_blocking(move || {
                    let drafts = sweep(&owner);
                    #[cfg(any(unix, windows))]
                    crate::settings::pasted::sweep(&owner)?;
                    drafts
                })
                .await,
                Ok(Ok(()))
            ) {
                eprintln!("Could not remove expired temporary files.");
            }
        }
    });
}

fn persist(app: &App, input: &Value) -> Result<Value> {
    required(input, "threadId")?;
    required(input, "messageId")?;
    let items = input["attachments"]
        .as_array()
        .filter(|a| a.len() <= 100)
        .context("Invalid attachments")?;
    let mut staged = Vec::new();
    let mut result = Vec::new();
    for item in items {
        let meta = prepare(item)?;
        ensure!(meta["type"] == "image", "Expected image");
        let prefix = format!("data:{};base64,", required(&meta, "mimeType")?);
        let bytes = STANDARD.decode(
            required(item, "dataUrl")?
                .strip_prefix(&prefix)
                .context("Invalid image data")?,
        )?;
        ensure!(
            size(&meta)? == bytes.len() as u64 && image_matches(&meta, &bytes),
            "Invalid image"
        );
        let mut file = tempfile::NamedTempFile::new_in(&app.assets.dir)?;
        file.write_all(&bytes)?;
        file.as_file().sync_all()?;
        result.push(meta.clone());
        staged.push(Staged {
            meta,
            temp: file.into_temp_path(),
            digest: Sha256::digest(&bytes).to_vec(),
        });
    }
    publish(app, staged, None)?;
    Ok(json!({"attachments":result}))
}

// Pin and save the user message in one transaction. A draft cleanup may race the send.
pub fn claim(db: &Connection, items: &Value) -> Result<Vec<Value>> {
    claim_owned(db, items, None)
}
pub(crate) fn claim_owned(
    db: &Connection,
    items: &Value,
    owner: Option<Uuid>,
) -> Result<Vec<Value>> {
    let list = items
        .as_array()
        .filter(|a| a.len() <= 100)
        .context("Invalid attachments")?;
    let mut ids = HashSet::new();
    let mut total = 0;
    list.iter()
        .map(|item| {
            let id = required(item, "id")?;
            ensure!(ids.insert(id), "Duplicate attachment");
            let (mut actual, _) = metadata(db, id)?;
            if let Some(expected) = actual.get("turnOwner") {
                ensure!(
                    Some(expected) == owner.map(|id| json!(id)).as_ref(),
                    "Upload owner mismatch"
                );
                actual.as_object_mut().unwrap().remove("turnOwner");
                db.execute(
                    "UPDATE cadre_attachments SET metadata=?1 WHERE id=?2",
                    params![actual.to_string(), id],
                )?;
            }
            if item["source"] == json!({"_tag":"pasted-text"}) && actual["type"] == "file" {
                actual["source"] = item["source"].clone();
            }
            ensure!(
                actual.get("peerOwner").is_none() && *item == actual,
                "Attachment metadata mismatch"
            );
            if actual["type"] == "image" {
                total += size(&actual)?;
                ensure!(total <= 80 * MIB, "Image limit exceeded");
            }
            db.execute(
                "UPDATE cadre_attachments SET pending_since=NULL WHERE id=?1",
                [id],
            )?;
            Ok(actual)
        })
        .collect()
}

pub async fn prompt(
    app: &App,
    prompt: &str,
    attachments: &[Value],
    images: bool,
) -> Result<Vec<Value>> {
    if attachments.is_empty() {
        return Ok(vec![json!({"type":"text","text":prompt})]);
    }
    let (app, mut text, attachments) = (app.clone(), prompt.to_owned(), attachments.to_vec());
    let slot = app.assets.transfers.clone().acquire_owned().await?;
    tokio::task::spawn_blocking(move||{
        let _slot=slot;
        let mut blocks=Vec::new();
        for meta in &attachments{
            let path=app.assets.path(meta)?;
            ensure!(path.symlink_metadata()?.is_file(),"Missing attachment");
            text.push_str(&format!("\n[Attached {} {} is saved at: {}]", required(meta,"type")?,meta["name"],path.display()));
            if images && meta["type"]=="image"{
                let (_,bytes)=app.assets.load(&app,required(meta,"id")?)?;
                blocks.push(json!({"type":"image","mimeType":meta["mimeType"],"data":STANDARD.encode(bytes)}));
            }
        }
        blocks.insert(0,json!({"type":"text","text":text}));
        Ok(blocks)
    }).await?
}

pub fn handles(tag: &str) -> bool {
    matches!(
        tag,
        "assets.createUrl"
            | "assets.persistChatAttachments"
            | "attachments.createUploadUrl"
            | "attachments.delete"
    )
}
pub async fn call(
    app: &App,
    access: Permissions,
    owner: Uuid,
    tag: String,
    input: Value,
) -> Result<Value, Value> {
    if tag != "assets.createUrl" && !access.editable {
        return Err(
            json!({"_tag":"EnvironmentAuthorizationError","requiredScope":"orchestration:operate","message":"Read-only attachment access."}),
        );
    }
    let resource = &input["resource"];
    if tag == "assets.createUrl"
        && matches!(
            resource["_tag"].as_str(),
            Some("draft-workspace-file" | "workspace-file" | "media-file" | "project-favicon")
        )
    {
        if !access.file_read || !app.files {
            return Err(
                json!({"_tag":"EnvironmentAuthorizationError","requiredScope":auth::FILE_READ,"message":"File access is disabled."}),
            );
        }
        if resource["_tag"] == "project-favicon" {
            return workspace::favicon(app, owner, resource).await.map_err(
                |_| json!({"_tag":"AssetProjectFaviconNotFoundError","resource":resource}),
            );
        }
        return workspace::issue(app, owner, resource)
            .await
            .map_err(|_| json!({"_tag":"AssetWorkspaceAssetNotFoundError","resource":resource}));
    }
    let error = match tag.as_str() {
        "attachments.createUploadUrl" => {
            json!({"_tag":"AttachmentUploadSigningKeyError","cause":"Cannot prepare upload"})
        }
        "assets.createUrl" => {
            json!({"_tag":"AssetAttachmentNotFoundError","resource":input["resource"]})
        }
        "assets.persistChatAttachments" => {
            json!({"_tag":"PersistChatAttachmentsError","message":"Cannot persist these images."})
        }
        _ => {
            json!({"_tag":"EnvironmentAuthorizationError","requiredScope":"orchestration:operate","message":"Cannot remove this upload."})
        }
    };
    let app = app.clone();
    let slot = app
        .assets
        .transfers
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| error.clone())?;
    tokio::task::spawn_blocking(move || -> Result<Value> {
        let _slot = slot;
        match tag.as_str() {
            "attachments.createUploadUrl" => {
                app.assets.issue(owner, Grant::Upload(prepare(&input)?))
            }
            "assets.persistChatAttachments" => persist(&app, &input),
            "attachments.delete" => {
                let id = required(&input, "attachmentId")?;
                remove_draft(&app, id, false)?;
                Ok(Value::Null)
            }
            _ => {
                let resource = &input["resource"];
                ensure!(resource["_tag"] == "attachment", "Unsupported asset");
                let id = required(resource, "attachmentId")?;
                if resource["renderIntent"] == "mcp-app" {
                    return document::grant(&app, owner, resource, id);
                }
                let (meta, _) = metadata(&*app.store.connection()?, id)?;
                ensure!(
                    app.assets.path(&meta)?.symlink_metadata()?.is_file(),
                    "Missing attachment"
                );
                app.assets.issue(
                    owner,
                    Grant::Read {
                        id: id.to_owned(),
                        inline: resource["disposition"] == "inline"
                            || (meta["type"] == "image" && resource["disposition"] != "attachment"),
                    },
                )
            }
        }
    })
    .await
    .map_err(|_| error.clone())?
    .map_err(|_| error)
}

async fn stage(app: &App, meta: Value, body: Body) -> Result<Staged> {
    let size = size(&meta)?;
    let (file, temp) = tempfile::NamedTempFile::new_in(&app.assets.dir)?.into_parts();
    let mut file = tokio::fs::File::from_std(file);
    let mut stream = body.into_data_stream();
    let mut count = 0;
    let mut digest = Sha256::new();
    let mut prefix = Vec::new();
    while let Some(data) = stream.next().await {
        let data = data?;
        count += data.len() as u64;
        ensure!(count <= size, "Upload too large");
        prefix.extend(data.iter().take(12 - prefix.len()));
        digest.update(&data);
        file.write_all(&data).await?;
    }
    ensure!(
        count == size && (meta["type"] != "image" || image_matches(&meta, &prefix)),
        "Invalid attachment"
    );
    file.flush().await?;
    file.sync_all().await?;
    Ok(Staged {
        meta,
        temp,
        digest: digest.finalize().to_vec(),
    })
}
pub async fn upload(State(app): State<App>, Param(key): Param<String>, body: Body) -> StatusCode {
    let Some(Token {
        owner,
        grant: Grant::Upload(meta),
        ..
    }) = app.assets.token(&key, true)
    else {
        return StatusCode::NOT_FOUND;
    };
    if !app.auth.active_mcp(owner) {
        return StatusCode::NOT_FOUND;
    }
    let Ok(slot) = app.assets.transfers.clone().acquire_owned().await else {
        return StatusCode::SERVICE_UNAVAILABLE;
    };
    let Ok(Ok(item)) =
        tokio::time::timeout(Duration::from_secs(120), stage(&app, meta, body)).await
    else {
        return StatusCode::BAD_REQUEST;
    };
    if !app.auth.active_mcp(owner) {
        return StatusCode::NOT_FOUND;
    }
    match tokio::task::spawn_blocking(move || {
        let _slot = slot;
        publish(&app, vec![item], Some(&key))
    })
    .await
    {
        Ok(Ok(true)) => StatusCode::NO_CONTENT,
        Ok(Ok(false)) => StatusCode::NOT_FOUND,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}
pub async fn download(
    State(app): State<App>,
    Param((key, name)): Param<(String, String)>,
    headers: axum::http::HeaderMap,
) -> Response {
    let Some(Token { owner, grant, .. }) = app.assets.token(&key, false) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !app.auth.active_mcp(owner) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Ok(slot) = app.assets.transfers.clone().acquire_owned().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    if headers.get(header::ORIGIN).is_some_and(|h| h == "null")
        && !matches!(&grant, Grant::Workspace(w) if w.allows_related(&name))
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Grant::Document { id, proof } = grant {
        // A readable fetch must never receive the port handshake credential.
        let header = |name: &str| headers.get(name).and_then(|h| h.to_str().ok());
        if id != name
            || header("sec-fetch-mode") != Some("navigate")
            || !matches!(header("sec-fetch-dest"), Some("iframe" | "frame"))
        {
            return StatusCode::NOT_FOUND.into_response();
        }
        return tokio::task::spawn_blocking(move || {
            let _slot = slot;
            document::read(&app, &id, &proof)
        })
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_else(|| StatusCode::NOT_FOUND.into_response());
    }
    let Ok(Ok(response)) = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let range = headers
            .get(header::RANGE)
            .and_then(|value| value.to_str().ok());
        match grant {
            Grant::Read { id, inline } if id == name => app
                .assets
                .load(&app, &id)
                .map(|(meta, bytes)| preview::signed_file(meta, bytes, inline, range)),
            Grant::Workspace(workspace) => workspace.response(&name, range),
            _ => anyhow::bail!("Unknown asset"),
        }
    })
    .await
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    response
}
pub(crate) fn file_response(meta: Value, bytes: Vec<u8>, inline: bool) -> Response {
    if inline && meta["cadreRender"] == 1 && meta["mimeType"] == "text/html" {
        return ([(header::CONTENT_TYPE,"text/html; charset=utf-8"),(header::REFERRER_POLICY,"no-referrer"),
            (header::CACHE_CONTROL,"private, no-store"),(header::X_CONTENT_TYPE_OPTIONS,"nosniff"),
            (header::CONTENT_SECURITY_POLICY,"sandbox allow-scripts; default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; base-uri 'none'; form-action 'none'")],bytes).into_response();
    }
    let image = image_matches(&meta, &bytes);
    download_response(meta, bytes, inline, image)
}

fn download_response(meta: Value, bytes: Vec<u8>, inline: bool, image: bool) -> Response {
    let mime = if image {
        meta["mimeType"].as_str().unwrap()
    } else {
        "application/octet-stream"
    };
    let mode = if image && inline {
        "inline"
    } else {
        "attachment"
    };
    let encoded: String =
        url::form_urlencoded::byte_serialize(meta["name"].as_str().unwrap_or("file").as_bytes())
            .collect();
    (
        [
            (header::CONTENT_TYPE, mime),
            (
                header::CONTENT_DISPOSITION,
                &format!("{mode}; filename*=UTF-8''{}", encoded.replace('+', "%20")),
            ),
            (header::CACHE_CONTROL, "private, no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; sandbox",
            ),
        ],
        bytes,
    )
        .into_response()
}

// Import paths are always allocated locally. Roll back files together with the enclosing
// thread transaction. Replaying a committed import never reaches this guard.
#[derive(Default)]
pub(crate) struct Incoming(Vec<PathBuf>);
impl Drop for Incoming {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = fs::remove_file(path);
        }
    }
}
impl Incoming {
    pub(crate) fn committed(mut self) {
        self.0.clear();
    }
    pub(crate) fn restore(
        &mut self,
        db: &Connection,
        assets: &Assets,
        file: &Value,
        remaining: &mut u64,
    ) -> Result<Value> {
        let mut meta = prepare(file)?;
        let len = size(&meta)?;
        *remaining = remaining.checked_sub(len).context("Transfer too large")?;
        let bytes = STANDARD.decode(required(file, "data")?)?;
        let digest = Sha256::digest(&bytes);
        ensure!(
            bytes.len() as u64 == len
                && file["sha256"] == STANDARD.encode(digest)
                && (meta["type"] != "image" || image_matches(&meta, &bytes)),
            "Invalid transferred attachment"
        );
        if let Some(source) = file.get("source") {
            ensure!(
                meta["type"] == "file" && source == &json!({"_tag":"pasted-text"}),
                "Unknown file source"
            );
            meta["source"] = source.clone();
        }
        let path = assets.path(&meta)?;
        let mut tmp = tempfile::NamedTempFile::new_in(&assets.dir)?;
        tmp.write_all(&bytes)?;
        tmp.as_file().sync_all()?;
        db.execute(
            "INSERT INTO cadre_attachments(id,metadata,digest,pending_since) VALUES(?1,?2,?3,NULL)",
            params![required(&meta, "id")?, meta.to_string(), &digest[..]],
        )?;
        tmp.persist_noclobber(&path)?;
        self.0.push(path);
        Ok(meta)
    }
}
impl Assets {
    pub(crate) fn transfer(
        &self,
        db: &Connection,
        meta: &Value,
        remaining: &mut u64,
    ) -> Result<Value> {
        let id = required(meta, "id")?;
        let (mut stored, digest) = metadata(db, id)?;
        if meta["source"] == json!({"_tag":"pasted-text"}) && stored["type"] == "file" {
            stored["source"] = meta["source"].clone();
        }
        ensure!(*meta == stored, "Altered attachment");
        *remaining = remaining
            .checked_sub(size(meta)?)
            .context("Transfer too large")?;
        let (_, data) = self.read_verified(stored, digest)?;
        let mut out = meta.clone();
        out.as_object_mut()
            .context("Invalid attachment")?
            .remove("id");
        out["sha256"] = json!(STANDARD.encode(Sha256::digest(&data)));
        out["data"] = json!(STANDARD.encode(data));
        Ok(out)
    }
}
impl Assets {
    pub(crate) fn peer_upload(&self, owner: Uuid, input: &Value) -> Result<Value> {
        let mut meta = prepare(input)?;
        ensure!(
            meta["type"] == "file"
                && matches!(
                    meta["mimeType"].as_str(),
                    Some("application/x-git-bundle" | "application/x-tar")
                ),
            "Unsupported transfer"
        );
        meta["peerOwner"] = json!(owner);
        self.issue(owner, Grant::Upload(meta))
    }
    pub(crate) fn peer_tar(&self, app: &App, owner: Uuid, id: &str) -> Result<Vec<u8>> {
        let (meta, digest) = metadata(&*app.store.connection()?, id)?;
        ensure!(
            meta["peerOwner"] == owner.to_string() && meta["mimeType"] == "application/x-tar",
            "Not this peer's folder"
        );
        Ok(self.read_verified(meta, digest)?.1)
    }
    pub(crate) fn peer_bundle(&self, app: &App, owner: Uuid, id: &str) -> Result<PathBuf> {
        let (meta, digest) = metadata(&*app.store.connection()?, id)?;
        ensure!(
            meta["peerOwner"] == owner.to_string()
                && meta["mimeType"] == "application/x-git-bundle",
            "Not this peer's bundle"
        );
        let path = self.path(&meta)?;
        self.read_verified(meta, digest)?;
        Ok(path)
    }
    pub(crate) fn discard_peer(&self, app: &App, owner: Uuid, id: &str) -> Result<()> {
        let (meta, _) = metadata(&*app.store.connection()?, id)?;
        ensure!(
            meta["peerOwner"] == owner.to_string(),
            "Not this peer's upload"
        );
        remove_draft(app, id, false)
    }
}

pub(crate) struct GuestFile(Staged);

impl GuestFile {
    pub(crate) async fn stage(app: &App, name: &str, mime: &str, bytes: Vec<u8>) -> Result<Self> {
        let mime = mime
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let image = mime.starts_with("image/");
        let mime = if !image && (mime.is_empty() || mime.len() > 100) {
            "application/octet-stream"
        } else {
            &mime
        };
        let safe:String=name.trim().chars().take(255).map(|c|if c.is_control()||matches!(c,'/'|'\\'|'\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'){'_'}else{c}).collect();
        let meta = prepare(&json!({"name":if safe.is_empty(){"file"}else{&safe},
        "type":if image{"image"}else{"file"},"mimeType":mime,"sizeBytes":bytes.len()}))?;
        Ok(Self(stage(app, meta, Body::from(bytes)).await?))
    }
    pub(crate) fn len(&self) -> u64 {
        self.0.meta["sizeBytes"].as_u64().unwrap_or_default()
    }
    pub(crate) fn save(
        self,
        guard: &mut Incoming,
        db: &Connection,
        assets: &Assets,
    ) -> Result<Value> {
        let Staged { meta, temp, digest } = self.0;
        let path = assets.path(&meta)?;
        // Pending files expire with the 24-hour share. Approval pins them in the message transaction.
        db.execute("INSERT INTO cadre_attachments(id,metadata,digest,pending_since) VALUES(?1,?2,?3,unixepoch())",
            params![required(&meta,"id")?,meta.to_string(),digest])?;
        temp.persist_noclobber(&path)?;
        guard.0.push(path);
        Ok(meta)
    }
}

pub(crate) fn prepare_turn(app: &App, session: Uuid, upload: &Value) -> Result<Value> {
    let mut grant = if matches!(
        upload["mimeType"].as_str(),
        Some("application/x-git-bundle" | "application/x-tar")
    ) && app.git.as_ref().is_some_and(|g| g.write)
    {
        app.assets.peer_upload(session, upload)?
    } else {
        let mut meta = prepare(upload)?;
        meta["turnOwner"] = json!(session);
        app.assets.issue(session, Grant::Upload(meta))?
    };
    grant["uploadUrl"] = json!(format!(
        "http://127.0.0.1:{}{}",
        app.port,
        required(&grant, "relativeUrl")?
    ));
    Ok(grant)
}
pub(crate) fn validate_turn_uploads(app: &App, session: Uuid, items: &Value) -> Result<()> {
    let files = items
        .as_array()
        .filter(|f| f.len() <= 8)
        .context("Invalid attachment list")?;
    if files.is_empty() {
        return Ok(());
    }
    let db = app.store.connection()?;
    for item in files {
        let (meta, _) = metadata(&db, required(item, "id")?)?;
        ensure!(
            meta["turnOwner"] == session.to_string(),
            "Attachment belongs to another turn"
        );
    }
    Ok(())
}
pub(crate) fn discard_turn(app: &App, session: Uuid, id: &str) -> Result<Value> {
    let (meta, _) = metadata(&*app.store.connection()?, id)?;
    ensure!(
        meta["turnOwner"] == session.to_string() || meta["peerOwner"] == session.to_string(),
        "Not this turn's upload"
    );
    remove_draft(app, id, false)?;
    Ok(json!({"attachmentId":id,"discarded":true}))
}

#[cfg(test)]
mod handoff_tests {
    use super::*;

    #[test]
    fn an_incomplete_transfer_leaves_no_files_or_claims() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let home = temp.path().canonicalize()?;
        let assets = Assets::new(&home, true)?;
        let store = crate::store::Store::editable(&home)?;
        let mut db = store.connection()?;
        let bytes = b"draft";
        let mut file = json!({"type":"file","name":"draft.txt","sizeBytes":bytes.len(),"mimeType":"text/plain",
            "data":STANDARD.encode(bytes),"sha256":STANDARD.encode(Sha256::digest(bytes))});
        {
            let tx = db.transaction()?;
            let mut batch = Incoming::default();
            let mut left = 10;
            let meta = batch.restore(&tx, &assets, &file, &mut left)?;
            assert_eq!(fs::read(assets.path(&meta)?)?, bytes);
            assert_eq!(assets.transfer(&tx, &meta, &mut left)?, file);
            file["data"] = json!(STANDARD.encode(b"other"));
            let mut limit = 5;
            assert!(batch.restore(&tx, &assets, &file, &mut limit).is_err());
        }
        assert_eq!(fs::read_dir(&assets.dir)?.count(), 0);
        assert_eq!(
            db.query_row("SELECT count(*) FROM cadre_attachments", [], |r| r
                .get::<_, usize>(0))?,
            0
        );
        Ok(())
    }
}
