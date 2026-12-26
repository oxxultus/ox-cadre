use super::*;
use std::collections::BTreeSet;
use std::io::{Cursor, Read};

const LIMIT: usize = 12 * 1024 * 1024;
const FILE_LIMIT: usize = 2 * 1024 * 1024;
pub(super) type Files = BTreeMap<String, Vec<u8>>;

pub(super) fn component(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 150
        && !s.starts_with('.')
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
}
fn safe(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 480
        && !path.contains(['\\', ':'])
        && !path.chars().any(char::is_control)
        && path.split('/').all(|s| {
            !matches!(s, "" | "." | "..")
                && !s.eq_ignore_ascii_case(".git")
                && s.len() <= 200
                && s.trim() == s
        })
}
#[derive(Default)]
struct Reader {
    linked: bool,
    catalog: bool,
    names: BTreeSet<String>,
    size: usize,
    files: Files,
    entries: usize,
}
impl Reader {
    fn add(&mut self, name: &str, mut src: impl Read) -> Result<()> {
        ensure!(
            safe(name) && self.names.insert(name.to_lowercase()),
            "Unsafe or duplicate file name"
        );
        // Provider caches also contain bundled assets. Downloads and copies keep the smaller limits.
        let (max_files, max_file, max_size) = if self.linked {
            (1024, 8 * 1024 * 1024, 32 * 1024 * 1024)
        } else {
            (512, FILE_LIMIT, LIMIT)
        };
        ensure!(self.files.len() < max_files, "Too many entries");
        let mut raw = Vec::new();
        Read::by_ref(&mut src)
            .take(max_file as u64 + 1)
            .read_to_end(&mut raw)?;
        self.size += raw.len();
        ensure!(
            raw.len() <= max_file && self.size <= max_size,
            "Extension exceeds size limit"
        );
        self.files.insert(name.to_string(), raw);
        Ok(())
    }
    fn walk(&mut self, dir: &Path, parent: &str, depth: u8) -> Result<()> {
        ensure!(
            depth < 16 && dir.symlink_metadata()?.is_dir(),
            "Invalid folder or symbolic link"
        );
        for entry in fs::read_dir(dir)? {
            self.entries += 1;
            ensure!(
                self.entries <= if self.linked { 2048 } else { 1024 },
                "Too many entries"
            );
            let e = entry?;
            let name = e
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("Invalid file name"))?;
            if name == ".git" || name == ".DS_Store" {
                continue;
            }
            let path = format!("{parent}{name}");
            ensure!(safe(&path), "Unsafe file name");
            let ty = e.file_type()?;
            if ty.is_dir() {
                self.walk(&e.path(), &format!("{path}/"), depth + 1)?
            } else {
                ensure!(ty.is_file(), "Links and special files are not allowed");
                if self.catalog {
                    if name == "SKILL.md" {
                        self.files.insert(path, Vec::new());
                        continue;
                    }
                    if !MANIFESTS.contains(&path.as_str())
                        && !matches!(path.as_str(), ".mcp.json" | "mcp.json")
                    {
                        continue;
                    }
                }
                #[cfg(unix)]
                let file = fs::File::from(rustix::fs::open(
                    e.path(),
                    rustix::fs::OFlags::RDONLY
                        | rustix::fs::OFlags::NOFOLLOW
                        | rustix::fs::OFlags::NONBLOCK,
                    rustix::fs::Mode::empty(),
                )?);
                #[cfg(not(unix))]
                let file = fs::File::open(e.path())?;
                let meta = file.metadata()?;
                ensure!(meta.is_file(), "Expected regular file");
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    ensure!(meta.nlink() == 1, "Hard links are not allowed");
                }
                self.add(&path, file)?;
            }
        }
        Ok(())
    }
}
pub(super) fn local(dir: &Path) -> Result<Files> {
    read_local(dir, false)
}
pub(super) fn read_local(dir: &Path, linked: bool) -> Result<Files> {
    ensure!(
        dir.is_absolute() && dir.parent().is_some(),
        "Select an absolute package folder"
    );
    let mut r = Reader {
        linked,
        ..Reader::default()
    };
    r.walk(dir, "", 0)?;
    Ok(r.files)
}
pub(super) fn digest(files: &Files) -> String {
    let mut hash = Sha256::new();
    for (name, data) in files {
        for bytes in [name.as_bytes(), data] {
            hash.update((bytes.len() as u64).to_le_bytes());
            hash.update(bytes);
        }
    }
    format!("{:x}", hash.finalize())
}
pub(super) fn archive(bytes: Vec<u8>, subdir: &str) -> Result<Files> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes))?;
    ensure!(zip.len() <= 16000, "Repository is too large");
    let mut r = Reader::default();
    for i in 0..zip.len() {
        let file = zip.by_index(i)?;
        if file.is_dir() {
            continue;
        }
        let (_, path) = file
            .name()
            .split_once('/')
            .context("Invalid archive root")?;
        let name = if subdir.is_empty() {
            path
        } else if let Some(n) = path.strip_prefix(subdir).and_then(|n| n.strip_prefix('/')) {
            n
        } else {
            continue;
        };
        ensure!(
            file.enclosed_name().is_some()
                && file
                    .unix_mode()
                    .is_none_or(|m| matches!(m & 0o170000, 0 | 0o100000)),
            "Archive contains a link or unsafe path"
        );
        let name = name.to_owned();
        r.add(&name, file)?;
    }
    ensure!(!r.files.is_empty(), "No files in this repository folder");
    Ok(r.files)
}

