//! Only a path leaves this handler. Draft conversations may not have a thread record yet.
use super::{App, Value, auth, json, required};
#[cfg(any(unix, windows))]
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

#[cfg(unix)]
fn folder(dir: &Path) -> anyhow::Result<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    let root = dir.join("pasted-secrets");
    if let Err(e) = fs::DirBuilder::new().mode(0o700).create(&root)
        && e.kind() != std::io::ErrorKind::AlreadyExists
    {
        return Err(e.into());
    }
    let meta = root.symlink_metadata()?;
    anyhow::ensure!(
        meta.is_dir() && meta.mode() & 0o077 == 0 && meta.uid() == dir.metadata()?.uid(),
        "Invalid secret directory"
    );
    Ok(root)
}

#[cfg(windows)]
fn folder(dir: &Path) -> anyhow::Result<PathBuf> {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    let root = dir.join("pasted-secrets");
    if let Err(e) = fs::create_dir(&root)
        && e.kind() != std::io::ErrorKind::AlreadyExists
    {
        return Err(e.into());
    }
    let meta = root.symlink_metadata()?;
    anyhow::ensure!(
        meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "Invalid secret directory"
    );
    Ok(root)
}

#[cfg(any(unix, windows))]
fn store(dir: &Path, text: &str) -> anyhow::Result<PathBuf> {
    let root = folder(dir)?;
    let mut pending = super::private_file(&root, "")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        anyhow::ensure!(
            pending.as_file().metadata()?.mode() & 0o077 == 0,
            "Unsafe secret file permissions"
        );
    }
    pending.write_all(text.as_bytes())?;
    pending.as_file().sync_all()?;
    let path = root.join(uuid::Uuid::new_v4().to_string());
    pending.persist_noclobber(&path)?;
    Ok(path)
}

#[cfg(any(unix, windows))]
pub(crate) fn sweep(app: &App) -> anyhow::Result<()> {
    let dir = &app.settings.dir;
    if !dir.join("pasted-secrets").try_exists()? {
        return Ok(());
    }
    for entry in fs::read_dir(folder(dir)?)? {
        let item = entry?;
        let name = item.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.starts_with(".pending-")
            && !uuid::Uuid::try_parse(name).is_ok_and(|id| id.to_string() == name)
        {
            continue;
        }
        let Ok(meta) = item.path().symlink_metadata() else {
            continue;
        };
        if meta.is_file()
            && meta
                .modified()?
                .elapsed()
                .is_ok_and(|a| a.as_secs() >= 86400)
        {
            fs::remove_file(item.path())?;
        }
    }
    Ok(())
}

pub(crate) fn temporary(app: &App, text: &str) -> anyhow::Result<tempfile::NamedTempFile> {
    #[cfg(any(unix, windows))]
    {
        let mut file = super::private_file(&folder(&app.settings.dir)?, "")?;
        file.write_all(text.as_bytes())?;
        Ok(file)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (app, text);
        anyhow::bail!("File delivery is unavailable.")
    }
}

pub(super) async fn save(
    app: &App,
    access: auth::Permissions,
    input: Value,
) -> Result<Value, Value> {
    if !access.editable {
        return Err(
            json!({"_tag":"EnvironmentAuthorizationError","requiredScope":"orchestration:operate","message":"Cannot store pasted credentials."}),
        );
    }
    let fail = |reason: &str| json!({"_tag":"SecretRequestError","reason":reason});
    let invalid = || fail("store_failed");
    if !required(&input, "threadId").is_ok_and(|s| s.len() <= 512)
        || input.as_object().is_none_or(|map| map.len() != 2)
    {
        return Err(invalid());
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = app;
        Err(invalid())
    }
    #[cfg(any(unix, windows))]
    {
        let _permit = app
            .readers
            .clone()
            .try_acquire_owned()
            .map_err(|_| invalid())?;
        let text = if let Some(reference) = input.get("reference") {
            if !access.providers_manage {
                return Err(super::generators::denied());
            }
            if !reference.is_object() {
                return Err(fail("reference_unreadable"));
            }
            tokio::time::timeout(
                std::time::Duration::from_secs(30),
                super::generators::resolve(app, reference),
            )
            .await
            .ok()
            .and_then(Result::ok)
            .ok_or_else(|| fail("reference_unreadable"))?
        } else {
            let value = required(&input, "value").map_err(|_| invalid())?;
            if value.encode_utf16().count() > 4096 {
                return Err(invalid());
            }
            value.to_owned()
        };
        let dir = app.settings.dir.clone();
        let file = tokio::task::spawn_blocking(move || store(&dir, &text))
            .await
            .ok()
            .and_then(Result::ok)
            .ok_or_else(invalid)?;
        Ok(json!({"file":file}))
    }
}
