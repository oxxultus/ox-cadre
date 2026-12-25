//! No-project handoffs carry one private folder in an uncompressed tar archive.
use super::*;
use std::{
    collections::HashSet,
    fs,
    io::{self, Read},
    path::Path,
};

const MAX_BYTES: u64 = 50 * 1024 * 1024;
const MAX_ENTRIES: usize = 10_000;

fn allowed(name: &str) -> bool {
    !matches!(name, "" | "." | "..")
        && !name.eq_ignore_ascii_case(".git")
        && !name.contains(['\\', ':', '\0'])
}
fn excluded(name: &str) -> bool {
    name == "node_modules" || name == ".env" || name.starts_with(".env.")
}

pub(super) fn folder<'a>(app: &App, t: &'a Value) -> Option<&'a str> {
    let path = t["worktreePath"].as_str()?;
    let root = Path::new(app.config["scratchWorkspaceRoot"].as_str()?);
    (Path::new(path).parent() == Some(root) && !Path::new(path).join(".git").exists())
        .then_some(path)
}
pub(super) fn pack(root: &Path, dir: &Path) -> Result<Vec<u8>> {
    ensure!(
        dir.parent() == Some(root)
            && dir.canonicalize()? == dir
            && dir.is_dir()
            && !dir.join(".git").try_exists()?,
        "Invalid scratch folder"
    );
    let walk = ignore::WalkBuilder::new(dir)
        .hidden(false)
        .parents(false)
        .git_global(false)
        .git_exclude(false)
        .ignore(false)
        .require_git(false)
        .follow_links(false)
        .filter_entry(|e| e.depth() == 0 || e.file_name().to_str().is_none_or(|s| !excluded(s)))
        .build();
    let mut out = tar::Builder::new(Vec::new());
    for (n, item) in walk.enumerate() {
        let item = item?;
        ensure!(
            n < MAX_ENTRIES && item.error().is_none(),
            "Invalid scratch folder"
        );
        let path = item.path();
        let name = path
            .strip_prefix(dir)?
            .to_str()
            .context("Invalid filename")?;
        let meta = fs::symlink_metadata(path)?;
        ensure!(
            meta.is_dir() || meta.is_file(),
            "Links and special files cannot move"
        );
        ensure!(path.canonicalize()? == path, "Scratch folder changed");
        let mut header = tar::Header::new_gnu();
        header.set_metadata(&meta);
        header.set_uid(0);
        header.set_gid(0);
        ensure!(header.mode()? & 0o7000 == 0, "Invalid file permissions");
        if n == 0 {
            // The T3 reader checks the first two bytes before parsing a tar stream.
            header.as_mut_bytes()[..2].copy_from_slice(b"./");
            header.set_cksum();
            out.append(&header, io::empty())?;
        } else {
            ensure!(name.split('/').all(allowed), "Invalid filename");
            if meta.is_dir() {
                out.append_data(&mut header, name, io::empty())?;
            } else {
                let file = fs::File::open(path)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    let opened = file.metadata()?;
                    ensure!(
                        opened.nlink() == 1
                            && opened.dev() == meta.dev()
                            && opened.ino() == meta.ino(),
                        "Changed or linked file"
                    );
                }
                ensure!(
                    meta.len() <= MAX_BYTES.saturating_sub(out.get_ref().len() as u64),
                    "Scratch folder too large"
                );
                out.append_data(&mut header, name, file.take(meta.len()))?;
            }
        }
        ensure!(
            out.get_ref().len() as u64 <= MAX_BYTES,
            "Scratch folder too large"
        );
    }
    let bytes = out.into_inner()?;
    ensure!(bytes.len() as u64 <= MAX_BYTES, "Scratch archive too large");
    Ok(bytes)
}
pub(super) fn unpack(root: &Path, bytes: &[u8]) -> Result<tempfile::TempDir> {
    ensure!(
        bytes.starts_with(b"./") && bytes.len() as u64 <= MAX_BYTES && root.canonicalize()? == root,
        "Invalid scratch archive"
    );
    let dir = tempfile::Builder::new().prefix("move-").tempdir_in(root)?;
    let mut archive = tar::Archive::new(bytes);
    let mut paths = HashSet::new();
    let mut total = 0;
    let mut root_seen = false;
    for raw in archive.entries()? {
        let mut entry = raw?;
        let ty = entry.header().entry_type();
        let mode = entry.header().mode()?;
        let raw = String::from_utf8(entry.path_bytes().into_owned())?;
        if !root_seen {
            ensure!(
                raw == "./" && ty.is_dir() && entry.size() == 0,
                "Missing root directory"
            );
            root_seen = true;
            continue;
        }
        let name = raw.strip_prefix("./").unwrap_or(&raw);
        let name = name.strip_suffix('/').unwrap_or(name);
        ensure!(
            (ty.is_dir() || ty == tar::EntryType::Regular)
                && mode & 0o7000 == 0
                && name.split('/').all(|s| allowed(s) && !excluded(s))
                && paths.len() < MAX_ENTRIES
                && paths.insert(name.to_owned()),
            "Unsupported archive entry"
        );
        ensure!(entry.size() <= MAX_BYTES - total, "Archive too large");
        total += entry.size();
        let path = dir.path().join(name);
        if ty.is_dir() {
            ensure!(entry.size() == 0, "Invalid directory");
            fs::create_dir(path)?;
        } else {
            let mut file = fs::File::create_new(&path)?;
            ensure!(
                io::copy(&mut entry, &mut file)? == entry.size(),
                "Incomplete file"
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                file.set_permissions(fs::Permissions::from_mode(mode & 0o777))?;
            }
            file.sync_all()?;
        }
    }
    ensure!(root_seen, "Empty archive");
    Ok(dir)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scratch_preserves_empty_folders_and_excludes_secrets_and_links() -> Result<()> {
        let home = tempfile::tempdir()?;
        let root = home.path().canonicalize()?;
        let dir = root.join("one");
        fs::create_dir_all(dir.join("empty"))?;
        for name in ["keep", ".env", ".env.local", "ignored"] {
            fs::write(dir.join(name), name)?;
        }
        fs::write(dir.join(".gitignore"), "ignored\n")?;
        let bytes = pack(&root, &dir)?;
        let restored = unpack(&root, &bytes)?;
        assert!(restored.path().join("empty").is_dir());
        assert_eq!(fs::read_to_string(restored.path().join("keep"))?, "keep");
        assert_eq!(fs::read_dir(restored.path())?.count(), 3);
        let mut invalid = bytes.clone();
        invalid[512 + 156] = b'2';
        let mut header = tar::Header::new_gnu();
        header.as_mut_bytes().copy_from_slice(&invalid[512..1024]);
        header.set_cksum();
        invalid[512..1024].copy_from_slice(header.as_bytes());
        assert!(unpack(&root, &invalid).is_err());
        assert_eq!(fs::read_dir(&root)?.count(), 2);
        Ok(())
    }
}
