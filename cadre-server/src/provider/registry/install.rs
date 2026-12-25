use super::*;
use regex::Regex;
use std::sync::LazyLock;
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::Component,
    process::Stdio,
};
use tokio::{io::AsyncWriteExt, process::Command};

const ARCHIVE_CAP: u64 = 1024 * MB as u64;
const EXTRACT_CAP: u64 = 2 * ARCHIVE_CAP;
const MAX_ENTRIES: usize = 32768;
type InstallResult<T> = Result<T, &'static str>;

pub(in crate::provider) struct Program {
    pub version: String,
    pub path: PathBuf,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
}

fn subdir(parent: &Path, name: &str) -> Result<PathBuf> {
    let path = parent.join(name);
    ensure!(
        path.symlink_metadata()?.is_dir(),
        "Missing managed directory"
    );
    Ok(path)
}
fn metadata(root: &Path, id: &str) -> Result<(Value, PathBuf)> {
    ensure!(
        valid_id(id) && root.symlink_metadata()?.is_dir(),
        "Invalid registry agent"
    );
    let agent = subdir(root, id)?;
    let path = agent.join("prepared.json");
    let stat = path.symlink_metadata()?;
    ensure!(
        stat.is_file() && stat.len() <= 256 * 1024,
        "Missing install manifest"
    );
    let meta: Value = serde_json::from_slice(&fs::read(path)?)?;
    let name = required(&meta, "folder")?;
    ensure!(
        name.starts_with("build-") && name.bytes().all(|v| v.is_ascii_alphanumeric() || v == b'-'),
        "Invalid managed folder"
    );
    let folder = subdir(&agent, name)?;
    Ok((meta, folder))
}

fn env_vars(value: &Value) -> Result<BTreeMap<String, String>> {
    if value.is_null() {
        return Ok(BTreeMap::new());
    }
    let vars: BTreeMap<String, String> = serde_json::from_value(value.clone())?;
    ensure!(
        vars.iter().all(|(k, v)| matches!(
            k.as_str(),
            "AUGMENT_DISABLE_AUTO_UPDATE"
                | "DROID_DISABLE_AUTO_UPDATE"
                | "FACTORY_DROID_AUTO_UPDATE_ENABLED"
                | "FAST_AGENT_MODEL"
                | "VT_ACP_ENABLED"
                | "VT_ACP_ZED_ENABLED"
                | "MUSE_EXPERIMENTAL_ACP"
        ) && v.len() <= 1024
            && !v.contains('\0')),
        "Unsupported registry environment"
    );
    Ok(vars)
}

pub(in crate::provider) fn prepared(dir: &Path, id: &str) -> Result<Program> {
    let (meta, folder) = metadata(&dir.join("acp-registry"), id)?;
    let path = folder
        .join(relative(Path::new(required(&meta, "file")?))?)
        .canonicalize()?;
    ensure!(
        path.starts_with(folder.canonicalize()?) && path.is_file(),
        "Invalid managed command"
    );
    Ok(Program {
        version: required(&meta, "version")?.to_owned(),
        path,
        args: serde_json::from_value(meta["args"].clone())?,
        env: env_vars(&meta["env"])?,
    })
}

pub(super) fn remove(root: &Path, id: &str) -> Result<bool> {
    if !root.join(id).join("prepared.json").try_exists()? {
        return Ok(false);
    }
    let (_, folder) = metadata(root, id)?;
    fs::remove_dir_all(folder)?;
    fs::remove_file(root.join(id).join("prepared.json"))?;
    let _ = fs::remove_dir(root.join(id));
    Ok(true)
}

fn relative(name: &Path) -> Result<PathBuf> {
    ensure!(
        name.components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir)),
        "Invalid archive path"
    );
    let path = name
        .components()
        .filter(|c| matches!(c, Component::Normal(_)))
        .collect::<PathBuf>();
    ensure!(!path.as_os_str().is_empty(), "Empty archive path");
    Ok(path)
}

fn extract_file(root: &Path, name: &Path, reader: impl Read, remaining: &mut u64) -> Result<()> {
    let path = root.join(relative(name)?);
    fs::create_dir_all(path.parent().context("Missing directory")?)?;
    let mut file = File::create_new(path)?;
    let bytes = io::copy(&mut reader.take(*remaining + 1), &mut file)?;
    *remaining = remaining.checked_sub(bytes).context("Large archive")?;
    Ok(())
}

