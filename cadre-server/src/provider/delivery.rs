use super::*;
use crate::command::Event;
use rusqlite::Connection;

type Steer = (
    mpsc::OwnedPermit<cadre_codex::SteerInput>,
    String,
    turn::queue::Steer,
);

pub(super) fn send(app: &App, (permit, queued, content): Steer) {
    // Read claimed images after commit and outside the provider lock. A failed read
    // must hold the original message, never send just its text.
    if content.attachments.is_empty() {
        permit.send((
            queued,
            Ok(vec![
                json!({"type":"text","text":content.text,"text_elements":[]}),
            ]),
        ));
        return;
    }
    let app = app.clone();
    tokio::spawn(async move {
        let blocks = crate::assets::prompt(&app, &content.text, &content.attachments, true).await;
        permit.send((queued, blocks));
    });
}

pub(super) struct Delivery {
    pub events: Vec<Event>,
    pub interrupt: Option<String>,
    pub steer: Option<Steer>,
}

fn delivery_intent(input: &Value) -> Result<Option<&str>> {
    let mode = &input["dispatchMode"];
    let intent = match mode["type"].as_str() {
        Some("steer_active" | "restart_active") => {
            required(mode, "targetRunId")?;
            if mode["type"] == "steer_active" {
                "steer"
            } else {
                "restart"
            }
        }
        Some("start_immediately") => match input.get("deliveryIntent") {
            Some(value) => value.as_str().context("Missing delivery intent")?,
            None => return Ok(None),
        },
        _ => return Ok(None),
    };
    ensure!(
        matches!(intent, "auto" | "steer" | "restart"),
        "Invalid delivery intent"
    );
    Ok(Some(intent))
}

// Reserve channel capacity while the run owns the thread. Its worker must not see
// the prompt or cancellation until the caller commits both message and receipt.
pub(super) fn active(
    db: &Connection,
    provider: &Provider,
    pool: &Pool,
    input: &Value,
    now: &str,
) -> Result<Option<Delivery>> {
    let Some(intent) = delivery_intent(input)? else {
        return Ok(None);
    };
    let id = required(input, "threadId")?;
    let active: Option<(String, bool)> = db
        .query_row(
            "SELECT a.run_id, r.status IN ('starting','running')
             FROM cadre_acp_active a JOIN orchestration_v2_projection_runs r USING(thread_id,run_id)
             WHERE a.thread_id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((target, steerable)) = active else {
        return Ok(None);
    };
    ensure!(
        input["dispatchMode"]
            .get("targetRunId")
            .is_none_or(|v| v == &target),
        "Turn changed"
    );
    let mut queued = input.clone();
    queued["dispatchMode"] = json!({"type":"queue_after_active"});
    queued["deliveryIntent"] = json!("auto");
    let (events, work) = turn::begin(db, &queued, id, now, &provider.instance, None, |m| {
        pool.setup.allows(&provider.models, m)
    })?;
    ensure!(work.is_none(), "Active turn changed");
    let key:String=db.query_row("SELECT run_id FROM orchestration_v2_projection_messages WHERE thread_id=?1 AND message_id=?2",
        [id,required(input,"messageId")?],|r|r.get(0))?;
    let mut action = Delivery {
        events,
        interrupt: None,
        steer: None,
    };
    if intent == "restart" {
        ensure!(pool.running.contains_key(&target), "Turn stopped");
        action
            .events
            .extend(turn::queue::restart(db, id, &target, &key, now)?);
        action.interrupt = Some(target);
        return Ok(Some(action));
    }
    let Some(sender) = pool.steering.get(&target) else {
        return Ok(Some(action));
    };
    // A new approval or another redirect can arrive between the composer's check and commit.
    // Keep the new message queued without answering a request the user has not seen.
    let eligible = steerable
        && turn::queue::can_steer(&detail::thread(db, id)?, input.get("turnModes"))
        && !pool.approvals.contains_key(&target)
        && input["attachments"]
            .as_array()
            .is_some_and(|items| items.iter().all(|v| v["type"] == "image"))
        && input["freshContext"] != true
        && input.get("outputSchema").is_none()
        && input["text"]
            .as_str()
            .is_some_and(|text| !text.trim_start().starts_with(['/', '$']));
    if !eligible {
        return Ok(Some(action));
    }
    if turn::queue::pending(db, id)?
        .iter()
        .any(|run| run["id"] != key && (intent == "auto" || !run["steerWhenReadyRunId"].is_null()))
    {
        return Ok(Some(action));
    }
    let Ok(permit) = sender.clone().try_reserve_owned() else {
        return Ok(Some(action));
    };
    let request =
        json!({"type":"queued-message.promote-to-steer","targetRunId":target,"queuedRunId":key});
    let (events, content) = turn::queue::promote(db, id, &request, now)?;
    action.events.extend(events);
    if let Some(content) = content {
        action.steer = Some((permit, key, content));
    }
    Ok(Some(action))
}
