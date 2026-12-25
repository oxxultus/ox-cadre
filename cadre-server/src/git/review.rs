use super::*;
use sha2::{Digest, Sha256};
use std::{io::Read, path::Component};

const CONTENT_LIMIT: usize = 1024 * 1024;

fn valid_path(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && !name.contains('\0')
            && Path::new(name)
                .components()
                .all(|c| matches!(c,Component::Normal(s) if !s.eq_ignore_ascii_case(".git"))),
        "Invalid review path"
    );
    Ok(())
}

// A link is reviewed as its target text. Never follow it into a different folder.
fn work_file(root: &Path, name: &str, max: usize) -> Result<Vec<u8>> {
    valid_path(name)?;
    let path = root.join(name);
    let parent = path.parent().context("Missing parent")?;
    ensure!(parent.canonicalize()? == parent, "Linked directory");
    let meta = path.symlink_metadata()?;
    if meta.is_symlink() {
        return Ok(std::fs::read_link(path)?
            .as_os_str()
            .as_encoded_bytes()
            .to_vec());
    }
    ensure!(
        meta.is_file() && meta.len() <= max as u64,
        "Unsupported or oversized file"
    );
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(max as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= max, "File grew while reading");
    Ok(bytes)
}

fn append_untracked(root: &Path, mut files: Vec<Value>, paths: &str) -> Result<Vec<Value>> {
    let mut remaining = 32 * 1024 * 1024;
    for name in paths.split_terminator('\0') {
        ensure!(files.len() < 20_000, "Too many changed files");
        valid_path(name)?;
        let meta = root.join(name).symlink_metadata()?;
        let lines = if meta.is_dir() || meta.len() > remaining as u64 {
            0
        } else {
            let bytes = work_file(root, name, remaining)?;
            remaining = remaining.saturating_sub(bytes.len());
            if bytes.iter().take(8000).any(|b| *b == 0) {
                0
            } else {
                bytes.split_inclusive(|b| *b == b'\n').count()
            }
        };
        files.push(json!({"path":name,"previousPath":null,"changeType":"new","additions":lines,"deletions":0,"untracked":true}));
    }
    Ok(files)
}

pub(super) fn totals(files: &[Value]) -> (u64, u64) {
    files.iter().fold((0, 0), |(a, d), f| {
        (
            a + f["additions"].as_u64().unwrap_or(0),
            d + f["deletions"].as_u64().unwrap_or(0),
        )
    })
}

struct Comparison {
    kind: &'static str,
    base: Option<String>,
    head: Option<String>,
    start: String,
    commit: Option<String>,
}

