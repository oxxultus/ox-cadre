use super::*;
use anyhow::{Result, ensure};
use rusqlite::Connection;
use std::path::Path;

fn status(db: &Connection, path: &Path, editable: bool) -> Result<Value> {
    let pragma = |key: &str| db.pragma_query_value(None, key, |row| row.get::<_, u64>(0));
    let page_size = pragma("page_size")?;
    let file = path.join("workspace.sqlite");
    let command = if editable && cfg!(unix) {
        format!(
            "sqlite3 '{}' 'VACUUM;'",
            file.to_string_lossy().replace('\'', "'\"'\"'")
        )
    } else {
        String::new()
    };
    Ok(
        json!({"databaseBytes":page_size*pragma("page_count")?,"reclaimableBytes":page_size*pragma("freelist_count")?,
        "incrementalVacuumEnabled":pragma("auto_vacuum")?==2,"compactCommand":command,"canReclaim":editable}),
    )
}

impl Diagnostics {
    pub(super) fn storage(&self, app: &App, reclaim: bool) -> Result<ServiceReply> {
        let mut last = self.last_storage.lock().unwrap_or_else(|e| e.into_inner());
        let editable = app.store.can_edit();
        let value = if app.store.db.is_some() {
            let db = app.store.connection()?;
            if reclaim {
                ensure!(editable, "Cannot compact a snapshot");
                db.execute_batch("VACUUM")?;
            }
            status(&db, &self.home, editable)?
        } else {
            Value::Null
        };
        if last.as_ref() != Some(&value) {
            *last = Some(value.clone());
            let _ = self.storage_feed.send(Arc::new(value.clone()));
        }
        Ok(if reclaim {
            (Value::Null, None)
        } else {
            (value, Some(self.storage_feed.subscribe()))
        })
    }
}
