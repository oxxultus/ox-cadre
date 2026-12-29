use super::*;
use std::{
    fs::File,
    io::{self, Read},
};

use sha2::{Digest, Sha256};

const MAX_READ: usize = 1024 * 1024;
const BOM: &[u8] = b"\xef\xbb\xbf";

#[cfg(unix)]
fn parent(root: &Path, path: &Path, create: bool) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags, mkdirat, open, openat};
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut dir: File = open(root, flags, Mode::empty())?.into();
    // Resolve from open directories, so swapping a parent for a symlink cannot redirect the write.
    for part in path.parent().unwrap_or(Path::new("")).iter() {
        let next = match openat(&dir, part, flags, Mode::empty()) {
            Err(rustix::io::Errno::NOENT) if create => {
                mkdirat(&dir, part, Mode::from_raw_mode(0o755))?;
                openat(&dir, part, flags, Mode::empty())?
            }
            result => result?,
        };
        dir = next.into();
    }
    Ok(dir)
}

#[cfg(unix)]
fn open_file(dir: &File, name: &std::ffi::OsStr) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags, openat};
    Ok(openat(
        dir,
        name,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    )?
    .into())
}

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(super) use windows::{open, remove, write};

#[cfg(not(windows))]
pub(super) fn open(root: &Path, path: &Path) -> io::Result<File> {
    #[cfg(unix)]
    {
        open_file(&parent(root, path, false)?, path.file_name().unwrap())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let file = root.join(path);
        if !file.canonicalize()?.starts_with(root) || !file.is_file() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        File::open(file)
    }
}

fn contents(file: File, limit: usize) -> Result<(String, u64, bool, bool)> {
    let meta = file.metadata()?;
    ensure!(meta.is_file(), "path_not_file");
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    let more = bytes.len() > limit;
    let size = if more { meta.len() } else { bytes.len() as u64 };
    bytes.truncate(limit);
    ensure!(!bytes.contains(&0), "binary_file");
    let has_bom = bytes.starts_with(BOM);
    let bytes = bytes.strip_prefix(BOM).unwrap_or(&bytes);
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(e) if more && e.error_len().is_none() => {
            std::str::from_utf8(&bytes[..e.valid_up_to()])?
        }
        _ => bail!("binary_file"),
    };
    Ok((text.to_owned(), size, more, has_bom))
}

pub(super) fn search_text(root: &Path, path: &Path) -> Result<String> {
    let file = open(root, path)?;
    ensure!(file.metadata()?.len() <= MAX_READ as u64, "Large file");
    Ok(contents(file, MAX_READ)?.0)
}

pub(super) fn read(app: &App, root: &Path, raw: &str, input: &Value) -> Result<Value> {
    let file = preview_path(app, root, raw, true).and_then(|(base, path)| Ok(open(&base, &path)?));
    let (text, size, truncated, exists) = match file {
        Err(e)
            if input["allowMissing"] == true
                && e.downcast_ref::<io::Error>()
                    .is_some_and(|err| err.kind() == io::ErrorKind::NotFound) =>
        {
            (String::new(), 0, false, false)
        }
        result => {
            let (text, size, truncated, _) = contents(result?, MAX_READ)?;
            (text, size, truncated, true)
        }
    };
    let mut result = json!({"relativePath":raw,"contents":text,"byteLength":size,"truncated":truncated,"exists":exists});
    if Path::new(raw).is_absolute() {
        result["readOnly"] = json!(true);
    }
    ensure!(
        result.to_string().len() < 4 * 1024 * 1024 - 4096,
        "Encoded response too large"
    );
    Ok(result)
}

fn edit(input: &Value) -> Result<(&str, Option<&Vec<Value>>)> {
    let text = input["contents"].as_str().context("Missing contents")?;
    ensure!(!text.contains('\0'), "binary_file");
    ensure!(text.len() <= MAX_READ, "Large file");
    let expected = input
        .get("ifRevisions")
        .map(|v| v.as_array().context("Invalid revisions"))
        .transpose()?;
    Ok((text, expected))
}

fn check_revision(original: &str, text: &str, expected: Option<&Vec<Value>>) -> Result<()> {
    if let Some(revisions) = expected {
        let rev = format!(
            "{}:{:x}",
            original.encode_utf16().count(),
            Sha256::digest(original.as_bytes())
        );
        ensure!(
            original == text || revisions.iter().any(|v| v == &rev),
            "changed_on_disk"
        );
    }
    Ok(())
}

#[cfg(unix)]
pub(super) fn write(root: &Path, path: &Path, input: &Value) -> Result<Value> {
    use rustix::fs::{AtFlags, Mode, OFlags, openat, renameat, unlinkat};
    use std::{
        io::Write,
        os::unix::fs::{MetadataExt, PermissionsExt},
    };
    let (text, expected) = edit(input)?;
    let dir = match parent(root, path, expected.is_none()) {
        Err(e) if expected.is_some() && e.kind() == io::ErrorKind::NotFound => {
            bail!("changed_on_disk")
        }
        result => result?,
    };
    let name = path.file_name().context("Invalid file")?;
    let snapshot = || -> Result<_> {
        match open_file(&dir, name) {
            Ok(file) => {
                let meta = file.metadata()?;
                ensure!(meta.is_file() && meta.nlink() == 1, "path_not_file");
                ensure!(meta.mode() & 0o222 != 0, "File is read only");
                let (original, _, more, has_bom) = contents(file, MAX_READ)?;
                ensure!(!more, "Large file");
                let stamp = (
                    meta.dev(),
                    meta.ino(),
                    meta.len(),
                    meta.mtime(),
                    meta.mtime_nsec(),
                    meta.ctime(),
                    meta.ctime_nsec(),
                    meta.mode(),
                    has_bom,
                );
                check_revision(&original, text, expected)?;
                Ok(Some(stamp))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                ensure!(expected.is_none(), "changed_on_disk");
                Ok(None)
            }
            Err(e) => Err(e.into()),
        }
    };
    let before = snapshot()?;
    let tmp = format!(".cadre-save-{}", uuid::Uuid::new_v4());
    let mut file: File = openat(
        &dir,
        tmp.as_str(),
        OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o600),
    )?
    .into();
    let result = (|| -> Result<()> {
        if before.is_some_and(|old| old.8) && !text.as_bytes().starts_with(BOM) {
            ensure!(text.len() + BOM.len() <= MAX_READ, "Large file");
            file.write_all(BOM)?;
        }
        file.write_all(text.as_bytes())?;
        if let Some(old) = before {
            file.set_permissions(fs::Permissions::from_mode(old.7 & 0o777))?;
        }
        file.sync_all()?;
        ensure!(before == snapshot()?, "changed_on_disk");
        renameat(&dir, tmp.as_str(), &dir, name)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = unlinkat(&dir, tmp.as_str(), AtFlags::empty());
    }
    result?;
    Ok(json!({"relativePath":path}))
}

#[cfg(not(any(unix, windows)))]
pub(super) fn write(_: &Path, _: &Path, _: &Value) -> Result<Value> {
    bail!("Writes not supported on this platform")
}
