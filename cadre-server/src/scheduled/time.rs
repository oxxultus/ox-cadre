use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Datelike, Days, Local, NaiveTime, SecondsFormat, TimeZone, Utc};
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum Schedule {
    Once {
        run_at: String,
    },
    Interval {
        every_ms: i64,
    },
    FixedTime {
        time_of_day: String,
        weekdays: Option<Vec<u32>>,
    },
}

pub(crate) fn iso(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub(crate) fn next(
    value: &Value,
    now: DateTime<Utc>,
    previous: Option<i64>,
) -> Result<Option<DateTime<Utc>>> {
    let schedule: Schedule = serde_json::from_value(value.clone()).context("Invalid schedule")?;
    let next = match schedule {
        Schedule::Once { run_at } => {
            let at = if run_at
                .as_bytes()
                .get(16)
                .is_some_and(|b| matches!(b, b'Z' | b'+' | b'-'))
            {
                format!("{}:00{}", &run_at[..16], &run_at[16..])
            } else {
                run_at
            };
            let time = DateTime::parse_from_rfc3339(&at)?.to_utc();
            ensure!((0..10000).contains(&time.year()), "Invalid year");
            return Ok((time.timestamp_millis() > now.timestamp_millis()).then_some(time));
        }
        Schedule::Interval { every_ms } => {
            ensure!(every_ms >= 60_000, "Minimum interval is one minute");
            let from = now.timestamp_millis();
            // A late wakeup skips missed slots without shifting the original cadence.
            let delay = every_ms - (from - previous.unwrap_or(from).min(from)) % every_ms;
            from.checked_add(delay)
                .and_then(DateTime::from_timestamp_millis)
                .filter(|at| at.year() < 10000)
                .context("Interval out of range")?
        }
        Schedule::FixedTime {
            time_of_day,
            weekdays,
        } => {
            ensure!(
                value.get("weekdays").is_none_or(Value::is_array),
                "Invalid weekdays"
            );
            let weekdays = weekdays.unwrap_or_else(|| (0..7).collect());
            ensure!(
                !weekdays.is_empty() && weekdays.len() <= 7 && weekdays.iter().all(|d| *d <= 6),
                "Invalid weekdays"
            );
            let (h, m) = time_of_day.split_once(':').context("Invalid local time")?;
            ensure!(
                (1..=2).contains(&h.len())
                    && m.len() == 2
                    && h.bytes().chain(m.bytes()).all(|b| b.is_ascii_digit()),
                "Invalid local time"
            );
            let time =
                NaiveTime::from_hms_opt(h.parse()?, m.parse()?, 0).context("Invalid local time")?;
            let date = now.with_timezone(&Local).date_naive();
            // A repeated local time fires once. A nonexistent time skips that date.
            for days in 0..=14 {
                let date = date + Days::new(days);
                if weekdays.contains(&date.weekday().num_days_from_sunday())
                    && let Some(at) = Local.from_local_datetime(&date.and_time(time)).earliest()
                    && at > now
                {
                    return Ok(Some(at.to_utc()));
                }
            }
            bail!("No matching local time")
        }
    };
    Ok(Some(next))
}
