mod template;
use super::*;
use axum::{
    Json,
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, HeaderName, Method, StatusCode},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use hmac::{Hmac, Mac};
use subtle::ConstantTimeEq;
use template::Data;

fn token() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

pub(super) fn clear(db: &Connection, id: &str) -> Result<()> {
    db.execute("DELETE FROM cadre_hooks WHERE id=?1", [id])?;
    db.execute("DELETE FROM cadre_deliveries WHERE task_id=?1", [id])?;
    Ok(())
}

pub(super) fn configure(
    db: &Connection,
    id: &str,
    old: Option<&Value>,
    schedule: &mut Value,
) -> Result<()> {
    if schedule["type"] != "webhook" {
        return clear(db, id);
    }
    ensure!(
        id.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
            && !matches!(id, "." | ".."),
        "Invalid webhook task id"
    );
    ensure!(
        schedule
            .as_object()
            .is_some_and(|m| m.keys().all(|k| matches!(
                k.as_str(),
                "type" | "signature" | "filters" | "dedupe" | "maxDeliveryAgeMinutes"
            )))
            && (schedule["maxDeliveryAgeMinutes"].is_null()
                || schedule["maxDeliveryAgeMinutes"]
                    .as_u64()
                    .is_some_and(|m| (1..=1440).contains(&m))),
        TaskError("Invalid webhook settings or delivery age.")
    );
    let existing = old.map(|t| &t["schedule"]);
    for key in ["filters", "dedupe", "signature", "maxDeliveryAgeMinutes"] {
        if schedule.get(key).is_none()
            && let Some(saved) = existing.and_then(|v| v.get(key))
        {
            schedule[key] = saved.clone();
        }
    }
    if let Some(filters) = schedule.get("filters") {
        let filters = filters.as_array().context("Invalid webhook filters")?;
        ensure!(filters.len() <= 16, "Too many filters");
        for filter in filters {
            let path = required(filter, "path")?;
            ensure!(
                matches!(path.split('.').next(), Some("body" | "headers" | "query"))
                    && path.split('.').all(|s| !s.trim().is_empty())
                    && path.split('.').count() <= 32
                    && match required(filter, "op")? {
                        "equals" | "notEquals" | "startsWith" => filter["value"].is_string(),
                        "in" => filter["value"].as_array().is_some_and(|a| !a.is_empty()
                            && a.iter().all(|v| v.as_str().is_some_and(|s| !s.is_empty()
                                && s.trim() == s
                                && !s.contains(',')))),
                        "exists" => true,
                        _ => false,
                    },
                "Invalid webhook filter"
            );
        }
    }
    if let Some(dedupe) = schedule.get("dedupe") {
        for (key, val) in dedupe
            .as_object()
            .context("Invalid webhook deduplication")?
        {
            ensure!(
                match key.as_str() {
                    "replayKey" | "coalesceKey" => val
                        .as_str()
                        .is_some_and(|v| v.len() <= 2048 && v.contains("{{") && v.contains("}}")),
                    "coalesceWindowSeconds" =>
                        val.as_u64().is_some_and(|n| (10..=3600).contains(&n)),
                    _ => false,
                },
                "Invalid webhook deduplication"
            );
        }
    }
    let signature = &mut schedule["signature"];
    let secret = if signature.is_null() {
        None
    } else {
        ensure!(
            signature.get("secretRef").is_none(),
            TaskError("Use a dedicated webhook signing secret.")
        );
        let header = required(signature, "header")?;
        ensure!(
            HeaderName::try_from(header).is_ok()
                && !header.eq_ignore_ascii_case("cookie")
                && matches!(required(signature, "encoding")?, "hex" | "base64")
                && signature["prefix"].is_string(),
            "Invalid webhook signature policy"
        );
        let secret = if signature.get("secret").is_some() {
            required(signature, "secret")?.to_owned()
        } else {
            db.query_row("SELECT secret FROM cadre_hooks WHERE id=?1", [id], |r| {
                r.get::<_, String>(0)
            })?
        };
        ensure!(secret.len() <= 4096, "Signing secret too long");
        *signature =
            json!({"header":header,"encoding":signature["encoding"],"prefix":signature["prefix"]});
        Some(secret)
    };
    db.execute(
        "INSERT INTO cadre_hooks(id,token,secret) VALUES(?1,?2,?3)
        ON CONFLICT(id) DO UPDATE SET secret=excluded.secret",
        params![id, token(), secret],
    )?;
    Ok(())
}

