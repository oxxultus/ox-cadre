use super::*;
use std::{
    fs::OpenOptions,
    io::Write,
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
    GetFileInformationByHandle, ReplaceFileW,
};

fn denied() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}

// Keep every directory pinned without FILE_SHARE_DELETE while resolving descendants.
// OPEN_REPARSE_POINT rejects junctions as well as file and directory symlinks.
struct Parent {
    _handles: Vec<File>,
    path: PathBuf,
}
fn parent(root: &Path, path: &Path, create: bool) -> io::Result<Parent> {
    if path.is_absolute()
        || path
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
        || path.iter().any(|p| {
            p.to_str().is_none_or(|s| {
                s.contains(':') || s.ends_with([' ', '.']) || s.eq_ignore_ascii_case(".git")
            })
        })
    {
        return Err(denied());
    }
    let mut current = root.canonicalize()?;
    let mut handles = Vec::new();
    let dir = path.parent().ok_or_else(denied)?;
    for name in std::iter::once(None).chain(dir.iter().map(Some)) {
        if let Some(name) = name {
            current.push(name);
        }
        let pin = || {
            OpenOptions::new()
                .access_mode(FILE_READ_ATTRIBUTES)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(&current)
        };
        let handle = match pin() {
            Err(e) if create && name.is_some() && e.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&current)?;
                pin()?
            }
            handle => handle?,
        };
        let meta = handle.metadata()?;
        if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(denied());
        }
        handles.push(handle);
    }
    Ok(Parent {
        _handles: handles,
        path: current.join(path.file_name().ok_or_else(denied)?),
    })
}

fn regular(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(denied());
    }
    Ok(file)
}

pub(in crate::files) fn open(root: &Path, path: &Path) -> io::Result<File> {
    regular(&parent(root, path, false)?.path)
}

pub(in crate::files) fn remove(root: &Path, path: &Path) -> Result<()> {
    let target = parent(root, path, false)?;
    drop(regular(&target.path)?);
    fs::remove_file(&target.path)?;
    Ok(())
}

fn replace(path: &Path, temporary: &Path) -> io::Result<()> {
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let (path, temporary) = (wide(path), wide(temporary));
    // Both UTF-16 buffers are NUL terminated and live through the call. Windows preserves the original ACL.
    if unsafe {
        ReplaceFileW(
            path.as_ptr(),
            temporary.as_ptr(),
            std::ptr::null(),
            0,
            std::ptr::null(),
            std::ptr::null(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(in crate::files) fn write(root: &Path, path: &Path, input: &Value) -> Result<Value> {
    let (text, expected) = edit(input)?;
    let target = match parent(root, path, expected.is_none()) {
        Err(e) if expected.is_some() && e.kind() == io::ErrorKind::NotFound => {
            bail!("changed_on_disk")
        }
        result => result?,
    };
    let snapshot = || -> Result<_> {
        let file = match regular(&target.path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                ensure!(expected.is_none(), "changed_on_disk");
                return Ok(None);
            }
            result => result?,
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // The open File owns the handle, and info is writable for the duration of the call.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(io::Error::last_os_error().into());
        }
        ensure!(info.nNumberOfLinks == 1, "path_not_file");
        let meta = file.metadata()?;
        ensure!(!meta.permissions().readonly(), "File is read only");
        let (original, _, more, bom) = contents(file, MAX_READ)?;
        ensure!(!more, "Large file");
        check_revision(&original, text, expected)?;
        Ok(Some((
            info.dwVolumeSerialNumber,
            info.nFileIndexHigh,
            info.nFileIndexLow,
            meta.last_write_time(),
            Sha256::digest(original.as_bytes()),
            bom,
        )))
    };
    let before = snapshot()?;
    let mut file = tempfile::Builder::new()
        .prefix(".cadre-save-")
        .tempfile_in(target.path.parent().context("Invalid directory")?)?;
    if before.as_ref().is_some_and(|s| s.5) && !text.as_bytes().starts_with(BOM) {
        ensure!(text.len() + BOM.len() <= MAX_READ, "Large file");
        file.write_all(BOM)?;
    }
    file.write_all(text.as_bytes())?;
    file.as_file().sync_all()?;
    let tmp = file.into_temp_path();
    ensure!(snapshot()? == before, "changed_on_disk");
    if before.is_some() {
        replace(&target.path, &tmp)?;
    } else {
        tmp.persist_noclobber(&target.path)?;
    }
    Ok(json!({"relativePath":path}))
}