async fn get(url: String, max: usize) -> Result<Vec<u8>> {
    let client = reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(40))
        .user_agent("Cadre-Extension-Manager")
        .build()?;
    let mut response = client.get(url).send().await?;
    ensure!(
        response.status().is_success(),
        "GitHub returned {}",
        response.status()
    );
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            body.len() + chunk.len() <= max,
            "Download exceeds size limit"
        );
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

struct Github<'a> {
    repo: String,
    branch: &'a str,
    path: String,
}
fn github(value: &str) -> Result<Github<'_>> {
    let s = value.trim().trim_end_matches('/');
    let s = s
        .strip_prefix("https://github.com/")
        .or_else(|| s.strip_prefix("github.com/"))
        .unwrap_or(s);
    let parts = s.split('/').collect::<Vec<_>>();
    ensure!(
        parts.len() >= 2
            && parts.len() <= 18
            && component(parts[0])
            && component(parts[1])
            && (parts.len() == 2 || parts.len() >= 4 && parts[2] == "tree" && component(parts[3])),
        "Use owner/repo or a GitHub folder URL"
    );
    let path = parts.get(4..).unwrap_or_default().join("/");
    ensure!(path.is_empty() || safe(&path), "Invalid repository path");
    Ok(Github {
        repo: format!("{}/{}", parts[0], parts[1].trim_end_matches(".git")),
        branch: parts.get(3).copied().unwrap_or("HEAD"),
        path,
    })
}
pub(super) async fn resolve(value: &str) -> Result<Value> {
    let g = github(value)?;
    let json: Value = serde_json::from_slice(
        &get(
            format!(
                "https://api.github.com/repos/{}/commits/{}",
                g.repo, g.branch
            ),
            3 * 1024 * 1024,
        )
        .await?,
    )?;
    let sha = crate::command::required(&json, "sha")?;
    ensure!(
        sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid revision"
    );
    let v = &json["commit"]["verification"];
    ensure!(
        v["verified"] == true
            || matches!(
                v["reason"].as_str(),
                Some(
                    "unsigned"
                        | "unknown_key"
                        | "no_user"
                        | "unverified_email"
                        | "gpgverify_unavailable"
                        | "gpgverify_error"
                )
            ),
        "Commit signature validation failed"
    );
    Ok(json!({"revision":sha,"verified":v["verified"]==true,"repo":g.repo,"path":g.path}))
}
pub(super) async fn download(value: &str, sha: &str) -> Result<Vec<u8>> {
    let g = github(value)?;
    ensure!(
        sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid revision"
    );
    get(
        format!("https://codeload.github.com/{}/zip/{sha}", g.repo),
        32 * 1024 * 1024,
    )
    .await
}
pub(super) fn extract(bytes: Vec<u8>, value: &str) -> Result<Files> {
    archive(bytes, &github(value)?.path)
}

