//! Evaluate message ranking against synthetic rows without access to a user profile.
#[path = "../src/search/messages.rs"]
mod messages;
use anyhow::Result;
use rusqlite::{Connection, params};
use serde::Deserialize;

#[derive(Deserialize)]
struct Case {
    query: String,
    threads: Vec<Thread>,
}
#[derive(Deserialize)]
struct Thread {
    title: String,
    project: String,
    at: String,
    #[serde(default)]
    messages: Vec<String>,
}
fn main() -> Result<()> {
    let case: Case = serde_json::from_reader(std::io::stdin().lock())?;
    let db = Connection::open_in_memory()?;
    db.execute_batch("CREATE TABLE projection_projects(project_id TEXT PRIMARY KEY,deleted_at TEXT);
    CREATE TABLE orchestration_v2_projection_threads(thread_id TEXT PRIMARY KEY,project_id TEXT,archived_at TEXT,deleted_at TEXT,payload_json TEXT);
    CREATE TABLE orchestration_v2_projection_messages(thread_id TEXT, message_id TEXT,role TEXT,created_at TEXT,search_text TEXT,payload_json TEXT);")?;
    for t in case.threads {
        db.execute(
            "INSERT OR IGNORE INTO projection_projects(project_id) VALUES(?1)",
            [&t.project],
        )?;
        db.execute("INSERT INTO orchestration_v2_projection_threads(thread_id,project_id,payload_json) VALUES(?1,?2,'{}')",params![t.title,t.project])?;
        for (n, message) in t.messages.iter().enumerate() {
            db.execute(
                "INSERT INTO orchestration_v2_projection_messages VALUES(?1,?2,'user',?3,?4,'{}')",
                params![t.title, format!("{}:{n}", t.title), t.at, message],
            )?;
        }
    }
    println!("{}", messages::find(&db, &case.query, 50, None)?);
    Ok(())
}