pub(in crate::provider) fn unpack(
    file: File,
    path: &Path,
    root: &Path,
    program: &Path,
) -> Result<()> {
    let mut budget = EXTRACT_CAP;
    if path.extension().is_some_and(|e| e == "zip") {
        let mut archive = zip::ZipArchive::new(file)?;
        ensure!(archive.len() <= MAX_ENTRIES, "Large archive");
        for i in 0..archive.len() {
            let entry = archive.by_index(i)?;
            if entry.is_dir() {
                continue;
            }
            ensure!(!entry.is_symlink(), "Archive link");
            let name = entry.enclosed_name().context("Invalid archive name")?;
            extract_file(root, &name, entry, &mut budget)?;
        }
    } else if path
        .extension()
        .is_some_and(|ext| ext == "gz" || ext == "tgz" || ext == "bz2" || ext == "tar")
    {
        let reader: Box<dyn Read> = match path.extension().and_then(|x| x.to_str()) {
            Some("bz2") => Box::new(bzip2::read::BzDecoder::new(file)),
            Some("tar") => Box::new(file),
            _ => Box::new(flate2::read::GzDecoder::new(file)),
        };
        let mut archive = tar::Archive::new(reader.take(EXTRACT_CAP + 32 * MB as u64));
        for (i, entry) in archive.entries()?.enumerate() {
            ensure!(i < MAX_ENTRIES, "Large archive");
            let entry = entry?;
            let kind = entry.header().entry_type();
            if kind.is_dir() {
                continue;
            }
            ensure!(kind.is_file(), "Archive link or special file");
            let name = entry.path()?.into_owned();
            extract_file(root, &name, entry, &mut budget)?;
        }
    } else {
        extract_file(root, program, file, &mut budget)?;
    }
    let command = root.join(program);
    ensure!(
        command.symlink_metadata()?.is_file(),
        "Expected registry executable"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(command, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

async fn binary(root: &Path, package: &Value) -> InstallResult<PathBuf> {
    let invalid = "archive_invalid";
    let failed = "download_failed";
    let program =
        relative(Path::new(required(package, "cmd").map_err(|_| invalid)?)).map_err(|_| invalid)?;
    let url =
        url::Url::parse(required(package, "archive").map_err(|_| invalid)?).map_err(|_| invalid)?;
    let client = reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::limited(6))
        .timeout(Duration::from_secs(180))
        .user_agent("Cadre")
        .build()
        .map_err(|_| failed)?;
    let mut response = client.get(url.clone()).send().await.map_err(|_| failed)?;
    if !response.status().is_success() {
        return Err(failed);
    }
    let mut file = tokio::fs::File::from_std(tempfile::tempfile().map_err(|_| failed)?);
    let mut budget = ARCHIVE_CAP;
    let mut digest = Sha256::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| failed)? {
        budget = budget.checked_sub(chunk.len() as u64).ok_or(invalid)?;
        digest.update(&chunk);
        file.write_all(&chunk).await.map_err(|_| failed)?;
    }
    if let Some(expected) = package["sha256"].as_str()
        && !format!("{:x}", digest.finalize()).eq_ignore_ascii_case(expected)
    {
        return Err("checksum_mismatch");
    }
    tokio::io::AsyncSeekExt::rewind(&mut file)
        .await
        .map_err(|_| failed)?;
    let file = file.into_std().await;
    let dir = root.to_owned();
    tokio::task::spawn_blocking(move || {
        unpack(file, Path::new(url.path()), &dir, &program)?;
        Ok::<_, anyhow::Error>(program)
    })
    .await
    .map_err(|_| invalid)?
    .map_err(|_| invalid)
}

async fn package(root: &Path, kind: &str, spec: &str) -> InstallResult<PathBuf> {
    static PACKAGE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i-u)^((?:@[a-z0-9_][a-z0-9._-]*/)?[a-z0-9][a-z0-9._-]*)(?:@|==)v?([0-9]+\.[0-9]+\.[0-9]+(?:-[0-9a-z.-]+)?(?:\+[0-9a-z.-]+)?)$").unwrap()
    });
    let failed = "install_failed";
    let caps = PACKAGE.captures(spec).ok_or("unsupported_distribution")?;
    let npm = kind == "npx";
    let name = &caps[1];
    let exe = if npm { "npm" } else { "uv" };
    let path = std::env::var_os("PATH").unwrap_or_default();
    let program = std::env::split_paths(&path)
        .filter(|d| d.is_absolute())
        .map(|d| d.join(exe))
        .find(|p| p.is_file())
        .ok_or("runner_unavailable")?;
    let mut cmd = Command::new(program);
    cmd.env_clear()
        .env("PATH", &path)
        .env("HOME", root)
        .current_dir(root)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let bin = if npm {
        cmd.args([
            "install",
            "--prefix",
            ".",
            "--no-audit",
            "--no-fund",
            "--no-save",
            "--ignore-scripts",
            &format!("{name}@{}", &caps[2]),
        ]);
        root.join("node_modules/.bin")
    } else {
        cmd.env("UV_TOOL_DIR", root.join("tools"))
            .env("UV_TOOL_BIN_DIR", root.join("bin"))
            .args([
                "tool",
                "install",
                "--no-build",
                &format!("{name}=={}", &caps[2]),
            ]);
        root.join("bin")
    };
    if !timeout(Duration::from_secs(180), cmd.status())
        .await
        .map_err(|_| failed)?
        .map_err(|_| failed)?
        .success()
    {
        return Err(failed);
    }
    if npm {
        let manifest: Value = serde_json::from_slice(
            &fs::read(root.join("node_modules").join(name).join("package.json"))
                .map_err(|_| failed)?,
        )
        .map_err(|_| failed)?;
        if manifest["name"] != name || manifest["version"] != caps[2] {
            return Err(failed);
        }
        let short = name.rsplit('/').next().ok_or(failed)?;
        let entry = match manifest["bin"].as_object() {
            Some(o) if !o.contains_key(short) && o.len() == 1 => {
                o.keys().next().ok_or(failed)?.as_str()
            }
            _ => short,
        };
        return Ok(bin.join(entry));
    }
    let mut candidates = fs::read_dir(bin)
        .map_err(|_| failed)?
        .flatten()
        .map(|f| f.path())
        .collect::<Vec<_>>();
    let found = candidates
        .iter()
        .position(|p| p.file_name().is_some_and(|v| v == name))
        .or_else(|| (candidates.len() == 1).then_some(0))
        .ok_or(failed)?;
    Ok(candidates.swap_remove(found))
}

