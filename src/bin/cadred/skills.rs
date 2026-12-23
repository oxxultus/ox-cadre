use crate::store::Skill;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use tokio::process::Command;

fn segment(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}
async fn get(url: String, raw: bool) -> Result<Vec<u8>> {
    let accept = if raw {
        "Accept: application/vnd.github.raw+json"
    } else {
        "Accept: application/vnd.github+json"
    };
    let out = Command::new("curl")
        .args([
            "-q",
            "-fsS",
            "--max-time",
            "25",
            "--max-filesize",
            if raw { "196608" } else { "10000000" },
            "-H",
            accept,
            "-H",
            "User-Agent: cadre",
            &url,
        ])
        .kill_on_drop(true)
        .output()
        .await?;
    ensure!(
        out.status.success(),
        "GitHub 요청 실패. 공개 저장소 주소, 기본 브랜치와 API 호출 한도를 확인하세요. {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(out.stdout)
}
pub fn source(input: &str) -> Result<&str> {
    let input = input.trim().trim_end_matches('/');
    let s = input
        .strip_prefix("https://github.com/")
        .unwrap_or(input)
        .trim_end_matches(".git");
    ensure!(
        s.len() < 200 && s.split('/').count() == 2 && s.split('/').all(segment),
        "owner/repo 또는 GitHub 저장소 URL을 입력하세요."
    );
    Ok(s)
}
pub async fn list(input: &str) -> Result<Value> {
    let repo = source(input)?;
    let url = format!("https://api.github.com/repos/{repo}");
    let meta: Value = serde_json::from_slice(&get(format!("{url}/commits/HEAD"), false).await?)?;
    let sha = meta["sha"].as_str().context("커밋을 찾을 수 없습니다.")?;
    let tree: Value =
        serde_json::from_slice(&get(format!("{url}/git/trees/{sha}?recursive=1"), false).await?)?;
    ensure!(tree["truncated"] != true, "저장소가 너무 큽니다.");
    let paths: Vec<_> = tree["tree"]
        .as_array()
        .context("파일 목록이 없습니다.")?
        .iter()
        .filter(|v| v["type"] == "blob" && v["mode"] != "120000")
        .filter_map(|v| v["path"].as_str())
        .filter(|p| p.split('/').all(segment) && p.split('/').next_back() == Some("SKILL.md"))
        .collect();
    Ok(json!({"repo":repo,"sha":sha,"paths":paths}))
}
pub async fn fetch(input: &str, sha: &str, path: &str) -> Result<(Skill, String)> {
    let repo = source(input)?;
    ensure!(
        sha.len() == 40
            && sha.bytes().all(|b| b.is_ascii_hexdigit())
            && path.split('/').all(segment)
            && path.split('/').next_back() == Some("SKILL.md"),
        "스킬 경로 오류"
    );
    let body = String::from_utf8(
        get(
            format!("https://api.github.com/repos/{repo}/contents/{path}?ref={sha}"),
            true,
        )
        .await?,
    )?;
    let name = body
        .lines()
        .take(30)
        .find_map(|l| l.strip_prefix("name:"))
        .map(|n| n.trim().trim_matches(['\'', '"']))
        .context("스킬 이름이 필요합니다.")?;
    ensure!(
        body.starts_with("---") && crate::store::key(name),
        "SKILL.md의 이름과 헤더를 확인하세요."
    );
    Ok((
        Skill {
            id: format!("{repo}@{sha}/{path}"),
            repo: repo.into(),
            path: path.into(),
            sha: sha.into(),
            name: name.into(),
        },
        body,
    ))
}