fn dirs(path: &Path) -> Vec<PathBuf> {
    let mut rows = vec![];
    if path.symlink_metadata().is_ok_and(|m| m.is_dir())
        && let Ok(entries) = fs::read_dir(path)
    {
        for dir in entries.flatten().take(512) {
            if dir.file_type().is_ok_and(|t| t.is_dir()) {
                rows.push(dir.path())
            }
        }
    }
    rows.sort();
    rows
}
pub(super) fn create_plugin(home: &Path) -> Result<PathBuf> {
    let parent = home.join("projects");
    fs::create_dir_all(&parent)?;
    ensure!(parent.symlink_metadata()?.is_dir(), "Unsafe plugin folder");
    let template = tempfile::Builder::new()
        .prefix("cadre-plugin-")
        .tempdir_in(parent)?;
    let root = template.path();
    fs::create_dir(root.join(".cadre-plugin"))?;
    fs::create_dir_all(root.join("skills/handoff"))?;
    fs::write(
        root.join(".cadre-plugin/plugin.json"),
        include_bytes!("../../../examples/cadre-plugin/.cadre-plugin/plugin.json"),
    )?;
    fs::write(
        root.join("skills/handoff/SKILL.md"),
        include_bytes!("../../../examples/cadre-plugin/skills/handoff/SKILL.md"),
    )?;
    Ok(template.keep())
}

pub(super) const MANIFESTS: [&str; 4] = [
    ".cadre-plugin/plugin.json",
    ".codex-plugin/plugin.json",
    ".claude-plugin/plugin.json",
    "plugin.json",
];
fn catalog_support(path: &Path) -> Result<bool> {
    let mut reader = Reader {
        linked: true,
        catalog: true,
        ..Reader::default()
    };
    reader.walk(path, "", 0)?;
    scan::has_components(&reader.files)
}

pub(super) fn discover_skills(home: &Path) -> Vec<Value> {
    let mut items = vec![];
    for (folder, agent) in [
        (".codex", "Codex"),
        (".agents", "Agents"),
        (".claude", "Claude Code"),
    ] {
        let root = home.join(folder);
        for path in dirs(&root.join("skills")) {
            if path
                .join("SKILL.md")
                .symlink_metadata()
                .is_ok_and(|m| m.is_file())
            {
                items.push(json!({"source":path,"name":path.file_name().unwrap().to_string_lossy(),"agent":agent,"kind":"skill"}))
            }
        }
    }
    items.truncate(512);
    items
}

pub(super) fn plugins(home: &Path) -> Vec<Value> {
    let mut items = vec![];
    for (folder, agent) in [
        (".codex", "Codex"),
        (".claude", "Claude Code"),
        (".agents", "Agents"),
    ] {
        let root = home.join(folder);
        for market in dirs(&root.join("plugins/cache")).into_iter().take(64) {
            for name in dirs(&market).into_iter().take(256) {
                if items.len() >= 512 {
                    return items;
                }
                let mut versions = dirs(&name);
                versions
                    .sort_by_cached_key(|p| semver::Version::parse(p.file_name()?.to_str()?).ok());
                for path in std::iter::once(&name).chain(versions.iter().rev()) {
                    if MANIFESTS
                        .iter()
                        .any(|m| path.join(m).symlink_metadata().is_ok_and(|m| m.is_file()))
                    {
                        items.push(json!({"source":path,"name":name.file_name().unwrap().to_string_lossy(),"agent":agent,"kind":"plugin"}));
                        break;
                    }
                }
            }
        }
    }
    items
}

pub(super) fn catalog(home: &Path) -> Vec<Value> {
    let mut items = plugins(home);
    for item in &mut items {
        if let Some(path) = item["source"].as_str()
            && let Ok(supported) = catalog_support(Path::new(path))
        {
            item["shareable"] = json!(supported);
        }
    }
    items
}