impl Repo<'_> {
    pub(super) async fn tree_or_empty(&self, revision: Option<&str>) -> Result<String> {
        if let Some(sha) = revision {
            return Ok(sha.to_owned());
        }
        self.line(&["hash-object", "-t", "tree", "--stdin"]).await
    }

    pub(super) async fn merge_base(&self, base: &str) -> Result<Option<String>> {
        let sha = self.resolve(base).await?;
        let common = self.optional(&["merge-base", &sha, "HEAD"]).await?;
        Ok(common.map(|v| v.trim_end().to_owned()))
    }

    async fn parent(&self, sha: &str) -> Result<Option<String>> {
        ensure!(refs::valid_sha(sha), "Invalid SHA");
        let row = self
            .line(&["rev-list", "--parents", "-n", "1", sha, "--"])
            .await?;
        Ok(row.split_whitespace().nth(1).map(str::to_owned))
    }

    // A same-size edit can leave numstat unchanged. Include the file version in
    // the digest so metadata-only clients invalidate their cached patch.
    pub(super) async fn fingerprints(
        &self,
        files: &mut Vec<Value>,
        base: &str,
        commit: Option<&str>,
    ) -> Result<()> {
        if files.is_empty() {
            return Ok(());
        }
        let root = self.cwd.to_owned();
        let revisions = format!("{base}:{}", commit.unwrap_or(""));
        let working = commit.is_none();
        let mut rows = std::mem::take(files);
        *files = tokio::task::spawn_blocking(move || -> Result<_> {
            for f in &mut rows {
                let path = f["path"].as_str().context("Missing file path")?;
                valid_path(path)?;
                let mut hash = Sha256::new();
                hash.update(&revisions);
                hash.update(serde_json::to_vec(&f)?);
                if working && let Ok(meta) = root.join(path).symlink_metadata() {
                    hash.update(meta.len().to_le_bytes());
                    if let Ok(modified) = meta.modified()
                        && let Ok(time) = modified.duration_since(std::time::UNIX_EPOCH)
                    {
                        hash.update(time.as_nanos().to_le_bytes());
                    }
                }
                f["fingerprint"] = json!(format!("{:x}", hash.finalize()));
            }
            Ok(rows)
        })
        .await??;
        Ok(())
    }

    pub(super) async fn stats(
        &self,
        start: &str,
        end: Option<&str>,
        ignore: bool,
        untracked: bool,
    ) -> Result<Vec<Value>> {
        let mut args = vec![
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "-M",
            "--raw",
            "--no-abbrev",
            "--numstat",
            "-z",
        ];
        if ignore {
            args.push("--ignore-all-space");
        }
        args.push(start);
        args.extend(end);
        args.push("--");
        let raw = self.git(&args).await?;
        let parsed = cadre_review_numstat::parse(&raw)
            .map_err(|_| anyhow::anyhow!("Invalid Git statistics"))?;
        let mut files = parsed
            .files
            .into_iter()
            .map(|f| serde_json::to_value(f).unwrap())
            .collect::<Vec<_>>();
        if untracked {
            let paths = self
                .git(&["ls-files", "--others", "--exclude-standard", "-z"])
                .await?;
            let root = self.cwd.to_owned();
            files = tokio::task::spawn_blocking(move || append_untracked(&root, files, &paths))
                .await??;
        }
        files.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
        Ok(files)
    }

    pub(super) async fn commits(&self, input: &Value) -> Result<Value> {
        let Some(base) = self.base(input["baseRef"].as_str()).await? else {
            return Ok(json!({"commits":[],"truncated":false}));
        };
        let base = self.resolve(&base).await?;
        let raw = self
            .git(&[
                "log",
                "--no-show-signature",
                "-z",
                "-n",
                "101",
                "--format=%H%x00%s%x00%cI",
                &format!("{base}..HEAD"),
                "--",
            ])
            .await?;
        let fields = raw.split_terminator('\0').collect::<Vec<_>>();
        ensure!(fields.len() % 3 == 0, "Malformed log");
        let entries = fields
            .chunks_exact(3)
            .take(100)
            .map(|f| json!({"sha":f[0],"subject":f[1],"committedAt":f[2]}))
            .collect::<Vec<_>>();
        Ok(json!({"commits":entries,"truncated":fields.len()>300}))
    }

    pub(super) async fn preview(&self, input: &Value) -> Result<Value> {
        ensure!(
            self.exists() && input.get("files").is_none(),
            "Unsupported review"
        );
        let mut comparisons = vec![];
        let kind = input["file"]["sourceKind"]
            .as_str()
            .or(input["sourceKind"].as_str());
        if let Some(sha) = input["commitSha"].as_str() {
            ensure!(refs::valid_sha(sha), "Invalid commit");
            let head = self.resolve(sha).await?;
            let base = self.parent(&head).await?;
            let start = self.tree_or_empty(base.as_deref()).await?;
            comparisons.push(Comparison {
                kind: "commit",
                base,
                head: Some(head.clone()),
                start,
                commit: Some(head),
            });
        } else {
            let sha = self.resolve("HEAD").await.ok();
            if kind.is_none_or(|k| k == "working-tree") {
                comparisons.push(Comparison {
                    kind: "working-tree",
                    base: Some("HEAD".into()),
                    head: None,
                    start: self.tree_or_empty(sha.as_deref()).await?,
                    commit: None,
                });
            }
            if kind.is_none_or(|k| k == "branch-range")
                && sha.is_some()
                && let Some(base) = self.base(input["baseRef"].as_str()).await?
                && let Some(start) = self.merge_base(&base).await?
            {
                if let Some(expected) = input["mergeBase"].as_str() {
                    ensure!(
                        start == expected || (expected == "HEAD" && sha.as_ref() == Some(&start)),
                        "Stale comparison"
                    );
                }
                let name = self.branch().await?["refName"]
                    .as_str()
                    .unwrap_or("HEAD")
                    .to_owned();
                comparisons.push(Comparison {
                    kind: "branch-range",
                    base: Some(base),
                    head: Some(name),
                    start,
                    commit: None,
                });
            }
        }
        let mut sources = vec![];
        for comp in comparisons {
            sources.push(self.source(input, comp).await?);
        }
        let mut result = json!({"cwd":input["cwd"],"generatedAt":chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis,true),"sources":sources});
        if input["trackedOnly"] == true && input["commitSha"].is_null() {
            result["incomplete"] = json!(true);
        }
        Ok(result)
    }

    async fn source(&self, input: &Value, comp: Comparison) -> Result<Value> {
        let ignore = input["ignoreWhitespace"] == true;
        let mut files = self
            .stats(
                &comp.start,
                comp.commit.as_deref(),
                ignore,
                comp.commit.is_none() && input["trackedOnly"] != true,
            )
            .await?;
        let filter = input["file"]["path"].as_str();
        if let Some(path) = filter {
            valid_path(path)?;
            files.retain(|f| f["path"] == path);
        }
        let mut diff = String::new();
        let mut truncated = false;
        let metadata = input["metadataOnly"] == true;
        if !metadata && !files.is_empty() {
            let mut args = vec![
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "-M",
                "--no-color",
                "--src-prefix=a/",
                "--dst-prefix=b/",
            ];
            if ignore {
                args.push("--ignore-all-space");
            }
            args.push(&comp.start);
            args.extend(comp.commit.as_deref());
            args.push("--");
            if let Some(path) = filter {
                if let Some(old) = files[0]["previousPath"].as_str() {
                    args.push(old);
                }
                args.push(path);
            }
            if files.iter().any(|f| f["untracked"] != true) {
                diff = self.git(&args).await?;
            }
            for (i, file) in files.iter().filter(|f| f["untracked"] == true).enumerate() {
                if i >= 64 || diff.len() > CONTENT_LIMIT {
                    truncated = true;
                    break;
                }
                let path = file["path"].as_str().context("Missing file path")?;
                if self.cwd.join(path).is_dir() {
                    truncated = true;
                    continue;
                }
                let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
                let (_, patch) = self
                    .git
                    .run(
                        self.cwd,
                        &[
                            "diff",
                            "--no-index",
                            "--no-ext-diff",
                            "--no-textconv",
                            "--",
                            null,
                            path,
                        ],
                        false,
                        4 * CONTENT_LIMIT,
                    )
                    .await?;
                ensure!(
                    patch.starts_with(b"diff --git "),
                    "Untracked patch unavailable"
                );
                diff.push_str(&String::from_utf8_lossy(&patch));
            }
            if diff.len() > CONTENT_LIMIT {
                diff.truncate(diff.floor_char_boundary(CONTENT_LIMIT));
                truncated = true;
            }
        }
        for f in &mut files {
            f.as_object_mut().unwrap().remove("untracked");
        }
        self.fingerprints(&mut files, &comp.start, comp.commit.as_deref())
            .await?;
        let mut digest = Sha256::new();
        digest.update(diff.as_bytes());
        digest.update(serde_json::to_vec(&files)?);
        if input["includeFileFingerprints"] != true {
            for file in &mut files {
                file.as_object_mut().unwrap().remove("fingerprint");
            }
        }
        let title = match comp.kind {
            "branch-range" => format!("Changes vs {}", comp.base.as_deref().unwrap_or("HEAD")),
            "commit" => {
                self.line(&[
                    "log",
                    "--no-show-signature",
                    "-1",
                    "--format=%s",
                    comp.commit.as_deref().unwrap(),
                    "--",
                ])
                .await?
            }
            _ => "Working tree".into(),
        };
        let mut result = json!({"id":comp.kind,"kind":comp.kind,"title":if title.trim().is_empty(){"Commit"}else{title.trim()},
            "baseRef":comp.base,"headRef":comp.head,"diff":diff,"diffHash":format!("{:x}",digest.finalize()),
            "truncated":truncated,"patchesDeferred":metadata,"files":files});
        if comp.kind == "branch-range" {
            result["mergeBase"] = json!(comp.start);
        }
        if comp.kind == "commit" {
            result["commitSubject"] = result["title"].clone();
        }
        Ok(result)
    }

    pub(super) async fn contents(&self, input: &Value) -> Result<Value> {
        let kind = required(input, "sourceKind")?;
        let old = input["oldPath"].as_str().context("Missing old path")?;
        let new = input["newPath"].as_str().context("Missing new path")?;
        valid_path(old)?;
        valid_path(new)?;
        let base = input["baseRef"].as_str();
        let (before, after) = match kind {
            "commit" => {
                let sha = required(input, "headRef")?;
                let parent = self.parent(sha).await?;
                ensure!(parent.as_deref() == base, "Mismatched commit parent");
                (parent, Some(sha))
            }
            "working-tree" => (Some(base.unwrap_or("HEAD").into()), None),
            "branch-range" => {
                let name = self.base(base).await?.context("Missing comparison")?;
                (self.merge_base(&name).await?, None)
            }
            _ => bail!("Unsupported diff source"),
        };
        let previous = if input["changeType"] == "new" {
            String::new()
        } else {
            let sha = self
                .resolve(before.as_deref().context("Missing parent")?)
                .await?;
            self.git(&["cat-file", "blob", &format!("{sha}:{old}")])
                .await?
        };
        let current = if input["changeType"] == "deleted" {
            String::new()
        } else if let Some(sha) = after {
            self.git(&["cat-file", "blob", &format!("{sha}:{new}")])
                .await?
        } else {
            let root = self.cwd.to_owned();
            let name = new.to_owned();
            let bytes = tokio::task::spawn_blocking(move || work_file(&root, &name, CONTENT_LIMIT))
                .await??;
            String::from_utf8(bytes)?
        };
        ensure!(
            previous.len() <= CONTENT_LIMIT
                && current.len() <= CONTENT_LIMIT
                && !previous.contains('\0')
                && !current.contains('\0'),
            "Unsupported file contents"
        );
        Ok(json!({"oldContents":previous,"newContents":current}))
    }
}
