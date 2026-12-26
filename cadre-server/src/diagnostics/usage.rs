//! Codex turns observed by this server. Price each request before aggregating by model.
use crate::{App, turn::Job};
use anyhow::{Context, Result, ensure};
use cadre_provider_core::Usage;
use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};
use jiff::{Timestamp, tz::TimeZone};
use rusqlite::params;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
    sync::Arc,
    time::Instant,
};

pub(crate) async fn record(app: &App, job: &Arc<Job>, usage: Usage) {
    let app = app.clone();
    let job = job.clone();
    let at = Utc::now().timestamp_millis();
    let result = tokio::task::spawn_blocking(move || -> Result<()> {
        app.store.commit_thread(&job.thread, None, |db, now| {
            let inserted = db.execute(
                "INSERT INTO cadre_codex_usage(thread_id,run_id,total,at_ms,model,input,cached,output,reasoning)
                 SELECT thread_id,run_id,?3,?4,?5,?6,?7,?8,?9 FROM cadre_acp_active
                 WHERE thread_id=?1 AND run_id=?2 ON CONFLICT(run_id,total) DO NOTHING",
                params![job.thread, job.run, usage.total, at, usage.model, usage.input,
                    usage.cached, usage.output, usage.reasoning],
            )?;
            if inserted == 0 {
                return Ok(vec![]);
            }
            crate::turn::attempt::usage(db, &job, now, &usage)
        })?;
        Ok(())
    }).await;
    if !matches!(result, Ok(Ok(()))) {
        eprintln!("Could not record Codex token usage.")
    }
}

pub(crate) async fn record_generation(app: &App, id: &str, usage: Usage) {
    record_background(app, id, id, usage).await;
}

pub(crate) async fn record_background(app: &App, thread: &str, id: &str, usage: Usage) {
    let app = app.clone();
    let id = id.to_owned();
    let thread = thread.to_owned();
    let at = Utc::now().timestamp_millis();
    let result=tokio::task::spawn_blocking(move||->Result<()>{
        app.store.connection()?.execute(
            "INSERT INTO cadre_codex_usage(thread_id,run_id,total,at_ms,model,input,cached,output,reasoning)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9) ON CONFLICT(run_id,total) DO NOTHING",
            params![thread,id,usage.total,at,usage.model,usage.input,usage.cached,usage.output,usage.reasoning])?;
        Ok(())
    }).await;
    if !matches!(result, Ok(Ok(()))) {
        eprintln!("Could not record background token usage.")
    }
}

const HOUR: i64 = 3_600_000;
struct Window {
    zone: TimeZone,
    first: NaiveDate,
    last: NaiveDate,
    start: i64,
    end: i64,
    hourly: bool,
}

impl Window {
    fn parse(input: &Value) -> Result<Self> {
        let date = |k: &str| -> Result<NaiveDate> {
            let s = input[k].as_str().context("Missing date")?;
            ensure!(s.len() == 10, "Expected ISO day");
            Ok(s.parse()?)
        };
        let first = date("sinceDay")?;
        let last = date("untilDay")?;
        ensure!(first <= last, "Inverted days");
        let zone = TimeZone::get(input["timeZone"].as_str().context("Missing zone")?)?;
        let hourly = input["resolution"] == "hour";
        let (start, end) = if hourly {
            let millis = |k: &str| -> Result<i64> {
                Ok(
                    DateTime::parse_from_rfc3339(input[k].as_str().context("Invalid time")?)?
                        .timestamp_millis(),
                )
            };
            let start = millis("sinceTime")?;
            let end = millis("untilTime")?;
            ensure!(
                (1..=24 * HOUR).contains(&(end - start)),
                "Invalid hour interval"
            );
            (start, end)
        } else {
            ensure!(
                input.get("resolution").is_none() || input["resolution"] == "day",
                "Invalid resolution"
            );
            // Coarsely bound the index scan, then check the actual local day across DST changes.
            let midnight = |d: NaiveDate| {
                d.and_time(chrono::NaiveTime::MIN)
                    .and_utc()
                    .timestamp_millis()
            };
            (midnight(first) - 24 * HOUR, midnight(last) + 48 * HOUR)
        };
        Ok(Self {
            zone,
            first,
            last,
            start,
            end,
            hourly,
        })
    }
}

#[derive(Default)]
struct Bucket {
    sessions: HashSet<String>,
    input: u64,
    cached: u64,
    output: u64,
    reasoning: u64,
    records: u64,
    costs: super::rates::Cost,
}