pub(super) fn endpoint(db: &Connection, task: &mut Value, service: &Scheduler) -> Result<()> {
    if task["schedule"]["type"] == "webhook" {
        let id = required(task, "id")?;
        let (token, signed): (String, bool) = db.query_row(
            "SELECT token,secret IS NOT NULL FROM cadre_hooks WHERE id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let path = format!("/api/hooks/{id}/{token}");
        let url = match service.relay.lock().unwrap().as_deref() {
            Some(base) => {
                let mut url = url::Url::parse(base)?;
                url.path_segments_mut()
                    .map_err(|_| anyhow::anyhow!("Invalid webhook relay"))?
                    .extend([id, token.as_str()]);
                url.to_string()
            }
            None => format!("{}{path}", service.origin),
        };
        task["webhook"] = json!({"path":path,"url":url,"hasSecret":signed});
    }
    Ok(())
}

pub(super) fn rotate(db: &Connection, id: &str) -> Result<Value> {
    let task = load(db, id)?.context("Unknown task")?;
    ensure!(
        task["schedule"]["type"] == "webhook"
            && db.execute(
                "UPDATE cadre_hooks SET token=?1 WHERE id=?2",
                params![token(), id]
            )? == 1,
        "Not a webhook"
    );
    Ok(json!({"task":task}))
}

pub(super) fn history(db: &Connection, input: &Value, detail: bool) -> Result<Value> {
    let id = required(input, "id")?;
    ensure!(load(db, id)?.is_some(), "Task unavailable");
    if detail {
        let data: String = db.query_row(
            "SELECT data FROM cadre_deliveries WHERE task_id=?1 AND id=?2",
            [id, required(input, "deliveryId")?],
            |r| r.get(0),
        )?;
        return Ok(json!({"delivery":serde_json::from_str::<Value>(&data)?}));
    }
    let mut stmt=db.prepare("SELECT json_remove(data,'$.body','$.headers','$.query','$.renderedPrompt','$.bodyTruncated')
        FROM cadre_deliveries WHERE task_id=?1 ORDER BY rowid DESC LIMIT 50")?;
    let mut deliveries = vec![];
    for row in stmt.query_map([id], |r| r.get::<_, String>(0))? {
        let row: Value = serde_json::from_str(&row?)?;
        if input["acceptAnyOutcome"] == true
            || !matches!(
                row["outcome"].as_str(),
                Some("duplicate" | "coalesced" | "filtered")
            )
        {
            deliveries.push(row);
        }
    }
    Ok(json!({"deliveries":deliveries}))
}

fn verify(rule: &Value, secret: &str, headers: &HeaderMap, bytes: &[u8]) -> Result<bool> {
    let mut values = headers.get_all(required(rule, "header")?).iter();
    let Some(signature) = values
        .next()
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix(rule["prefix"].as_str()?))
    else {
        return Ok(false);
    };
    if values.next().is_some() {
        return Ok(false);
    }
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes())?;
    mac.update(bytes);
    let digest = mac.finalize().into_bytes();
    let expected = if rule["encoding"] == "hex" {
        format!("{digest:x}")
    } else {
        STANDARD.encode(digest)
    };
    Ok(bool::from(expected.as_bytes().ct_eq(signature.as_bytes())))
}

fn key(data: &Data, template: &Value) -> Option<String> {
    let (key, missing) = data.render(template.as_str()?, false).ok()?;
    missing
        .is_empty()
        .then(|| format!("{:x}", Sha256::digest(key)))
}

struct Incoming {
    relay: Option<crate::auth::connect::Delivery>,
    id: String,
    token: String,
    method: Method,
    headers: HeaderMap,
    query: String,
    body: Bytes,
}

type Reply = (StatusCode, Json<Value>);

fn failure(status: StatusCode, reason: &str) -> Reply {
    (status, Json(json!({"error":reason})))
}

