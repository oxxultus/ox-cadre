use super::*;
use cadre_provider_core::Plan;

fn change_status(db: &Connection, mut plan: Value, status: &str) -> Result<Event> {
    let run = plan["runId"].as_str().map(str::to_owned);
    plan["status"] = json!(status);
    ensure!(
        db.execute(
            "UPDATE orchestration_v2_projection_plans SET status=?1,payload_json=?2
        WHERE plan_id=?3 AND thread_id=?4 AND status='active'",
            params![
                status,
                plan.to_string(),
                required(&plan, "id")?,
                required(&plan, "threadId")?
            ]
        )? == 1,
        "Plan is no longer active"
    );
    Ok(Event::new("plan.updated", plan, run.as_deref()))
}

pub(super) fn implement(db: &Connection, thread: &str, reference: &Value) -> Result<Event> {
    ensure!(
        reference["threadId"] == thread,
        "Plan belongs to another thread"
    );
    let raw: String = db.query_row(
        "SELECT payload_json FROM orchestration_v2_projection_plans
         WHERE thread_id=?1 AND plan_id=?2 AND kind='proposed_plan' AND status='active'",
        [thread, required(reference, "planId")?],
        |row| row.get(0),
    )?;
    change_status(db, serde_json::from_str(&raw)?, "completed")
}

pub(crate) fn save(db: &Connection, job: &Job, now: &str, plan: Plan) -> Result<Vec<Event>> {
    let thread = &job.thread;
    let run = &job.run;
    ensure!(
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM cadre_acp_active WHERE thread_id=?1 AND run_id=?2)",
            [thread, run],
            |r| r.get::<_, bool>(0)
        )?,
        "Run ended"
    );
    let (kind, node_kind, details) = match plan {
        Plan::Proposal(markdown) => ("proposed_plan", "plan", json!({"markdown":markdown})),
        Plan::Todo { steps, explanation } => {
            let mut fields = json!({"steps":steps});
            if let Some(text) = explanation {
                fields["explanation"] = json!(text);
            }
            ("todo_list", "todo_list", fields)
        }
    };
    let mut events = vec![];
    // Codex sends complete task list snapshots. Update the same card and preserve its position.
    let existing: Option<String> = db
        .query_row(
            "SELECT payload_json FROM orchestration_v2_projection_turn_items
         WHERE thread_id=?1 AND run_id=?2 AND type=?3 ORDER BY ordinal DESC LIMIT 1",
            [thread, run, kind],
            |r| r.get(0),
        )
        .optional()?;
    let mut item = if let Some(raw) = &existing {
        serde_json::from_str(raw)?
    } else {
        let mut stmt = db.prepare(
            "SELECT payload_json FROM orchestration_v2_projection_plans
            WHERE thread_id=?1 AND kind=?2 AND status='active'",
        )?;
        let previous = stmt
            .query_map([thread.as_str(), kind], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for raw in previous {
            events.push(change_status(
                db,
                serde_json::from_str(&raw)?,
                "superseded",
            )?);
        }
        let node_id = Uuid::new_v4().to_string();
        let node = json!({"id":node_id,"threadId":thread,"runId":run,"rootNodeId":node_id,"parentNodeId":null,
            "kind":node_kind,"status":"completed","countsForRun":false,"providerThreadId":null,
            "providerTurnId":null,"nativeItemRef":null,"runtimeRequestId":null,"checkpointScopeId":null,
            "startedAt":now,"completedAt":now});
        db.execute(
            "INSERT INTO orchestration_v2_projection_nodes
            (node_id,thread_id,run_id,root_node_id,kind,status,started_at,completed_at,payload_json)
            VALUES(?1,?2,?3,?1,?4,'completed',?5,?5,?6)",
            params![node_id, thread, run, node_kind, now, node.to_string()],
        )?;
        events.push(Event::new("node.updated", node, Some(run)));
        let mut item = new_item(db, thread, run, now)?;
        item["type"] = json!(kind);
        item["status"] = json!("completed");
        item["nodeId"] = json!(node_id);
        item["planId"] = json!(Uuid::new_v4());
        item
    };
    let id = required(&item, "planId")?.to_owned();
    let node = required(&item, "nodeId")?.to_owned();
    let mut artifact =
        json!({"id":id,"threadId":thread,"runId":run,"nodeId":node,"kind":kind,"status":"active"});
    artifact
        .as_object_mut()
        .unwrap()
        .extend(details.as_object().unwrap().clone());
    item.as_object_mut()
        .context("Invalid plan")?
        .remove("explanation");
    item.as_object_mut()
        .unwrap()
        .extend(details.as_object().unwrap().clone());
    item["updatedAt"] = json!(now);
    item["completedAt"] = json!(now);
    if kind == "proposed_plan" {
        item["streaming"] = json!(false);
    }
    ensure!(db.execute("INSERT INTO orchestration_v2_projection_plans (plan_id,thread_id,run_id,node_id,kind,status,payload_json)
        VALUES(?1,?2,?3,?4,?5,'active',?6) ON CONFLICT(plan_id) DO UPDATE SET payload_json=excluded.payload_json
        WHERE thread_id=?2 AND run_id=?3 AND status='active'",
        params![id,thread,run,node,kind,artifact.to_string()])?==1,"Plan expired");
    save_item(db, &item, existing.is_none())?;
    events.push(Event::new("plan.updated", artifact, Some(run)));
    events.push(Event::new("turn-item.updated", item, Some(run)));
    Ok(events)
}
