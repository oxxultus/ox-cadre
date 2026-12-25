//! Keep timing and operation names in memory. Discard span attributes, messages and stacks.
use super::none;
use crate::{App, auth};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use uuid::Uuid;
const SLOW_MS: f64 = 500.;
struct Span {
    name: String,
    trace: String,
    id: String,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    ms: f64,
    failed: bool,
    interrupted: bool,
}
fn nanos(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_str()?.parse().ok())
}
fn safe_id(v: &Value, len: usize) -> Option<String> {
    v.as_str()
        .filter(|s| s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_owned)
}
impl Span {
    fn parse(v: &Value) -> Option<Self> {
        let start = nanos(&v["startTimeUnixNano"])?;
        let end = nanos(&v["endTimeUnixNano"])?;
        let ms = end.checked_sub(start)? as f64 / 1_000_000.;
        if ms < 0. || start < 0 {
            return None;
        }
        let name = v["name"].as_str()?.trim();
        if name.is_empty() || name.len() > 256 {
            return None;
        }
        let failed = v["status"]["code"] == 2 || v["status"]["code"] == "STATUS_CODE_ERROR";
        Some(Self {
            name: name.to_owned(),
            trace: safe_id(&v["traceId"], 32)?,
            id: safe_id(&v["spanId"], 16)?,
            ms,
            start: DateTime::from_timestamp_nanos(start),
            end: DateTime::from_timestamp_nanos(end),
            failed,
            interrupted: failed
                && v["status"]["message"]
                    .as_str()
                    .is_some_and(|s| s.starts_with("Interrupt")),
        })
    }
    fn occurrence(&self) -> Value {
        json!({"name":self.name,"endedAt":self.end,"durationMs":self.ms,"traceId":self.trace,"spanId":self.id})
    }
}
#[derive(Default)]
pub(super) struct Traces {
    spans: VecDeque<Span>,
    invalid: u64,
}

impl Traces {
    fn push(&mut self, span: Span) {
        if self.spans.len() >= 4096 {
            self.spans.pop_front();
        }
        self.spans.push_back(span);
    }
    pub fn report(&mut self, input: &Value) -> bool {
        let Some(tag) = input["errorTag"].as_str().filter(|s| {
            !s.is_empty()
                && s.len() <= 64
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'$'))
        }) else {
            return false;
        };
        let now = Utc::now();
        let trace = Uuid::new_v4().simple().to_string();
        self.push(Span {
            name: format!("client.error.{tag}"),
            id: trace[..16].to_string(),
            trace,
            start: now,
            end: now,
            ms: 0.,
            failed: true,
            interrupted: false,
        });
        true
    }
    pub fn summary(&self) -> Value {
        let mut counts = HashMap::new();
        let mut failures = HashMap::new();
        let mut latest = Vec::new();
        let mut slow = vec![];
        let (mut failed, mut interrupted) = (0, 0);
        for span in self.spans.iter().rev() {
            let entry = counts.entry(&span.name).or_insert((0, 0, 0., 0.0_f64));
            entry.0 += 1;
            entry.1 += i32::from(span.failed);
            entry.2 += span.ms;
            entry.3 = entry.3.max(span.ms);
            if span.ms >= SLOW_MS {
                slow.push(span);
            }
            if span.interrupted {
                interrupted += 1;
            }
            if span.failed {
                failed += 1;
                let reason = if span.interrupted {
                    "Interrupted"
                } else {
                    "Operation failed"
                };
                failures.entry((&span.name, reason)).or_insert((0, span)).0 += 1;
                if latest.len() < 20 {
                    let mut value = span.occurrence();
                    value["cause"] = json!(reason);
                    latest.push(value);
                }
            }
        }
        let mut top = counts.into_iter().collect::<Vec<_>>();
        top.sort_unstable_by_key(|(name, (count, _, _, _))| (std::cmp::Reverse(*count), *name));
        let top=top.into_iter().take(20).map(|(name,(count,failure,total,max))|{
            json!({"name":name,"count":count,"failureCount":failure,"totalDurationMs":total,"averageDurationMs":total/count as f64,"maxDurationMs":max})
        }).collect::<Vec<_>>();
        let mut common = failures.into_iter().collect::<Vec<_>>();
        common.sort_unstable_by_key(|(key, (count, _))| (std::cmp::Reverse(*count), *key));
        let common=common.into_iter().take(20).map(|((name,cause),(count,span))|{
            json!({"name":name,"cause":cause,"count":count,"lastSeenAt":span.end,"traceId":span.trace,"spanId":span.id})
        }).collect::<Vec<_>>();
        let slow_count = slow.len();
        slow.sort_unstable_by(|a, b| b.ms.total_cmp(&a.ms));
        let slow = slow
            .into_iter()
            .take(20)
            .map(Span::occurrence)
            .collect::<Vec<_>>();
        let date =
            |d: Option<DateTime<Utc>>| d.map_or_else(none, |v| json!({"_tag":"Some","value":v}));
        json!({"traceFilePath":"memory://cadre/client-traces","scannedFilePaths":[],"readAt":Utc::now(),
            "recordCount":self.spans.len(),"parseErrorCount":self.invalid,
            "firstSpanAt":date(self.spans.iter().map(|s|s.start).min()),"lastSpanAt":date(self.spans.iter().map(|s|s.end).max()),
            "failureCount":failed,"interruptionCount":interrupted,
            "slowSpanThresholdMs":SLOW_MS as u64,"slowSpanCount":slow_count,"logLevelCounts":{},
            "topSpansByCount":top,"slowestSpans":slow,"commonFailures":common,"latestFailures":latest,
            "latestWarningAndErrorLogs":[],"partialFailure":none(),"error":none()})
    }
}

pub async fn upload(
    State(app): State<App>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if !app.auth.is_authenticated(&headers) {
        return auth::invalid();
    }
    if !app.auth.can_operate(&headers) {
        return (StatusCode::FORBIDDEN,Json(json!({"_tag":"EnvironmentScopeRequiredError","code":"insufficient_scope","requiredScope":"orchestration:operate","traceId":Uuid::new_v4()}))).into_response();
    }
    let Ok(_permit) = app.readers.clone().try_acquire_owned() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    tokio::task::spawn_blocking(move || {
        let _permit = _permit;
        let Ok(data) = serde_json::from_slice::<Value>(&body) else {
            return StatusCode::BAD_REQUEST;
        };
        let Some(resources) = data["resourceSpans"].as_array() else {
            return StatusCode::BAD_REQUEST;
        };
        let mut parsed = Vec::new();
        let mut invalid = 0;
        for span in resources
            .iter()
            .filter_map(|r| r["scopeSpans"].as_array())
            .flatten()
            .filter_map(|s| s["spans"].as_array())
            .flatten()
            .take(4096)
        {
            match Span::parse(span) {
                Some(item) => parsed.push(item),
                None => invalid += 1,
            }
        }
        let mut state = app
            .diagnostics
            .traces
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        state.invalid += invalid;
        for span in parsed {
            state.push(span);
        }
        StatusCode::NO_CONTENT
    })
    .await
    .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
    .into_response()
}