fn selected(filter: &Value, model: &str) -> bool {
    let matches = |entries: &Vec<Value>| {
        entries.iter().any(|item| {
            item["model"] == model
                && (item.get("provider").is_none() || item["provider"] == "codex")
        })
    };
    filter["include"].as_array().is_none_or(matches)
        && !filter["exclude"].as_array().is_some_and(matches)
}

fn aggregate(app: &App, input: &Value, window: Window, home: &Path) -> Result<Value> {
    let started = Instant::now();
    let rates = app.diagnostics.rates.current();
    let mut sessions = HashSet::new();
    let mut buckets = BTreeMap::<(String, String, String), Bucket>::new();
    {
        let db = app.store.connection()?;
        let mut statement = db.prepare(
            "SELECT at_ms,thread_id,model,input,cached,output,reasoning FROM cadre_codex_usage
            WHERE at_ms>=?1 AND at_ms<?2 ORDER BY at_ms",
        )?;
        let mut rows = statement.query([window.start, window.end])?;
        while let Some(row) = rows.next()? {
            let at: i64 = row.get(0)?;
            let model: String = row.get(2)?;
            if !selected(&input["modelFilter"], &model) {
                continue;
            }
            let day = Timestamp::from_millisecond(at)?
                .to_zoned(window.zone.clone())
                .date()
                .to_string();
            let hour = if window.hourly {
                let start = window.start + (at - window.start) / HOUR * HOUR;
                DateTime::from_timestamp_millis(start)
                    .context("Invalid time")?
                    .to_rfc3339_opts(SecondsFormat::Millis, true)
            } else {
                if !(window.first..=window.last).contains(&day.parse::<NaiveDate>()?) {
                    continue;
                }
                String::new()
            };
            let thread: String = row.get(1)?;
            sessions.insert(thread.clone());
            let rate = rates.lookup(&model);
            let bucket = buckets.entry((day, hour, model)).or_default();
            bucket.sessions.insert(thread);
            let (input, cached, output): (u64, u64, u64) = (row.get(3)?, row.get(4)?, row.get(5)?);
            ensure!(input >= cached, "Invalid cached input");
            bucket.costs.record(rate, input, cached, output);
            bucket.input += input;
            bucket.cached += cached;
            bucket.output += output;
            bucket.reasoning += row.get::<_, u64>(6)?;
            bucket.records += 1;
        }
    }
    let mut data = Vec::with_capacity(buckets.len());
    for ((day, hour, model), b) in buckets {
        let mut item = json!({"day":day,"provider":"codex","model":model,"sessions":b.sessions.len(),
            "totals":{"uncachedInputTokens":b.input-b.cached,"cachedInputTokens":b.cached,
                "cacheCreationTokens":0,"outputTokens":b.output,"reasoningTokens":b.reasoning},
            "costSource":"unpriced","costUsd":0,"cacheSavingsUsd":0,"records":b.records,
            "unpricedRecords":b.records,"unpricedTokens":b.input+b.output});
        b.costs.apply(&mut item);
        if window.hourly {
            item["hourStart"] = json!(hour)
        }
        data.push(item);
    }
    let revision = format!("{:x}", Sha256::digest(serde_json::to_vec(&data)?));
    let mut result = json!({"contractVersion":6,"revision":revision,
        "readAt":Utc::now().to_rfc3339_opts(SecondsFormat::Millis,true),"timeZone":input["timeZone"],
        "sinceDay":input["sinceDay"],"untilDay":input["untilDay"],"buckets":[],
        "sources":[{"fingerprint":{"provider":"codex","hostId":app.config["environment"]["environmentId"],
            "resolvedHomePath":home,"volumeId":""},"status":"partial","scannedFiles":0,"skippedFiles":0,"malformedRecords":0,
            "distinctSessions":sessions.len(),"message":"Only Codex requests observed by this Cadre server are counted."}],
        "pricing":rates.status(),
        "scanDurationMs":started.elapsed().as_millis()});
    if input["ifRevision"] == revision {
        result["notModified"] = json!(true)
    } else {
        result["buckets"] = Value::Array(data)
    }
    if let Some(filter) = input.get("modelFilter") {
        result["modelFilter"] = filter.clone()
    }
    Ok(result)
}

pub(super) fn summary(app: &App, input: &Value, home: &Path) -> Result<Value, Value> {
    let window=Window::parse(input).map_err(|_|json!({"_tag":"UsageReadError","reason":"invalidWindow","detail":"Expected a valid local day range or an hourly interval up to 24 hours."}))?;
    aggregate(app,input,window,home).map_err(|_|json!({"_tag":"UsageReadError","reason":"scanFailed","detail":"Could not read local Codex usage."}))
}
