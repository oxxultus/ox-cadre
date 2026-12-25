use super::*;
use crate::{detail, files, git, project};
use std::fs::File;

#[derive(Clone)]
pub(super) struct Workspace {
    root: PathBuf,
    path: PathBuf,
    revision: String,
    pub(super) inline: bool,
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

    pub(super) fn load(&self) -> Result<(Value, Vec<u8>)> {
        let (file, revision) = Self::inspect(&self.root, &self.path)?;
        ensure!(revision == self.revision, "Asset changed");
        let mut bytes = Vec::new();
        file.take(50 * MIB + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= 50 * 1024 * 1024, "File too large");
        let name = self
            .path
            .file_name()
            .and_then(|s| s.to_str())
            .context("Invalid file name")?;
        Ok((
            json!({"name":name,"mimeType":files::image_type(&self.path)}),
            bytes,
        ))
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
    let input = Path::new(required(resource, "path")?);
    let path = if input.is_absolute() {
        input.strip_prefix(&root)?
    } else {
        input
    };
    let path = path.to_owned();
    let inline = resource["disposition"] != "attachment";
    let server = app.clone();
    tokio::task::spawn_blocking(move || {
        let (_, revision) = Workspace::inspect(&root, &path)?;
        let source = root.join(&path);
        let workspace = Workspace {
            root,
            path,
            revision: revision.clone(),
            inline,
        };
        let mut result = server.assets.issue(owner, Grant::Workspace(workspace))?;
        result["sourcePath"] = json!(source);
        result["fileRevision"] = json!(revision);
        Ok(result)
    })
    .await?
}
