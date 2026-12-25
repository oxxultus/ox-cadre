//! Peer bundles are unpacked into a fresh managed worktree. No existing checkout,
//! user branch or remote is updated, including on a retry.
use super::*;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Bundle {
    pub attachment_id: String,
    branch: Option<String>,
    tip: String,
    snapshot: String,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Extra {
    pub branch: String,
    commit: String,
}
pub(crate) const MAX_BRANCHES: usize = 500;
fn moved(name: &str) -> bool {
    name.len() <= 255 && name.starts_with("t3code/moved/") && !name.contains('\0')
}

fn oid(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|c| c.is_ascii_hexdigit())
}
pub(crate) struct Checkout<'a> {
    git: &'a Git,
    root: PathBuf,
    target: PathBuf,
    tip: String,
    branch: String,
    added: bool,
    undo: Vec<(String, String, Option<String>)>,
    _lock: tokio::sync::RwLockWriteGuard<'a, ()>,
}
impl Drop for Checkout<'_> {
    fn drop(&mut self) {
        for (name, commit, old) in self.undo.iter().rev() {
            if self.available(name).unwrap_or(false) {
                let args = match old {
                    Some(old) => ["update-ref", "--no-deref", name, old, commit],
                    None => ["update-ref", "--no-deref", "-d", name, commit],
                };
                let _ = self.exec(&self.root, &args);
            }
        }
        if self.added
            && let Some(path) = self.target.to_str()
        {
            let _ = self.exec(&self.root, &["worktree", "remove", "--force", "--", path]);
            let _ = self.exec(
                &self.root,
                &[
                    "update-ref",
                    "-d",
                    &format!("refs/heads/{}", self.branch),
                    &self.tip,
                ],
            );
        }
    }
}
impl Checkout<'_> {
    fn exec(&self, cwd: &Path, args: &[&str]) -> Result<String> {
        let mut safe = vec![
            "--no-replace-objects",
            "-c",
            "submodule.recurse=false",
            "-c",
            "core.sparseCheckout=false",
            "-c",
            "core.protectHFS=true",
            "-c",
            "core.protectNTFS=true",
            "-c",
            "transfer.fsckObjects=true",
        ];
        safe.extend_from_slice(args);
        let (ok, out) = tokio::runtime::Handle::current().block_on(self.git.run(
            cwd,
            &safe,
            false,
            1024 * 1024,
        ))?;
        ensure!(ok, "Cannot restore Git snapshot");
        Ok(String::from_utf8(out)?.trim_end().to_string())
    }
    fn available(&self, name: &str) -> Result<bool> {
        let worktrees = self.exec(&self.root, &["worktree", "list", "--porcelain", "-z"])?;
        Ok(!worktrees
            .split('\0')
            .any(|s| s.strip_prefix("branch ") == Some(name)))
    }
    fn restore_extras(&mut self, holder: &str, extras: &[Extra]) -> Result<()> {
        let parents = self.exec(&self.root, &["rev-list", "--parents", "-n", "1", holder])?;
        let sent = parents
            .split_ascii_whitespace()
            .skip(1)
            .collect::<std::collections::HashSet<_>>();
        let mut seen = std::collections::HashSet::new();
        for Extra { branch, commit } in extras {
            ensure!(
                moved(branch)
                    && oid(commit)
                    && sent.contains(commit.as_str())
                    && seen.insert(branch.to_lowercase()),
                "Invalid moved branch"
            );
            let name = format!("refs/heads/{branch}");
            self.exec(&self.root, &["check-ref-format", &name])?;
            let found = self.exec(
                &self.root,
                &[
                    "for-each-ref",
                    "--format=%(refname) %(objectname) %(symref)",
                    &name,
                ],
            )?;
            let old = if found.is_empty() {
                None
            } else {
                let (actual, hash) = found.split_once(' ').context("Invalid local branch")?;
                ensure!(
                    actual == name && oid(hash),
                    "A conflicting local branch exists"
                );
                if hash == commit {
                    continue;
                }
                self.exec(&self.root, &["merge-base", "--is-ancestor", hash, commit])?;
                Some(hash.to_owned())
            };
            ensure!(self.available(&name)?, "A moved branch is checked out");
            self.exec(
                &self.root,
                &[
                    "update-ref",
                    "--no-deref",
                    &name,
                    commit,
                    old.as_deref().unwrap_or_default(),
                ],
            )?;
            self.undo.push((name, commit.clone(), old));
        }
        Ok(())
    }
    pub(crate) fn register(&self, db: &Connection, input: &mut Value) -> Result<()> {
        let path = self.target.to_str().context("Invalid checkout path")?;
        db.execute(
            "INSERT INTO cadre_git_worktrees(path,source,base_ref) VALUES(?1,?2,?3)",
            params![
                path,
                self.root.to_str().context("Invalid source path")?,
                self.tip
            ],
        )?;
        input["worktreePath"] = json!(path);
        input["branch"] = json!(self.branch);
        Ok(())
    }
    pub(crate) fn committed(mut self) {
        self.undo.clear();
        self.added = false;
    }
}
fn no_filters(git: &Git, cwd: &Path) -> Result<()> {
    let (ok, keys) = tokio::runtime::Handle::current().block_on(git.run(
        cwd,
        &["config", "--name-only", "--list"],
        false,
        1024 * 1024,
    ))?;
    ensure!(
        ok && !String::from_utf8(keys)?
            .lines()
            .any(|k| k.starts_with("filter.") || k.starts_with("hook.")),
        "Custom filters or hooks in checkout"
    );
    Ok(())
}
pub(crate) fn restore<'a>(
    app: &'a App,
    project: &str,
    session: Uuid,
    handoff: &str,
    bundle: &Bundle,
    extras: &[Extra],
) -> Result<Checkout<'a>> {
    let git = app
        .git
        .as_ref()
        .filter(|g| g.write)
        .context("Git write unavailable")?;
    ensure!(
        (app.auth.peer_git(session)
            || app.auth.active_turn(session) && app.git.as_ref().is_some_and(|g| g.write))
            && oid(&bundle.tip)
            && oid(&bundle.snapshot)
            && handoff.len() <= 128
            && handoff
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_:.".contains(&b)),
        "Invalid bundle"
    );
    let lock = git.access.blocking_write();
    let path = app
        .assets
        .peer_bundle(app, session, &bundle.attachment_id)?;
    let path = path.to_str().context("Invalid bundle path")?;
    let root:String=app.store.connection()?.query_row(
        "SELECT workspace_root FROM projection_projects WHERE project_id=?1 AND archived_at IS NULL AND deleted_at IS NULL",
        [project],|r|r.get(0))?;
    let (verified, _) = tokio::runtime::Handle::current().block_on(registered(app, &root))?;
    let root = PathBuf::from(root);
    ensure!(root == verified, "Project changed");
    ensure!(
        git.worktrees.canonicalize()? == git.worktrees
            && root.canonicalize()? == root
            && !root.starts_with(&git.worktrees)
            && root.join(".git").exists(),
        "Invalid project root"
    );
    let id = Uuid::new_v4();
    let mut checkout = Checkout {
        git,
        root,
        target: git.worktrees.join(id.to_string()),
        branch: format!("cadre/move-{}", id.simple()),
        tip: bundle.tip.clone(),
        added: false,
        undo: vec![],
        _lock: lock,
    };
    let root = &checkout.root;
    no_filters(git, root)?;
    checkout.exec(root, &["bundle", "verify", path])?;
    let refs = checkout.exec(root, &["bundle", "list-heads", path])?;
    let prefix = format!("refs/t3code/handoff/{handoff}/");
    let mut holder = None;
    let mut staged = None;
    let mut found = false;
    for line in refs.lines() {
        let (sha, name) = line.split_once(' ').context("Invalid bundle header")?;
        ensure!(oid(sha), "Invalid bundle head");
        match name.strip_prefix(&prefix) {
            Some("snapshot") if !found && sha == bundle.snapshot => found = true,
            Some("branches") if holder.is_none() && !extras.is_empty() => holder = Some(sha),
            Some("index") if staged.is_none() => staged = Some(sha),
            _ => bail!("Unexpected bundle reference"),
        }
    }
    ensure!(
        found && holder.is_some() != extras.is_empty() && extras.len() <= MAX_BRANCHES,
        "Missing snapshot or branches"
    );
    checkout.exec(root, &["bundle", "unbundle", path])?;
    for head in std::iter::once(bundle.snapshot.as_str()).chain(staged) {
        ensure!(
            checkout.exec(root, &["rev-list", "--parents", "-n", "1", head])?
                == format!("{head} {}", bundle.tip),
            "Unexpected snapshot lineage"
        );
    }
    let target = checkout.target.to_str().context("Invalid worktree path")?;
    ensure!(
        !checkout.target.try_exists()?
            && (app.auth.peer_git(session)
                || app.auth.active_turn(session) && app.git.as_ref().is_some_and(|g| g.write)),
        "Unavailable worktree"
    );
    checkout.exec(
        root,
        &[
            "worktree",
            "add",
            "--no-checkout",
            "-b",
            &checkout.branch,
            "--",
            target,
            &bundle.tip,
        ],
    )?;
    checkout.added = true;
    no_filters(git, &checkout.target)?;
    checkout.exec(
        &checkout.target,
        &["read-tree", "--reset", "-u", &bundle.snapshot],
    )?;
    checkout.exec(
        &checkout.target,
        &["read-tree", "--reset", staged.unwrap_or(&bundle.tip)],
    )?;
    if let Some(held) = holder {
        checkout.restore_extras(held, extras)?;
    }
    ensure!(
        (app.auth.peer_git(session)
            || app.auth.active_turn(session) && app.git.as_ref().is_some_and(|g| g.write)),
        "Link revoked"
    );
    Ok(checkout)
}
pub(crate) struct Packed {
    pub extras: Vec<Extra>,
    pub bytes: Vec<u8>,
    pub branch: Option<String>,
    pub tip: String,
    pub snapshot: String,
}
pub(crate) async fn pack(
    app: App,
    source: &str,
    handoff: String,
    branches: Vec<String>,
) -> Result<Packed> {
    let (root, _) = registered(&app, source).await?;
    ensure!(
        root.to_str() == Some(source)
            && root.join(".git").exists()
            && Uuid::parse_str(&handoff).is_ok(),
        "Project changed"
    );
    tokio::task::spawn_blocking(move || {
        let git = app
            .git
            .as_ref()
            .filter(|g| g.write)
            .context("Git write unavailable")?;
        let _lock = git.access.blocking_write();
        no_filters(git, &root)?;
        let tmp = tempfile::tempdir()?;
        let file = tmp.path().join("move.bundle");
        let index = tmp.path().join("index");
        let run = |args: &[&str], private: bool| -> Result<String> {
            let (ok, out) = tokio::runtime::Handle::current().block_on(git.run_index(
                &root,
                args,
                false,
                1024 * 1024,
                private.then_some(index.as_path()),
            ))?;
            ensure!(ok, "Cannot pack Git snapshot");
            Ok(String::from_utf8(out)?.trim_end().to_string())
        };
        let tip = run(&["rev-parse", "--verify", "HEAD"], false)?;
        ensure!(oid(&tip), "Missing Git tip");
        let branch = run(&["symbolic-ref", "--quiet", "--short", "HEAD"], false).ok();
        let source_index = run(
            &["rev-parse", "--path-format=absolute", "--git-path", "index"],
            false,
        )?;
        std::fs::copy(&source_index, &index)?;
        let staged = run(&["write-tree"], true)?;
        let check_files = || -> Result<()> {
            ensure!(
                run(&["ls-files", "--format=%(objectmode)"], true)?
                    .lines()
                    .all(|mode| mode != "160000"),
                "Cannot move submodules"
            );
            Ok(())
        };
        check_files()?;
        run(&["add", "-A", "--", "."], true)?;
        check_files()?;
        let tree = run(&["write-tree"], true)?;
        let commit = |sha: &str, what: &str| {
            run(
                &[
                    "-c",
                    "user.name=Cadre",
                    "-c",
                    "user.email=cadre@localhost",
                    "-c",
                    "commit.gpgSign=false",
                    "commit-tree",
                    sha,
                    "-p",
                    &tip,
                    "-m",
                    what,
                ],
                false,
            )
        };
        let snapshot = commit(&tree, "Cadre handoff snapshot")?;
        let mut refs = vec![(
            format!("refs/t3code/handoff/{handoff}/snapshot"),
            snapshot.clone(),
        )];
        if staged != run(&["rev-parse", "HEAD^{tree}"], false)? {
            refs.push((
                format!("refs/t3code/handoff/{handoff}/index"),
                commit(&staged, "Cadre handoff index")?,
            ));
        }
        let mut extras = Vec::new();
        if !branches.is_empty() {
            ensure!(branches.len() <= MAX_BRANCHES, "Too many moved branches");
            let worktrees = run(&["worktree", "list", "--porcelain", "-z"], false)?;
            let mut commits = std::collections::BTreeSet::new();
            for branch in branches {
                ensure!(moved(&branch), "Invalid moved branch");
                let name = format!("refs/heads/{branch}");
                run(&["check-ref-format", &name], false)?;
                ensure!(
                    !worktrees
                        .split('\0')
                        .any(|s| s.strip_prefix("branch ") == Some(&name)),
                    "Close the subagent checkout before moving it"
                );
                let hash = run(&["rev-parse", "--verify", &name], false)?;
                ensure!(
                    oid(&hash) && run(&["cat-file", "-t", &hash], false)? == "commit",
                    "Invalid branch head"
                );
                commits.insert(hash.clone());
                extras.push(Extra {
                    branch,
                    commit: hash,
                });
            }
            let mut args = vec![
                "-c",
                "user.name=Cadre",
                "-c",
                "user.email=cadre@localhost",
                "-c",
                "commit.gpgSign=false",
                "commit-tree",
                &tree,
                "-m",
                "Cadre handoff branches",
            ];
            for hash in &commits {
                args.extend(["-p", hash]);
            }
            refs.push((
                format!("refs/t3code/handoff/{handoff}/branches"),
                run(&args, false)?,
            ));
        }
        // Only remove refs this attempt created, and only while they still have our value.
        let mut created = vec![];
        let result = (|| -> Result<()> {
            let mut args = vec![
                "bundle",
                "create",
                file.to_str().context("Invalid temporary path")?,
            ];
            for (name, hash) in &refs {
                run(&["update-ref", "--no-deref", name, hash, ""], false)?;
                created.push((name, hash));
                args.push(name);
            }
            args.extend(["--not", "--remotes=origin"]);
            run(&args, false)?;
            Ok(())
        })();
        for (name, hash) in created {
            let _ = run(&["update-ref", "--no-deref", "-d", name, hash], false);
        }
        result?;
        ensure!(
            file.metadata()?.len() <= 50 * 1024 * 1024
                && run(&["rev-parse", "--verify", "HEAD"], false)? == tip,
            "Branch changed or bundle too large"
        );
        Ok(Packed {
            extras,
            bytes: std::fs::read(file)?,
            tip,
            snapshot,
            branch,
        })
    })
    .await?
}
