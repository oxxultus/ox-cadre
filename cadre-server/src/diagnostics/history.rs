use super::{
    INTERVAL_MS, none,
    sample::{Entry, Sampler},
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};

#[derive(Default)]
struct Stats {
    cpu: f64,
    max_cpu: f64,
    rss: u64,
    read: u64,
    written: u64,
    count: u64,
}
impl Stats {
    fn add(&mut self, cpu: f64, rss: u64, read: u64, written: u64) {
        self.cpu += cpu;
        self.max_cpu = self.max_cpu.max(cpu);
        self.rss = self.rss.max(rss);
        self.read += read;
        self.written += written;
        self.count += 1;
    }
}
struct Summary<'a> {
    entry: &'a Entry,
    first: DateTime<Utc>,
    last: DateTime<Utc>,
    cpu_ms: u64,
    stats: Stats,
}

impl Sampler {
    pub fn history(&self, input: &Value, legacy: bool) -> Value {
        let recent = self.recent.back().unwrap();
        let window = input["windowMs"]
            .as_i64()
            .unwrap_or_default()
            .clamp(1000, 3600000);
        let bucket = input["bucketMs"]
            .as_i64()
            .unwrap_or_default()
            .clamp(1000, window);
        let cutoff = recent.at.timestamp_millis() - window;
        let mut series = BTreeMap::new();
        let mut processes = HashMap::new();
        let mut retained = 0;
        let mut total_cpu_ms = 0;
        for sample in self
            .recent
            .iter()
            .filter(|s| s.at.timestamp_millis() >= cutoff)
        {
            retained += 1;
            let time = sample.at.timestamp_millis() / bucket * bucket;
            let (stats, max_count) = series.entry(time).or_insert_with(|| (Stats::default(), 0));
            *max_count = (*max_count).max(sample.entries.len());
            let (mut read, mut written) = (0, 0);
            for entry in &sample.entries {
                let item = processes.entry(entry.key()).or_insert_with(|| Summary {
                    entry,
                    first: sample.at,
                    last: sample.at,
                    cpu_ms: 0,
                    stats: Stats::default(),
                });
                let cpu_ms = entry.cpu_ms.saturating_sub(item.entry.cpu_ms);
                item.cpu_ms += cpu_ms;
                total_cpu_ms += cpu_ms;
                item.entry = entry;
                item.last = sample.at;
                item.stats.add(
                    entry.cpu,
                    entry.memory,
                    entry.read_delta,
                    entry.written_delta,
                );
                read += entry.read_delta;
                written += entry.written_delta;
            }
            stats.add(sample.cpu, sample.rss, read, written);
        }
        let buckets=series.into_iter().map(|(time,(s,n))|{
            json!({"startedAt":DateTime::from_timestamp_millis(time),"endedAt":DateTime::from_timestamp_millis(time+bucket),
                "avgCpuPercent":s.cpu/s.count as f64,"maxCpuPercent":s.max_cpu,"maxRssBytes":s.rss,
                "maxProcessCount":n,"ioReadBytes":s.read,"ioWriteBytes":s.written})
        }).collect::<Vec<_>>();
        let mut rows = processes.into_values().collect::<Vec<_>>();
        rows.sort_unstable_by_key(|r| std::cmp::Reverse((r.cpu_ms, r.stats.rss, r.entry.pid)));
        let top=rows.into_iter().take(100).map(|r|{
            let p=r.entry;
            let s=r.stats;
            let live=r.last==recent.at;
            let mut value=json!({"ppid":p.ppid,"depth":p.depth,"name":&*p.name,"command":&*p.name,
                "firstSeenAt":r.first,"lastSeenAt":r.last,"currentCpuPercent":if live{p.cpu}else{0.},
                "avgCpuPercent":s.cpu/s.count as f64,"maxCpuPercent":s.max_cpu,
                "currentRssBytes":if live {p.memory}else{0},"sampleCount":s.count});
            if legacy{
                value["processKey"]=json!(format!("{}:{}",p.pid,p.start));
                value["pid"]=json!(p.pid);
                value["isServerRoot"]=json!(p.depth==0);
                value["cpuSecondsApprox"]=json!(r.cpu_ms as f64/1000.);
                value["maxRssBytes"]=json!(s.rss);
            }else{
                value["identity"]=json!({"pid":p.pid,"startTimeMs":p.start});
                value["category"]=json!(p.category());
                value["cpuTimeMs"]=json!(r.cpu_ms);
                value["peakRssBytes"]=json!(s.rss);
                value["ioReadBytes"]=json!(s.read);
                value["ioWriteBytes"]=json!(s.written);
                value["ioSemantics"]=json!("storage");
            }
            value
        }).collect::<Vec<_>>();
        let mut result = json!({"readAt":recent.at,"windowMs":window,"bucketMs":bucket,"sampleIntervalMs":INTERVAL_MS,
            "retainedSampleCount":retained,"buckets":buckets,"topProcesses":top});
        if legacy {
            result["totalCpuSecondsApprox"] = json!(total_cpu_ms as f64 / 1000.);
            result["error"] = none();
        } else {
            result["health"] = recent.health.clone();
            result["incremental"] = json!(false);
        }
        result
    }
}
