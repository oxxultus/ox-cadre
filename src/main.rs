use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
async fn rpc(request: Value) -> Result<Value> {
    let mut stream = cadre::connect().await?;
    stream.write_all(format!("{request}\n").as_bytes()).await?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).await?;
    let mut response: Value = serde_json::from_str(&line)?;
    if let Some(err) = response["error"].as_str() {
        bail!("{err}")
    }
    Ok(response["data"].take())
}
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let action = args.first().map(String::as_str).unwrap_or("help");
    if action == "stop" {
        rpc(json!({"op":"shutdown"})).await?;
        return Ok(());
    }
    if !matches!(action, "status" | "add" | "chat") {
        println!("cadre status | add [path] | chat <prompt> | stop");
        return Ok(());
    }
    let s = rpc(json!({"op":"overview"})).await?;
    if action == "status" {
        for p in s["config"]["projects"].as_array().unwrap() {
            println!(
                "{}\t{}",
                p["name"].as_str().unwrap(),
                p["path"].as_str().unwrap()
            )
        }
        println!("{} chats", s["chats"].as_array().unwrap().len());
        return Ok(());
    }
    let path = std::path::Path::new(if action == "add" {
        args.get(1).map(String::as_str).unwrap_or(".")
    } else {
        "."
    })
    .canonicalize()?;
    if action == "add" {
        rpc(json!({"op":"add","workspace":s["config"]["workspaces"][0]["id"],"path":path})).await?;
        println!("{}", path.display());
        return Ok(());
    }
    let p = s["config"]["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["path"] == path.to_str().unwrap_or(""))
        .context("프로젝트에서 cadre add를 먼저 실행하세요.")?;
    let id=rpc(json!({"op":"send","project":p["id"],"prompt":args[1..].join(" "),"provider":p["base"]["provider"],"model":p["base"]["model"]})).await?;
    loop {
        let c = rpc(json!({"op":"chat","id":id})).await?;
        let last = c["turns"].as_array().unwrap().last().unwrap();
        if last["status"] != "running" {
            for a in last["answers"].as_array().unwrap() {
                println!(
                    "{}\n{}",
                    a["name"].as_str().unwrap(),
                    a["text"].as_str().unwrap()
                );
            }
            println!("{}", last["summary"].as_str().unwrap());
            if last["status"] != "done" {
                bail!("작업이 완료되지 않았습니다.")
            }
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    }
    Ok(())
}
