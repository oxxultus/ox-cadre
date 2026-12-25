use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::BufReader,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const SOURCE: &str =
    "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json";
const MAX_BYTES: usize = 16 * 1024 * 1024;
const FILE: &str = "usage-model-rates.json";

pub(super) struct Cache {
    book: Mutex<Arc<Book>>,
    attempt: tokio::sync::Mutex<Option<Instant>>,
}

#[derive(Default)]
pub(super) struct Book {
    fetched: Option<DateTime<Utc>>,
    fresh: bool,
    prices: BTreeMap<String, Arc<Rates>>,
}

#[derive(Clone, Copy)]
struct Rate {
    input: f64,
    output: f64,
    cached: f64,
}
pub(super) struct Rates {
    standard: Rate,
    tiers: BTreeMap<u64, Rate>,
}

impl Rate {
    fn parse(row: &Value, suffix: &str, base: Option<Self>) -> Option<Self> {
        let price = |field: &str| {
            row[format!("{field}{suffix}")]
                .as_f64()
                .filter(|v| (0.0..=1_000_000.).contains(v))
        };
        let input = price("input_cost_per_token")?;
        let output = price("output_cost_per_token").or_else(|| base.map(|v| v.output))?;
        let cached = price("cache_read_input_token_cost")
            .or_else(|| {
                base.filter(|v| v.input > 0.)
                    .map(|v| input * (v.cached / v.input))
            })
            .unwrap_or(input);
        (cached.is_finite() && cached <= 1_000_000.).then_some(Self {
            input,
            output,
            cached,
        })
    }
}

impl Book {
    fn parse(rows: &Value, fetched: DateTime<Utc>, fresh: bool) -> Result<Self> {
        let mut prices = BTreeMap::new();
        let mut aliases = Vec::new();
        for (name, row) in rows.as_object().context("Invalid price table")? {
            let key = name.trim().to_ascii_lowercase();
            if key.is_empty() {
                continue;
            }
            let Some(standard) = Rate::parse(row, "", None) else {
                if let Some(alias) = row["alias_of"].as_str() {
                    aliases.push((key, alias.trim().to_ascii_lowercase()))
                }
                continue;
            };
            let mut tiers = BTreeMap::new();
            for field in row.as_object().unwrap().keys() {
                if let Some(suffix) = field.strip_prefix("input_cost_per_token")
                    && let Some(number) = suffix
                        .strip_prefix("_above_")
                        .and_then(|s| s.strip_suffix("k_tokens"))
                    && let Ok(n) = number.parse::<u32>()
                    && let Some(rate) = Rate::parse(row, suffix, Some(standard))
                {
                    tiers.insert(u64::from(n) * 1000, rate);
                }
            }
            prices.insert(key, Arc::new(Rates { standard, tiers }));
        }
        for _ in 0..8 {
            let before = prices.len();
            aliases.retain(|(name, target)| {
                let Some(rate) = prices.get(target).cloned() else {
                    return true;
                };
                prices.insert(name.clone(), rate);
                false
            });
            if prices.len() == before {
                break;
            }
        }
        ensure!(!prices.is_empty(), "No model prices");
        Ok(Self {
            prices,
            fetched: Some(fetched),
            fresh,
        })
    }

    pub(super) fn lookup(&self, model: &str) -> Option<&Rates> {
        let key = model.split('[').next()?.trim().to_ascii_lowercase();
        if matches!(
            key.as_str(),
            "synthetic" | "<synthetic>" | "opus" | "sonnet" | "haiku" | "fable"
        ) {
            return None;
        }
        self.prices
            .get(&key)
            .or_else(|| self.prices.get(&format!("openai/{key}")))
            .map(AsRef::as_ref)
    }

    pub(super) fn status(&self) -> Value {
        json!({"status":if self.fresh{"fresh"}else if self.fetched.is_some(){"cached"}else{"unavailable"},
            "source":SOURCE,"fetchedAt":self.fetched,"knownModels":self.prices.len()})
    }

    fn read(home: &Path) -> Result<Self> {
        let file = crate::files::open_asset(home, Path::new(FILE))?;
        let meta = file.metadata()?;
        ensure!(
            meta.is_file() && meta.len() <= MAX_BYTES as u64 + 1024,
            "Invalid prices"
        );
        let value: Value = serde_json::from_reader(BufReader::new(file))?;
        Self::parse(
            &value["models"],
            serde_json::from_value(value["fetchedAt"].clone())?,
            false,
        )
    }
}

impl Cache {
    pub fn open(home: &Path) -> Self {
        Self {
            book: Mutex::new(Arc::new(Book::read(home).unwrap_or_default())),
            attempt: Default::default(),
        }
    }
    pub fn current(&self) -> Arc<Book> {
        self.book.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    async fn download(&self, home: &Path) -> Result<Book> {
        let rows = crate::net::json(crate::net::client()?.get(SOURCE), MAX_BYTES).await?;
        let home = home.to_owned();
        tokio::task::spawn_blocking(move || {
            let fetched = Utc::now();
            let book = Book::parse(&rows, fetched, true)?;
            let mut file = tempfile::NamedTempFile::new_in(&home)?;
            use std::io::Write;
            let mut writer = std::io::BufWriter::new(&mut file);
            serde_json::to_writer(&mut writer, &json!({"fetchedAt":fetched,"models":rows}))?;
            writer.flush()?;
            drop(writer);
            file.as_file().sync_all()?;
            file.persist(home.join(FILE))?;
            Ok(book)
        })
        .await?
    }
    pub async fn refresh(&self, home: &Path) -> Value {
        let mut attempt = self.attempt.lock().await;
        if attempt.is_none_or(|last| last.elapsed() >= Duration::from_secs(30)) {
            let result = self.download(home).await;
            *attempt = Some(Instant::now());
            let mut book = self.book.lock().unwrap_or_else(|e| e.into_inner());
            match result {
                Ok(table) => *book = Arc::new(table),
                Err(_) => {
                    if !book.prices.is_empty() {
                        *book = Arc::new(Book {
                            prices: book.prices.clone(),
                            fresh: false,
                            fetched: book.fetched,
                        });
                    }
                }
            }
        }
        self.current().status()
    }
}

#[derive(Default)]
pub(super) struct Cost {
    priced: bool,
    input: f64,
    output: f64,
    cached: f64,
    saved: f64,
}
impl Cost {
    pub fn record(&mut self, rates: Option<&Rates>, input: u64, cached: u64, output: u64) {
        let Some(rates) = rates else { return };
        // The threshold applies to the entire prompt, including cached input. Reasoning is in output.
        let rate = rates
            .tiers
            .range(..input)
            .next_back()
            .map(|(_, rate)| rate)
            .unwrap_or(&rates.standard);
        self.priced = true;
        self.input += (input - cached) as f64 * rate.input;
        self.cached += cached as f64 * rate.cached;
        self.saved += cached as f64 * (rate.input - rate.cached);
        self.output += output as f64 * rate.output;
    }
    pub fn apply(&self, item: &mut Value) {
        if self.priced {
            item["categoryCostUsd"] = json!({"input":self.input,"cacheRead":self.cached,"cacheWrite":0,"output":self.output});
            item["costUsd"] = json!(self.input + self.output + self.cached);
            item["cacheSavingsUsd"] = json!(self.saved);
            item["costSource"] = json!("modelPriced");
            item["unpricedRecords"] = json!(0);
            item["unpricedTokens"] = json!(0);
        }
    }
}
