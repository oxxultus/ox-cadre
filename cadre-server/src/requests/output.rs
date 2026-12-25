//! Only the live provider turn can submit output. No HTTP or filesystem
//! schema resolvers are enabled, including for schemas sent over peer links.
use super::*;

pub(crate) fn validator(schema: &Value) -> Result<jsonschema::Validator> {
    ensure!(
        schema.is_object() && schema.to_string().encode_utf16().count() <= 32000,
        "Invalid output schema"
    );
    jsonschema::options()
        .with_draft(jsonschema::Draft::Draft202012)
        .with_pattern_options(
            jsonschema::PatternOptions::regex()
                .size_limit(1024 * 1024)
                .dfa_size_limit(1024 * 1024),
        )
        .build(schema)
        .map_err(|_| anyhow::anyhow!("Invalid output schema"))
}

// A later turn may finish the newest outstanding request in its conversation.
// Never cross a fresh context, a newer schema, or a turn that never started.
pub(crate) fn target(
    db: &Connection,
    thread: &str,
    active: &str,
) -> Result<Option<(String, Value)>> {
    use rusqlite::OptionalExtension;
    let record: Option<(String, String)> = db
        .query_row(
            "WITH current AS (
            SELECT ordinal FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2
         ), asked AS (
            SELECT run_id,ordinal,status,payload_json FROM orchestration_v2_projection_runs
            WHERE thread_id=?1 AND ordinal<=(SELECT ordinal FROM current)
              AND (run_id=?2 OR (status!='queued' AND NOT (status='cancelled'
                AND json_extract(payload_json,'$.startedAt') IS NULL
                AND json_extract(payload_json,'$.restartContinuationOfRunId') IS NULL)))
              AND json_type(payload_json,'$.outputSchema')='object'
            ORDER BY ordinal DESC LIMIT 1
         )
         SELECT run_id,payload_json FROM asked
         WHERE run_id=?2 OR (status='completed' AND json_type(payload_json,'$.output') IS NULL
            AND NOT EXISTS (
                SELECT 1 FROM orchestration_v2_projection_runs newer
                WHERE newer.thread_id=?1 AND newer.ordinal>asked.ordinal
                AND newer.ordinal<=(SELECT ordinal FROM current)
                AND (newer.run_id=?2 OR json_extract(newer.payload_json,'$.startedAt') IS NOT NULL)
                AND json_extract(newer.payload_json,'$.freshContext')=1
            ))",
            params![thread, active],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    record
        .map(|(id, s)| Ok((id, serde_json::from_str(&s)?)))
        .transpose()
}

pub(crate) fn submit(
    store: &crate::store::Store,
    thread: &str,
    id: &str,
    input: &Value,
) -> Result<Value> {
    let body = input["json"]
        .as_str()
        .filter(|s| s.len() <= 200000)
        .context("Invalid result")?;
    let value: Value = serde_json::from_str(body)?;
    let read = |db: &Connection| -> Result<(String, Value)> {
        let active: bool = db.query_row(
            "SELECT EXISTS(
            SELECT 1 FROM orchestration_v2_projection_runs r
            JOIN cadre_acp_active a USING(thread_id,run_id)
            WHERE r.thread_id=?1 AND r.run_id=?2 AND r.status IN ('starting','running'))",
            params![thread, id],
            |r| r.get(0),
        )?;
        ensure!(active, "Turn ended");
        target(db, thread, id)?.context("No outstanding result")
    };
    let (owed, record) = read(&*store.connection()?)?;
    let schema = &record["outputSchema"];
    let compiled = validator(schema)?;
    if let Err(error) = compiled.validate(&value) {
        return Err(InvalidOutput(error.instance_path().to_string()).into());
    }
    store.commit_thread(thread,None,|db,now|{
        let (current,mut record)=read(db)?;
        ensure!(current==owed,"Result target changed");
        ensure!(schema==&record["outputSchema"],"Schema changed");
        if let Some(old)=record.get("output"){
            ensure!(old.get("value")==Some(&value),"Output already submitted");
            return Ok(Vec::new())
        }
        record["output"]=json!({"value":value,"submittedAt":now});
        db.execute("UPDATE orchestration_v2_projection_runs SET payload_json=?3 WHERE thread_id=?1 AND run_id=?2",params![thread,owed,record.to_string()])?;
        Ok(vec![Event::new("run.updated",record,Some(&owed))])
    })?;
    Ok(json!({"runId":owed}))
}

#[derive(Debug)]
pub(super) struct InvalidOutput(String);
impl std::fmt::Display for InvalidOutput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Invalid output at JSON pointer {:?}", self.0)
    }
}
impl std::error::Error for InvalidOutput {}
