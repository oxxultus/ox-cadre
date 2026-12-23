use anyhow::{Context, Result, bail};
use std::{
    env,
    path::PathBuf,
    process::{Command, Stdio},
};
use tokio::{
    net::UnixStream,
    time::{Duration, sleep},
};

pub fn home() -> PathBuf {
    env::var_os("CADRE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env::var_os("HOME").expect("HOME")).join(".cadre"))
}
pub async fn connect() -> Result<UnixStream> {
    let path = home().join("cadred.sock");
    if let Ok(stream) = UnixStream::connect(&path).await {
        return Ok(stream);
    }
    let mut child = Command::new(env::current_exe()?.with_file_name("cadred"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("cadred 실행 실패")?;
    for _ in 0..100 {
        sleep(Duration::from_millis(40)).await;
        if let Ok(stream) = UnixStream::connect(&path).await {
            return Ok(stream);
        }
        if child.try_wait()?.is_some() {
            break;
        }
    }
    bail!(
        "cadred에 연결할 수 없습니다. {} 경로와 권한을 확인하세요.",
        path.display()
    )
}
