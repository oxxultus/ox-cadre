use super::*;
use std::{collections::HashSet, fs, io::Write};

// Keep the checkout's index untouched until Git has accepted the branch update.
struct IndexLock(PathBuf);

impl Drop for IndexLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub(super) fn paths(input: &Value) -> Result<Vec<&str>> {
    let Some(value) = input.get("filePaths") else {
        return Ok(Vec::new());
    };
    let paths = value.as_array().context("Expected file paths")?;
    ensure!(
        !paths.is_empty() && paths.len() <= 2048,
        "Invalid selection"
    );
    let mut size = 0;
    paths
        .iter()
        .map(|value| {
            let path = value.as_str().context("Invalid path")?;
            size += path.len() + 1;
            ensure!(
                size <= 96 * 1024
                    && path.len() <= 4096
                    && !path.contains(['\0', '\\'])
                    && !Path::new(path).is_absolute()
                    && !path
                        .split('/')
                        .any(|s| matches!(s, "" | "." | "..") || s.eq_ignore_ascii_case(".git")),
                "Expected literal paths relative to the repository"
            );
            Ok(path)
        })
        .collect()
}

impl Repo<'_> {
    async fn indexed(&self, index: &Path, args: &[&str]) -> Result<String> {
        let (ok, data) = self
            .git
            .run_index(
                self.cwd,
                args,
                false,
                cadre_review_numstat::MAX_INPUT,
                Some(index),
            )
            .await?;
        ensure!(ok, "Git staging failed");
        Ok(String::from_utf8(data)?)
    }

    pub(super) async fn commit(
        &self,
        action: &mut Action,
        branch: &str,
        before: Option<&str>,
    ) -> Result<Value> {
        let dir = PathBuf::from(self.line(&["rev-parse", "--absolute-git-dir"]).await?);
        let index = dir.join("index");
        let lock = dir.join("index.lock");
        fs::File::create_new(&lock)?;
        let _guard = IndexLock(lock);
        for file in [
            "MERGE_HEAD",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
            "rebase-apply",
            "rebase-merge",
            "sequencer",
        ] {
            ensure!(!dir.join(file).try_exists()?, "Operation in progress");
        }
        ensure!(
            self.git(&["ls-files", "--unmerged", "-z"])
                .await?
                .is_empty(),
            "Unmerged paths"
        );
        let paths = paths(&action.input)?;
        let selected = !paths.is_empty();
        let tmp = tempfile::Builder::new().prefix("cadre-").tempdir_in(dir)?;
        let staged = tmp.path().join("staged");
        let synced = tmp.path().join("synced");
        let prepared = if selected { &synced } else { &staged };
        if index.try_exists()? {
            ensure!(index.symlink_metadata()?.is_file(), "Invalid index");
            fs::copy(&index, prepared)?;
        } else if let Some(sha) = before {
            self.indexed(prepared, &["read-tree", sha]).await?;
        }
        if selected && let Some(sha) = before {
            self.indexed(&staged, &["read-tree", sha]).await?;
        }
        let mut add = vec!["add", "-A", "--"];
        add.extend_from_slice(&paths);
        self.indexed(&staged, &add).await?;
        let tree = self.indexed(&staged, &["write-tree"]).await?;
        let tree = tree.trim();
        ensure!(refs::valid_sha(tree), "Invalid tree");
        let mut diff = vec![
            "diff",
            "--cached",
            "--name-only",
            "--no-renames",
            "--no-ext-diff",
            "-z",
        ];
        diff.extend(before);
        let changed = self.indexed(&staged, &diff).await?;
        let changed: Vec<_> = changed.split_terminator('\0').collect();
        if changed.is_empty() {
            return Ok(json!({"status":"skipped_no_changes"}));
        }
        if selected {
            // A directory or a magic pathspec must never enlarge a file selection.
            let wanted: HashSet<_> = paths.iter().copied().collect();
            ensure!(
                changed.iter().all(|p| wanted.contains(p)),
                "Selection expanded"
            );
            let mut reset = vec!["reset", "--quiet", tree, "--"];
            reset.extend_from_slice(&changed);
            self.indexed(&synced, &reset).await?;
        }
        let message = action.input["commitMessage"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| {
                if changed.len() == 1 && !changed[0].chars().any(char::is_control) {
                    format!("Update {}", changed[0])
                } else {
                    format!("Update {} files", changed.len())
                }
            });
        let subject = message.lines().next().context("Missing subject")?.trim();
        let mut text = tempfile::NamedTempFile::new_in(tmp.path())?;
        writeln!(text, "{message}")?;
        let mut args = vec![
            "-c",
            "i18n.commitEncoding=UTF-8",
            "-c",
            "user.useConfigOnly=true",
            "commit-tree",
            tree,
        ];
        if let Some(commit) = before {
            args.extend(["-p", commit]);
        }
        args.extend(["-F", text.path().to_str().context("Invalid message path")?]);
        let sha = self.line(&args).await?;
        ensure!(refs::valid_sha(&sha), "Invalid commit");
        fs::File::open(prepared)?.sync_all()?;
        self.confirm(branch, before).await?;
        // An explicit ref and the old object id prevent moving another branch or overwriting a concurrent commit.
        self.git(&[
            "update-ref",
            "--no-deref",
            "-m",
            "commit (Cadre)",
            &format!("refs/heads/{branch}"),
            &sha,
            before.unwrap_or(""),
        ])
        .await?;
        if fs::rename(prepared, &index).is_err() {
            action.message = "Commit created, but index synchronization failed. Inspect git status before retrying.";
            bail!("Index sync failed");
        }
        Ok(json!({"status":"created","commitSha":sha,"subject":subject}))
    }
}