pub(super) async fn prepare(
    root: &Path,
    id: &str,
    agent: &Agent,
    in_use: bool,
) -> InstallResult<()> {
    let fail = "install_failed";
    let kind = agent.summary["distribution"].as_str().ok_or(fail)?;
    let fingerprint = format!("{:x}", Sha256::digest(agent.package.to_string().as_bytes()));
    let agent_dir = root.join(id);
    let previous = metadata(root, id).ok();
    if let Some((meta, folder)) = &previous
        && meta["fingerprint"] == fingerprint
        && meta["version"] == agent.summary["version"]
        && folder
            .join(relative(Path::new(meta["file"].as_str().ok_or(fail)?)).map_err(|_| fail)?)
            .is_file()
    {
        return Ok(());
    }
    if in_use {
        return Err(fail);
    }
    for dir in [root, agent_dir.as_path()] {
        fs::create_dir_all(dir).map_err(|_| fail)?;
        if !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            return Err(fail);
        }
    }
    let args: Vec<String> = serde_json::from_value(
        agent
            .package
            .get("args")
            .cloned()
            .unwrap_or_else(|| json!([])),
    )
    .map_err(|_| fail)?;
    if args.len() > 64 || args.iter().any(|s| s.len() > 1024 || s.contains('\0')) {
        return Err(fail);
    }
    let env = env_vars(&agent.package["env"]).map_err(|_| "unsupported_distribution")?;
    let build = tempfile::Builder::new()
        .prefix("build-")
        .tempdir_in(&agent_dir)
        .map_err(|_| fail)?;
    let path = if kind == "binary" {
        build
            .path()
            .join(binary(build.path(), &agent.package).await?)
    } else {
        package(
            build.path(),
            kind,
            required(&agent.package, "package").map_err(|_| fail)?,
        )
        .await?
    };
    let resolved = path.canonicalize().map_err(|_| fail)?;
    let base = build.path().canonicalize().map_err(|_| fail)?;
    let file = resolved.strip_prefix(&base).map_err(|_| fail)?;
    if !resolved.is_file() {
        return Err(fail);
    }
    let manifest = json!({"folder":build.path().file_name().and_then(|s|s.to_str()),"file":file,"version":agent.summary["version"],"fingerprint":fingerprint,"args":args,"env":env});
    let mut staged = tempfile::NamedTempFile::new_in(&agent_dir).map_err(|_| fail)?;
    staged
        .write_all(manifest.to_string().as_bytes())
        .map_err(|_| fail)?;
    staged.as_file().sync_all().map_err(|_| fail)?;
    staged
        .persist(agent_dir.join("prepared.json"))
        .map_err(|_| fail)?;
    let _ = build.keep();
    if let Some((_, folder)) = previous {
        let _ = fs::remove_dir_all(folder);
    }
    Ok(())
}