fn deliver(app: App, req: Incoming) -> Result<Reply> {
    let service = &app.scheduled;
    let _lock = service
        .serial
        .lock()
        .map_err(|_| anyhow::anyhow!("Scheduler unavailable"))?;
    let id = req.id.as_str();
    let missing = || failure(StatusCode::NOT_FOUND, "hook_not_found");
    let db = app.store.connection()?;
    let Some((token, secret)) = db
        .query_row(
            "SELECT token,secret FROM cadre_hooks WHERE id=?1",
            [id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
        )
        .optional()?
    else {
        return Ok(missing());
    };
    if !bool::from(token.as_bytes().ct_eq(req.token.as_bytes())) {
        return Ok(missing());
    }
    let task = load(&db, id)?.context("Unknown task")?;
    let schedule = &task["schedule"];
    if schedule["type"] != "webhook" {
        return Ok(missing());
    }
    let now = Utc::now();
    let at = now.timestamp_millis();
    let relay_id = req.relay.as_ref().map(|r| r.id.as_str());
    if let Some(delivery) = relay_id {
        // The scheduler lock spans admission and dispatch. Relay retries outlive the visible log.
        db.execute(
            "DELETE FROM cadre_relay_deliveries WHERE seen_at<?1",
            [at - 26 * 3600 * 1000],
        )?;
        if db.query_row(
            "SELECT EXISTS(SELECT 1 FROM cadre_relay_deliveries WHERE id=?1)",
            [delivery],
            |r| r.get::<_, bool>(0),
        )? {
            return Ok((
                StatusCode::ACCEPTED,
                Json(json!({"deliveryId":Uuid::new_v4()})),
            ));
        }
    }
    let count: i64 = db.query_row(
        "SELECT count(*) FROM cadre_deliveries WHERE task_id=?1 AND received>?2",
        params![id, at - 60_000],
        |r| r.get(0),
    )?;
    if count >= 60 {
        return Ok(failure(StatusCode::TOO_MANY_REQUESTS, "rate_limited"));
    }
    let delivery_id = Uuid::new_v4().to_string();
    let signature = &schedule["signature"];
    ensure!(
        signature.is_null() == secret.is_none(),
        "Missing signing key"
    );
    let verified = match secret {
        None => false,
        Some(secret) => verify(signature, &secret, &req.headers, &req.body)?,
    };
    let rejected = !signature.is_null() && !verified;
    drop(db);
    let empty = HeaderMap::new();
    let data = Data::new(
        req.method,
        if rejected { &empty } else { &req.headers },
        if rejected { "" } else { &req.query },
        if rejected { &[] } else { &req.body },
        id,
        signature["header"].as_str().unwrap_or_default(),
    );
    let dedupe = &schedule["dedupe"];
    let received = req.relay.as_ref().map_or(now, |r| r.received);
    let expired = schedule["maxDeliveryAgeMinutes"]
        .as_i64()
        .is_some_and(|m| now.signed_duration_since(received) > chrono::TimeDelta::minutes(m));
    let replay = key(&data, &dedupe["replayKey"]);
    let group = key(&data, &dedupe["coalesceKey"]);
    let window = dedupe["coalesceWindowSeconds"].as_i64().unwrap_or(120) * 1000;
    let mut prompt = None;
    let mut absent = vec![];
    let seen = |column: &str, value: &Option<String>, since: i64| -> Result<bool> {
        let Some(key) = value else { return Ok(false) };
        let db = app.store.connection()?;
        let query = format!(
            "SELECT EXISTS(SELECT 1 FROM cadre_deliveries
            WHERE task_id=?1 AND {column}=?2 AND received>=?3)"
        );
        Ok(db.query_row(&query, params![id, key, since], |row| row.get(0))?)
    };
    let filtered = || {
        schedule["filters"]
            .as_array()
            .is_some_and(|filters| !filters.iter().all(|f| data.matches(f)))
    };
    let busy = task["lastRunQueued"] == true
        || task["lastRunInProgress"] == true
        || task["lastRunStatus"] == "running";
    let (mut outcome, mut status) = if rejected {
        ("rejected_signature", StatusCode::UNAUTHORIZED)
    } else if expired {
        ("expired", StatusCode::GONE)
    } else if task["enabled"] != true {
        ("disabled", StatusCode::CONFLICT)
    } else if filtered() {
        ("filtered", StatusCode::ACCEPTED)
    } else if seen("replay", &replay, 0)? {
        ("duplicate", StatusCode::ACCEPTED)
    } else if seen("cohort", &group, at - window)? {
        ("coalesced", StatusCode::ACCEPTED)
    } else if busy {
        ("rate_limited", StatusCode::TOO_MANY_REQUESTS)
    } else if let Ok((rendered, missing)) = data.render(required(&task, "prompt")?, true) {
        prompt = Some(rendered);
        absent = missing;
        ("accepted", StatusCode::ACCEPTED)
    } else {
        ("dispatch_failed", StatusCode::BAD_REQUEST)
    };
    if let Some(delivery) = relay_id
        && status != StatusCode::TOO_MANY_REQUESTS
    {
        app.store.connection()?.execute(
            "INSERT INTO cadre_relay_deliveries(id,seen_at) VALUES(?1,?2)",
            params![delivery, at],
        )?;
    }
    if let Some(text) = &prompt {
        if !execute(&app, id, false, Some(text)).is_ok_and(|v| v["lastRunStatus"] == "succeeded") {
            if let Some(delivery) = relay_id {
                app.store
                    .connection()?
                    .execute("DELETE FROM cadre_relay_deliveries WHERE id=?1", [delivery])?;
            }
            outcome = "dispatch_failed";
            status = StatusCode::INTERNAL_SERVER_ERROR;
        }
        service.changed.notify_one();
    }
    let mut db = app.store.connection()?;
    let end = data
        .body
        .floor_char_boundary(data.body.len().min(64 * 1024));
    let error = match outcome {
        "rejected_signature" => Some("invalid_signature"),
        "disabled" => Some("hook_disabled"),
        "rate_limited" => Some("rate_limited"),
        "expired" => Some("delivery_too_old"),
        "dispatch_failed" => Some("dispatch_failed"),
        _ => None,
    };
    let mut row = json!({"id":delivery_id,"taskId":id,"receivedAt":time::iso(received),"method":data.method.as_str(),
        "contentType":data.headers["content-type"],"bodyBytes":req.body.len(),"signatureVerified":verified,
        "outcome":outcome,"error":error,"query":data.query,"headers":data.headers,"missingFields":absent,
        "body":&data.body[..end],"bodyTruncated":end<data.body.len(),"renderedPrompt":prompt});
    if rejected {
        row["body"] = json!("");
        row["bodyTruncated"] = json!(!req.body.is_empty());
    }
    let tx = db.transaction()?;
    let accepted = outcome == "accepted";
    tx.execute("INSERT INTO cadre_deliveries(id,task_id,received,replay,cohort,data) VALUES(?1,?2,?3,?4,?5,?6)",
        params![delivery_id,id,at,accepted.then_some(replay).flatten(),accepted.then_some(group).flatten(),row.to_string()])?;
    tx.execute(
        "DELETE FROM cadre_deliveries WHERE task_id=?1 AND rowid NOT IN (
        SELECT rowid FROM cadre_deliveries WHERE task_id=?1 ORDER BY rowid DESC LIMIT 60)",
        [id],
    )?;
    tx.commit()?;
    if prompt.is_some() {
        service.publish(&db)?;
    }
    Ok(match error {
        Some(message) => failure(status, message),
        None => (status, Json(json!({"deliveryId":delivery_id}))),
    })
}

