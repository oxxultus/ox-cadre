use super::*;
use axum::{Json, http::StatusCode as Code};
use subtle::ConstantTimeEq;

pub(crate) fn hook(
    app: &App,
    hook: &str,
    token: &str,
    delivery: Option<String>,
    event: &str,
    body: &[u8],
) -> (Code, Json<Value>) {
    let result = (|| -> Result<(Code, Value)> {
        let mut streams = app.workflows.lock()?;
        let db = app.store.connection()?;
        let (name, source, secret): (String, String, String) = db.query_row(
            "SELECT name,source,token FROM cadre_flow_definitions WHERE hook=?1",
            [hook],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        ensure!(
            bool::from(token.as_bytes().ct_eq(secret.as_bytes())),
            "Invalid token"
        );
        let flow: Flow = serde_json::from_str(&source)?;
        if body.len() > 65536 {
            return Ok((
                Code::PAYLOAD_TOO_LARGE,
                json!({"error":"workflow_input_too_large"}),
            ));
        }
        let Ok(input) = serde_json::from_slice::<Value>(body) else {
            return Ok((Code::BAD_REQUEST, json!({"error":"invalid_json"})));
        };
        match flow.trigger {
            definition::Trigger::Issues => ensure!(
                event == "issues" && input["issue"].is_object(),
                "Expected issue"
            ),
            definition::Trigger::PullRequest => ensure!(
                event == "pull_request" && input["pull_request"].is_object(),
                "Expected PR"
            ),
            definition::Trigger::Webhook => {}
            _ => bail!("No hook"),
        }
        let key = format!(
            "hook:{hook}:{}",
            delivery
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| Uuid::new_v4().to_string())
        );
        let recent: i64 = db.query_row(
            "SELECT count(*) FROM cadre_flow_runs WHERE name=?1 AND started>=?2",
            params![
                name,
                crate::scheduled::time::iso(Utc::now() - chrono::Duration::minutes(1))
            ],
            |r| r.get(0),
        )?;
        if recent >= 60 {
            return Ok((Code::TOO_MANY_REQUESTS, json!({"error":"busy"})));
        }
        let id = engine::create(&db, &name, &input, &key)?;
        streams.changed(&db)?;
        Ok((Code::ACCEPTED, json!({"runId":id})))
    })();
    match result {
        Ok((code, v)) => (code, Json(v)),
        Err(_) => (Code::NOT_FOUND, Json(json!({"error":"hook_not_found"}))),
    }
}