#[cfg(any(target_os = "linux", target_vendor = "apple"))]
pub(super) async fn update(
    app: &App,
    root: &Path,
    id: &str,
    agent: &Agent,
    records: &Value,
) -> Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    let (installed, folder) = metadata(root, id)?;
    let current = root.join(id);
    let live = folder.canonicalize()?;
    let affected: Vec<_> = app
        .providers
        .iter()
        .filter(|provider| provider.command.starts_with(&live))
        .collect();
    ensure!(
        !affected.is_empty()
            && affected
                .iter()
                .all(|provider| provider.driver == Driver::AcpRegistry
                    && records[&provider.instance]["config"]["agentId"] == id),
        "Unexpected provider sharing this distribution"
    );
    let fingerprint = format!("{:x}", Sha256::digest(agent.package.to_string().as_bytes()));
    if installed["fingerprint"] == fingerprint && installed["version"] == agent.summary["version"] {
        return Ok(());
    }

    // Keep the launch path, isolated home and auth bindings stable. Both the manifest
    // and the runtime switch at one filesystem boundary, even if the server exits.
    let staging = tempfile::Builder::new()
        .prefix(".update-")
        .tempdir_in(root)?;
    prepare(staging.path(), id, agent, false)
        .await
        .map_err(anyhow::Error::msg)?;
    let (mut next, build) = metadata(staging.path(), id)?;
    for field in ["file", "args", "env"] {
        ensure!(
            next[field] == installed[field],
            "Incompatible distribution layout"
        );
    }
    let replacement = staging.path().join(id);
    next["folder"] = installed["folder"].clone();
    fs::rename(&build, replacement.join(required(&next, "folder")?))?;
    crate::settings::save(&replacement.join("prepared.json"), &next)?;
    for item in fs::read_dir(&current)? {
        let path = item?.path();
        ensure!(
            path == folder || path == current.join("prepared.json"),
            "Unexpected files in registry installation"
        );
    }
    let mut locked = Vec::new();
    for provider in &affected {
        let session = provider.sessions.try_write()?;
        let pool = provider
            .pool
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Busy provider"))?;
        ensure!(pool.running.is_empty(), "Busy provider");
        locked.push((session, pool));
    }
    renameat_with(CWD, &current, CWD, &replacement, RenameFlags::EXCHANGE)?;
    for (provider, (_, pool)) in affected.iter().zip(locked.iter_mut()) {
        pool.idle.clear();
        pool.setup.registry_version = agent.summary["version"].as_str().map(str::to_owned);
        pool.setup.publish(provider);
    }
    tokio::task::spawn_blocking(move || drop(staging));
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
pub(super) async fn update(_: &App, _: &Path, _: &str, _: &Agent, _: &Value) -> Result<()> {
    anyhow::bail!("Atomic provider updates unavailable")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn installs_only_contained_regular_files_and_removes_only_the_managed_build() -> Result<()> {
        let home = tempfile::tempdir()?;
        let registry = home.path().join("acp-registry");
        let parent = registry.join("local");
        let build = parent.join("build-fixture");
        fs::create_dir_all(&build)?;
        let path = parent.join("fixture.tar");
        let mut tar = tar::Builder::new(File::create(&path)?);
        let mut header = tar::Header::new_gnu();
        header.set_size(2);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, "bin/agent", &b"ok"[..])?;
        tar.finish()?;
        let executable = relative(Path::new("./bin/agent"))?;
        unpack(File::open(&path)?, &path, &build, &executable)?;
        assert!(relative(Path::new("../../other")).is_err());
        assert!(relative(Path::new("/other")).is_err());
        let manifest = parent.join("prepared.json");
        fs::write(
            &manifest,
            json!({"folder":"build-fixture","file":"bin/agent","version":"1.0.0","args":["acp"]})
                .to_string(),
        )?;
        let agent = prepared(home.path(), "local")?;
        assert_eq!(agent.version, "1.0.0");
        assert_eq!(fs::read(agent.path)?, b"ok");
        assert_eq!(agent.args, ["acp"]);
        fs::write(
            &manifest,
            json!({"folder":"build-fixture/..","file":"fixture.tar","version":"1.0.0","args":[]})
                .to_string(),
        )?;
        assert!(remove(&registry, "local").is_err());
        fs::write(
            &manifest,
            json!({"folder":"build-fixture","file":"bin/agent","version":"1.0.0","args":[]})
                .to_string(),
        )?;
        assert!(remove(&registry, "local")? && !remove(&registry, "local")?);
        assert!(path.is_file());
        Ok(())
    }
}