pub(crate) async fn handle(
    State(app): State<App>,
    Path((id, token)): Path<(String, String)>,
    method: Method,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !app.store.can_edit()
        || method == Method::HEAD
        || query.as_ref().is_some_and(|v| v.len() > 8192)
    {
        return failure(StatusCode::NOT_FOUND, "hook_not_found").into_response();
    }
    if headers.iter().any(|(_, v)| v.as_bytes().len() > 8192)
        || headers
            .iter()
            .map(|(k, v)| k.as_str().len() + v.as_bytes().len())
            .sum::<usize>()
            > 32768
    {
        return failure(
            StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE,
            "headers_too_large",
        )
        .into_response();
    }
    let relay = match crate::auth::connect::delivery(&app, &headers, &id).await {
        Ok(relay) => relay,
        Err(_) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                [("retry-after", "30")],
                Json(json!({"error":"relay_proof_unavailable"})),
            )
                .into_response();
        }
    };
    if id.starts_with("wf-") {
        if method != Method::POST {
            return failure(StatusCode::METHOD_NOT_ALLOWED, "post_required").into_response();
        }
        let delivery = relay.as_ref().map(|v| v.id.clone()).or_else(|| {
            headers
                .get("x-github-delivery")?
                .to_str()
                .ok()
                .map(str::to_owned)
        });
        let event = headers
            .get("x-github-event")
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        return tokio::task::spawn_blocking(move || {
            crate::workflows::hook(&app, &id, &token, delivery, &event, &body)
        })
        .await
        .unwrap_or_else(|_| failure(StatusCode::INTERNAL_SERVER_ERROR, "internal_error"))
        .into_response();
    }
    let request = Incoming {
        relay,
        id,
        token,
        method,
        headers,
        body,
        query: query.unwrap_or_default(),
    };
    tokio::task::spawn_blocking(move || deliver(app, request))
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_else(|| failure(StatusCode::INTERNAL_SERVER_ERROR, "internal_error"))
        .into_response()
}
