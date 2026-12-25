use crate::{App, auth, command::required, rpc::ServiceReply};
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::sync::Arc;

pub fn handles(tag: &str) -> bool {
    matches!(
        tag,
        "homeWidgets.subscribe" | "homeWidgets.delete" | "homeWidgets.applyEdits"
    )
}

fn snapshot(db: &Connection) -> Result<Value> {
    let mut widgets = vec![];
    if db.table_exists(None, "home_widgets")? {
        let mut stmt = db.prepare(
            "SELECT widget_id,title,elements_json,thread_id,created_at,updated_at
            FROM home_widgets ORDER BY updated_at DESC,widget_id LIMIT 51",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let elements: Vec<Value> = serde_json::from_str(row.get_ref(2)?.as_str()?)?;
            let mut widget = json!({"id":row.get::<_,String>(0)?,"title":row.get::<_,String>(1)?,
                "elements":elements,"createdAt":row.get::<_,String>(4)?,"updatedAt":row.get::<_,String>(5)?});
            if let Some(thread) = row.get::<_, Option<String>>(3)? {
                widget["threadId"] = json!(thread);
            }
            widgets.push(widget);
        }
        ensure!(widgets.len() <= 50, "Too many widgets");
    }
    Ok(json!({"widgets":widgets}))
}

fn edit(db: &Connection, id: &str, input: &Value) -> Result<Value> {
    let row: Option<(String, String)> = db
        .query_row(
            "SELECT elements_json,updated_at FROM home_widgets WHERE widget_id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((raw, previous)) = row else {
        return Ok(json!({"applied":0}));
    };
    let items = input["items"].as_array().context("Invalid items")?;
    let counters = input["counters"].as_array().context("Invalid counters")?;
    ensure!(items.len() + counters.len() <= 1024, "Too many edits");
    let mut elements: Vec<Value> = serde_json::from_str(&raw)?;
    let mut count = 0;
    // Offline taps use absolute values, and must still name the same element.
    for (index, element) in elements.iter_mut().enumerate() {
        if element["type"] == "list" && element["toggleable"] == true {
            for (i, item) in element["items"]
                .as_array_mut()
                .context("Invalid list")?
                .iter_mut()
                .enumerate()
            {
                if let Some(edit) = items
                    .iter()
                    .rev()
                    .find(|v| v["element"] == index && v["item"] == i && v["text"] == item["text"])
                {
                    ensure!(edit["done"].is_boolean(), "Invalid state");
                    item["done"] = edit["done"].clone();
                    count += 1;
                }
            }
        } else if element["type"] == "counter"
            && let Some(edit) = counters
                .iter()
                .rev()
                .find(|v| v["element"] == index && v["label"] == element["label"])
        {
            ensure!(
                edit["value"]
                    .as_i64()
                    .is_some_and(|v| v.unsigned_abs() <= 9_007_199_254_740_991),
                "Invalid counter"
            );
            element["value"] = edit["value"].clone();
            count += 1;
        }
    }
    if count == 0 {
        return Ok(json!({"applied":0}));
    }
    let next =
        DateTime::parse_from_rfc3339(&previous)?.to_utc() + chrono::Duration::milliseconds(1);
    let updated = Utc::now()
        .max(next)
        .to_rfc3339_opts(SecondsFormat::Millis, true);
    db.execute(
        "UPDATE home_widgets SET elements_json=?1,updated_at=?2 WHERE widget_id=?3",
        params![serde_json::to_string(&elements)?, updated, id],
    )?;
    Ok(json!({"applied":count,"updatedAt":updated}))
}

pub async fn call(
    app: App,
    access: auth::Permissions,
    tag: String,
    input: Value,
) -> Result<ServiceReply, Value> {
    let read = tag == "homeWidgets.subscribe";
    if !read && !access.editable {
        return Err(
            json!({"_tag":"EnvironmentAuthorizationError","requiredScope":"orchestration:operate","message":"Widget edits require write access."}),
        );
    }
    tokio::task::spawn_blocking(move || -> Result<ServiceReply> {
        if read && app.store.db.is_none() {
            return Ok((json!({"widgets":[]}), Some(app.widgets.subscribe())));
        }
        let mut db = app.store.connection()?;
        if read {
            return Ok((snapshot(&db)?, Some(app.widgets.subscribe())));
        }
        let id = required(&input, "id")?;
        let tx = db.transaction()?;
        let result = if tag == "homeWidgets.delete" {
            ensure!(
                tx.execute("DELETE FROM home_widgets WHERE widget_id=?1", [id])? == 1,
                "Unknown widget"
            );
            json!({"id":id})
        } else {
            edit(&tx, id, &input)?
        };
        let update = if result["applied"] != 0 && app.widgets.receiver_count() != 0 {
            Some(snapshot(&tx)?)
        } else {
            None
        };
        tx.commit()?;
        if let Some(changed) = update {
            let _ = app.widgets.send(Arc::new(changed));
        }
        Ok((result, None))
    })
    .await
    .ok()
    .and_then(Result::ok)
    .ok_or_else(
        || json!({"_tag":"HomeWidgetError","message":"Could not read or update the widget."}),
    )
}

pub(crate) fn set(app: &App, thread: &str, run: &str, input: &Value) -> Result<Value> {
    let id = input["id"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| format!("home-widget:{}", uuid::Uuid::new_v4()));
    let title = required(input, "title")?;
    let elements = input["elements"].as_array().context("Elements")?;
    ensure!(
        !id.is_empty()
            && id.len() <= 256
            && title.chars().count() <= 200
            && (1..=100).contains(&elements.len()),
        "Invalid widget"
    );
    let mut db = app.store.connection()?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    crate::turn::delegation::active(&tx, thread, run)?;
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    tx.execute("INSERT INTO home_widgets(widget_id,title,elements_json,thread_id,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?5)
        ON CONFLICT(widget_id) DO UPDATE SET title=excluded.title,elements_json=excluded.elements_json,updated_at=excluded.updated_at",
        params![id,title,input["elements"].to_string(),thread,now])?;
    let all = snapshot(&tx)?;
    tx.commit()?;
    let _ = app.widgets.send(Arc::new(all));
    Ok(json!({"id":id,"title":title,"updatedAt":now}))
}
