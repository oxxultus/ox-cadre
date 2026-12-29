use super::*;
use crate::{detail, files, git, project};
use std::fs::File;

#[derive(Clone)]
pub(super) struct Workspace {
    root: PathBuf,
    path: PathBuf,
    revision: String,
    inline: bool,
    favicon: bool,
}
impl Workspace {
    fn inspect(root: &Path, path: &Path) -> Result<(File, String)> {
        let file = files::open_asset(root, path)?;
        let info = file.metadata()?;
        ensure!(info.is_file() && info.len() <= 50 * MIB, "File unavailable");
        let mut digest = Sha256::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            digest.update(info.dev().to_le_bytes());
            digest.update(info.ino().to_le_bytes());
        }
        digest.update(info.len().to_le_bytes());
        digest.update(
            info.modified()?
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
                .to_le_bytes(),
        );
        Ok((file, format!("{:x}", digest.finalize())))
    }

    pub(super) fn key(&self) -> &str {
        if self.favicon { &self.revision } else { "file" }
    }

    pub(super) fn response(&self) -> Result<Response> {
        let (file, revision) = Self::inspect(&self.root, &self.path)?;
        ensure!(revision == self.revision, "Asset changed");
        let mut bytes = Vec::new();
        let limit = if self.favicon { ICON_LIMIT } else { 50 * MIB };
        file.take(limit + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 <= limit, "File too large");
        let name = self
            .path
            .file_name()
            .and_then(|s| s.to_str())
            .context("Invalid file name")?;
        let mut meta = json!({"name":name,"mimeType":files::image_type(&self.path)});
        if !self.favicon {
            return Ok(file_response(meta, bytes, self.inline));
        }
        if name.to_ascii_lowercase().ends_with(".icns") {
            bytes = embedded_png(&bytes).context("No PNG icon")?.to_vec();
            meta["mimeType"] = json!("image/png");
        }
        let image = match meta["mimeType"].as_str() {
            Some("image/svg+xml") => std::str::from_utf8(&bytes).is_ok_and(|s| s.contains("<svg")),
            Some("image/x-icon") => bytes.starts_with(&[0, 0, 1, 0]),
            Some("image/avif") => matches!(bytes.get(4..12), Some(b"ftypavif" | b"ftypavis")),
            _ => image_matches(&meta, &bytes),
        };
        ensure!(image, "Invalid icon");
        Ok(download_response(meta, bytes, true, true))
    }
}

pub(super) async fn issue(app: &App, owner: Uuid, resource: &Value) -> Result<Value> {
    let cwd = if resource["_tag"] == "draft-workspace-file" {
        required(resource, "cwd")?.to_owned()
    } else {
        let id = required(resource, "threadId")?.to_owned();
        let server = app.clone();
        tokio::task::spawn_blocking(move||{
            let db=server.store.connection()?;
            let thread=detail::thread(&db,&id)?;
            let root:String=db.query_row("SELECT workspace_root FROM projection_projects WHERE project_id=?1 AND deleted_at IS NULL",
                [required(&thread,"projectId")?],|row|row.get(0))?;
            project::managed::cwd(&db,&thread,root,false)
        }).await??
    };
    let (root, _) = git::registered(app, &cwd).await?;
    let path = required(resource, "path")?.to_owned();
    let host = matches!(
        resource["_tag"].as_str(),
        Some("media-file" | "draft-workspace-file")
    );
    let inline = resource["disposition"] != "attachment";
    let server = app.clone();
    tokio::task::spawn_blocking(move || {
        let (root, path) = files::preview_path(&server, &root, &path, host)?;
        let (_, revision) = Workspace::inspect(&root, &path)?;
        let source = root.join(&path);
        let workspace = Workspace {
            root,
            path,
            revision: revision.clone(),
            inline,
            favicon: false,
        };
        let mut result = server.assets.issue(owner, Grant::Workspace(workspace))?;
        result["sourcePath"] = json!(source);
        result["fileRevision"] = json!(revision);
        Ok(result)
    })
    .await?
}

const ICON_LIMIT: u64 = 4 * MIB;
const ICON_CANDIDATES: &[&str] = &[
    "favicon.svg",
    "favicon.ico",
    "favicon.png",
    "public/favicon.svg",
    "public/favicon.ico",
    "public/favicon.png",
    "web/public/favicon.svg",
    "web/public/favicon.ico",
    "web/public/favicon.png",
    "app/favicon.ico",
    "app/favicon.png",
    "app/icon.svg",
    "app/icon.png",
    "app/icon.ico",
    "src/favicon.ico",
    "src/favicon.svg",
    "src/app/favicon.ico",
    "src/app/icon.svg",
    "src/app/icon.png",
    "assets/icon.svg",
    "assets/icon.png",
    "assets/logo.svg",
    "assets/logo.png",
    ".idea/icon.svg",
    "Resources/AppIcon.icns",
    "AppIcon.icns",
    "web/favicon.png",
    "static/favicon.svg",
    "static/favicon.ico",
    "static/favicon.png",
    "src/lib/assets/favicon.svg",
];

fn embedded_png(bytes: &[u8]) -> Option<&[u8]> {
    let mut chunks = bytes.strip_prefix(b"icns")?.get(4..)?;
    while !chunks.is_empty() {
        let length = u32::from_be_bytes(chunks.get(4..8)?.try_into().ok()?) as usize;
        let payload = chunks.get(8..length)?;
        if payload.starts_with(b"\x89PNG\r\n\x1a\n") {
            return Some(payload);
        }
        chunks = &chunks[length..];
    }
    None
}

pub(super) async fn favicon(app: &App, owner: Uuid, resource: &Value) -> Result<Value> {
    let cwd = required(resource, "cwd")?;
    let (root, _) = git::registered(app, cwd).await?;
    let server = app.clone();
    let cwd = cwd.to_owned();
    tokio::task::spawn_blocking(move || {
        // The path in the RPC is a cache hint. Only the stored override can select a file.
        let selected: Option<String> = server.store.connection()?.query_row(
            "SELECT favicon_path FROM projection_projects WHERE workspace_root IN (?1,?2)
             AND deleted_at IS NULL AND archived_at IS NULL ORDER BY workspace_root=?1 DESC LIMIT 1",
            params![cwd, root.to_str()],
            |row| row.get(0),
        )?;
        let inspect = |path: &str| -> Result<Workspace> {
            let path = Path::new(path);
            ensure!(
                files::image_type(path).is_some()
                || path.extension().is_some_and(|v| v.eq_ignore_ascii_case("icns")),
                "Invalid image"
            );
            let (file, revision) = Workspace::inspect(&root, path)?;
            ensure!(file.metadata()?.len() <= ICON_LIMIT, "Icon too large");
            Ok(Workspace {
                root: root.clone(),
                path: path.to_owned(),
                revision,
                inline: true,
                favicon: true,
            })
        };
        let icon = match selected {
            Some(path) => inspect(&path).ok(),
            None => {
                let config = project::configuration(&root).unwrap_or_default();
                config["iconPath"]
                    .as_str()
                    .into_iter()
                    .chain(ICON_CANDIDATES.iter().copied())
                    .find_map(|path| inspect(path).ok())
            }
        };
        match icon {
            Some(icon) => server.assets.issue(owner, Grant::Workspace(icon)),
            None => Ok(json!({
                "relativeUrl": "/api/assets/missing/project-favicon-missing",
                "expiresAt": Utc::now().timestamp_millis() + TTL,
            })),
        }
    }).await?
}
