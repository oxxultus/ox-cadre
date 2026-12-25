use super::*;
use sha2::{Digest, Sha256};

const MAX_DIFF: usize = 8 * 1024 * 1024;
const PAGE: usize = 1024 * 1024;

fn sha(v: &Value) -> Result<&str> {
    v.as_str()
        .filter(|s| refs::valid_sha(s))
        .context("Invalid commit")
}

fn path(v: &Value) -> Result<&str> {
    v.as_str()
        .filter(|s| {
            s.len() <= 4096
                && !s.contains(['\0', '\\'])
                && s.split('/').all(|part| !matches!(part, "" | "." | ".."))
        })
        .context("Invalid path")
}

fn slice(bytes: &[u8], input: &Value) -> Result<Value> {
    let hash = format!("{:x}", Sha256::digest(bytes));
    let mut offset = 0;
    if let Some(cursor) = input.get("cursor") {
        let (prefix, index) = cursor
            .as_str()
            .and_then(|s| s.split_once(':'))
            .context("Invalid cursor")?;
        ensure!(prefix == hash, "Diff changed");
        offset = index.parse::<usize>()?;
        ensure!(
            offset > 0
                && offset < bytes.len()
                && bytes[offset - 1] == b'\n'
                && bytes[offset..].starts_with(b"diff --git "),
            "Invalid offset"
        );
    }
    let mut patch = Vec::new();
    let mut truncated = false;
    let mut next = None;
    let mut start = offset;
    while start < bytes.len() {
        let end = bytes[start..]
            .windows(12)
            .position(|w| w == b"\ndiff --git ")
            .map_or(bytes.len(), |i| start + i + 1);
        let file = &bytes[start..end];
        if file.len() > PAGE {
            truncated = true;
        } else if patch.len() + file.len() > PAGE {
            next = Some(format!("{hash}:{start}"));
            break;
        } else {
            patch.extend_from_slice(file)
        }
        start = end;
    }
    Ok(json!({"patch":String::from_utf8_lossy(&patch),"truncated":truncated,"nextCursor":next}))
}

impl Pull<'_> {
    async fn bytes(&self, endpoint: &str, accept: &str, limit: usize) -> Result<Vec<u8>> {
        let (ok, data) = self
            .repo
            .git
            .run(
                self.repo.cwd,
                &["api", "--hostname", "github.com", endpoint, "-H", accept],
                true,
                limit,
            )
            .await?;
        ensure!(ok, "GitHub unavailable");
        Ok(data)
    }

    async fn api(&self, endpoint: &str) -> Result<Value> {
        self.repo
            .gh(&["api", "--hostname", "github.com", endpoint])
            .await
    }

    // Use only commit IDs confirmed by the pull request. A client cannot select an arbitrary ref.
    async fn revision<'a>(&self, input: &'a Value) -> Result<Option<&'a str>> {
        let Some(commit) = input.get("commit") else {
            return Ok(None);
        };
        let oid = sha(commit)?;
        for index in 1..=3 {
            let page = self
                .api(&format!(
                    "repos/{}/pulls/{}/commits?per_page=100&page={index}",
                    self.name, self.n
                ))
                .await?;
            let rows = page.as_array().context("No commits")?;
            if rows.iter().any(|r| r["sha"] == oid) {
                return Ok(Some(oid));
            }
            if rows.len() < 100 {
                break;
            }
        }
        bail!("Unknown PR commit")
    }

    pub(super) async fn diff(&self, input: &Value) -> Result<Value> {
        ensure!(
            input.get("path").is_none(),
            "Single-file patches not advertised"
        );
        let key = match self.revision(input).await? {
            Some(id) => format!("commits/{id}"),
            None => format!("pulls/{}", self.n),
        };
        let bytes = self
            .bytes(
                &format!("repos/{}/{key}", self.name),
                "Accept: application/vnd.github.diff",
                MAX_DIFF,
            )
            .await?;
        slice(&bytes, input)
    }

    async fn file(&self, oid: &str, name: &str) -> Result<String> {
        let encoded = name
            .split('/')
            .map(|part| {
                url::form_urlencoded::byte_serialize(part.as_bytes())
                    .collect::<String>()
                    .replace('+', "%20")
            })
            .collect::<Vec<_>>()
            .join("/");
        let bytes = self
            .bytes(
                &format!("repos/{}/contents/{encoded}?ref={oid}", self.name),
                "Accept: application/vnd.github.raw+json",
                PAGE,
            )
            .await?;
        ensure!(!bytes.contains(&0), "Binary file");
        Ok(String::from_utf8(bytes)?)
    }

    pub(super) async fn contents(&self, input: &Value) -> Result<Value> {
        let root = format!("repos/{}", self.name);
        let (base, head, files) = if let Some(oid) = self.revision(input).await? {
            let data = self.api(&format!("{root}/commits/{oid}")).await?;
            ensure!(sha(&data["sha"])? == oid, "Different commit");
            (
                sha(&data["parents"][0]["sha"])?.to_owned(),
                oid.to_owned(),
                data["files"].clone(),
            )
        } else {
            let data = self.api(&format!("{root}/pulls/{}", self.n)).await?;
            ensure!(data["number"] == self.n, "Different PR");
            let base = sha(&data["base"]["sha"])?;
            let head = sha(&data["head"]["sha"])?;
            let compare = self
                .api(&format!("{root}/compare/{base}...{head}?per_page=1"))
                .await?;
            (
                sha(&compare["merge_base_commit"]["sha"])?.to_owned(),
                head.to_owned(),
                compare["files"].clone(),
            )
        };
        let name = if input["changeType"] == "deleted" {
            path(&input["oldPath"])?
        } else {
            path(&input["newPath"])?
        };
        let file = files
            .as_array()
            .and_then(|rows| rows.iter().find(|row| row["filename"] == name))
            .context("Unknown changed file")?;
        let change = required(file, "status")?;
        let prior = if change == "renamed" {
            path(&file["previous_filename"])?
        } else {
            name
        };
        ensure!(
            change == "added" || input["oldPath"] == prior,
            "Previous path mismatch"
        );
        ensure!(
            change == "removed" || input["newPath"] == name,
            "New path mismatch"
        );
        let old = if change == "added" {
            String::new()
        } else {
            self.file(&base, prior).await?
        };
        let new = if change == "removed" {
            String::new()
        } else {
            self.file(&head, name).await?
        };
        Ok(json!({"oldContents":old,"newContents":new}))
    }
}
