//! Financial Modeling Prep: Treasury yields, the economy, sector performance
//! and price targets. The free plan allows 250 calls a day, so every answer is
//! saved in `news.db` and every call is counted there, across restarts and
//! copies of Rominals.

use super::net::{self, Shared};
use super::news_store::state_dir;
use crate::env::env_value;
use crate::forecast::Target;
use chrono::{DateTime, Datelike, Duration as ChronoDuration, NaiveDate, Utc, Weekday};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::Value;
use std::path::Path;
use std::sync::{LazyLock, Mutex};
use std::thread;
use std::time::Duration;

const BASE_URL: &str = "https://financialmodelingprep.com/stable";
/// Calls the free plan allows in a day.
pub const DAILY_CALLS: u32 = 250;
const HOUR: i64 = 60 * 60;
const DAY: i64 = 24 * HOUR;
/// How long to wait after a passing failure, and after "too many requests".
const RETRY_SECONDS: i64 = 10 * 60;
const LIMIT_PAUSE_SECONDS: i64 = HOUR;
/// How long a stock that the free plan leaves out is not asked for again.
const NOT_COVERED_SECONDS: i64 = 30 * DAY;
/// The `fmp_cache` row that pauses every request.
const EVERYTHING: &str = "*";
const NOT_COVERED: &str = "not in the free FMP plan";

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS fmp_calls (at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS fmp_cache (
    path TEXT PRIMARY KEY,
    body TEXT,                  -- the last good answer
    error TEXT,                 -- why the last call failed
    next_at INTEGER NOT NULL    -- not asked again before this
) WITHOUT ROWID;
";

/// What to do about one request.
#[derive(Debug, PartialEq)]
enum Plan {
    /// Already counted as a call.
    Fetch,
    Saved(Result<String, String>),
}

struct FmpStore {
    db: Connection,
}

impl FmpStore {
    fn open(path: &Path) -> rusqlite::Result<Self> {
        /// Switching a new file to WAL fails when two threads do it at once.
        static OPENING: Mutex<()> = Mutex::new(());
        let _one_at_a_time = OPENING.lock();
        let db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(10))?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.execute_batch(SCHEMA)?;
        Ok(Self { db })
    }

    fn open_default() -> rusqlite::Result<Self> {
        let dir = state_dir();
        // Opening the file reports the error if this fails.
        let _ = std::fs::create_dir_all(&dir);
        Self::open(&dir.join("news.db"))
    }

    /// Calls left, counting those of the last 24 hours. FMP's own count starts
    /// again at a set time, so this is never too high for calls made here.
    fn calls_left(&self, now: i64) -> rusqlite::Result<u32> {
        let used: u32 = self.db.query_row(
            "SELECT COUNT(*) FROM fmp_calls WHERE at > ?1",
            [now - DAY],
            |row| row.get(0),
        )?;
        Ok(DAILY_CALLS.saturating_sub(used))
    }

    /// The saved answer while it is fresh, or a call, counted before it is
    /// made so that two copies of Rominals can't both take the last one.
    fn plan(&mut self, path: &str, now: i64) -> rusqlite::Result<Plan> {
        let left = self.calls_left(now)?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        type Row = (Option<String>, Option<String>, i64);
        let saved: Option<Row> = tx
            .query_row(
                "SELECT body, error, next_at FROM fmp_cache WHERE path = ?1",
                [path],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let paused: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM fmp_cache WHERE path = ?1 AND next_at > ?2)",
            params![EVERYTHING, now],
            |row| row.get(0),
        )?;
        let fresh = saved.as_ref().is_some_and(|(_, _, next_at)| *next_at > now);
        if fresh || paused || left == 0 {
            let (body, error, _) = saved.unwrap_or_default();
            return Ok(Plan::Saved(body.ok_or_else(|| match error {
                Some(error) if fresh => error,
                _ => "today's FMP calls are used up".to_string(),
            })));
        }
        tx.execute("DELETE FROM fmp_calls WHERE at <= ?1", [now - DAY])?;
        tx.execute("INSERT INTO fmp_calls (at) VALUES (?1)", [now])?;
        tx.commit()?;
        Ok(Plan::Fetch)
    }

    fn save(&self, path: &str, body: &str, next_at: i64) -> rusqlite::Result<()> {
        self.db.execute(
            "INSERT INTO fmp_cache (path, body, error, next_at) VALUES (?1, ?2, NULL, ?3)
             ON CONFLICT (path) DO UPDATE SET body = ?2, error = NULL, next_at = ?3",
            params![path, body, next_at],
        )?;
        Ok(())
    }

    /// Keeps the last good answer, and returns it.
    fn fail(&self, path: &str, error: &str, next_at: i64) -> rusqlite::Result<Option<String>> {
        self.db.query_row(
            "INSERT INTO fmp_cache (path, error, next_at) VALUES (?1, ?2, ?3)
             ON CONFLICT (path) DO UPDATE SET error = ?2, next_at = ?3
             RETURNING body",
            params![path, error, next_at],
            |row| row.get(0),
        )
    }
}

fn api_key() -> Option<String> {
    env_value("ROMINALS_FMP_API_KEY").or_else(|| env_value("FMP_API_KEY"))
}

pub fn enabled() -> bool {
    api_key().is_some()
}

/// Calls left today, or `None` without a key.
pub fn calls_left() -> Option<u32> {
    api_key()?;
    FmpStore::open_default()
        .and_then(|store| store.calls_left(Utc::now().timestamp()))
        .ok()
}

/// Rows from an endpoint, asked for at most once every `keep` seconds.
fn rows(path: &str, keep: i64) -> Result<Vec<Value>, String> {
    let key = api_key().ok_or("set ROMINALS_FMP_API_KEY")?;
    // Without the store calls can't be counted, so none are made.
    let store = |err: rusqlite::Error| format!("FMP call counter: {err}");
    let mut db = FmpStore::open_default().map_err(store)?;
    let now = Utc::now().timestamp();
    let body = match db.plan(path, now).map_err(store)? {
        Plan::Saved(saved) => saved?,
        Plan::Fetch => match request(path, &key) {
            Ok(body) => {
                db.save(path, &body, now + keep).map_err(store)?;
                body
            }
            Err((status, error)) => {
                let wait = match status {
                    402 | 403 => NOT_COVERED_SECONDS,
                    _ => RETRY_SECONDS,
                };
                if status == 429 {
                    db.fail(EVERYTHING, &error, now + LIMIT_PAUSE_SECONDS)
                        .map_err(store)?;
                }
                db.fail(path, &error, now + wait)
                    .map_err(store)?
                    .ok_or(error)?
            }
        },
    };
    serde_json::from_str(&body).map_err(|err| format!("unexpected FMP answer: {err}"))
}

/// Rows for a caller with its own schedule and storage. Counted like any other
/// call, but never answered from the saved ones.
pub fn fetch_uncached(path: &str) -> Result<Vec<Value>, String> {
    let key = api_key().ok_or("set ROMINALS_FMP_API_KEY")?;
    let store = |err: rusqlite::Error| format!("FMP call counter: {err}");
    let mut db = FmpStore::open_default().map_err(store)?;
    let now = Utc::now().timestamp();
    if db.plan(path, now).map_err(store)? != Plan::Fetch {
        return Err("today's FMP calls are used up".to_string());
    }
    let body = match request(path, &key) {
        Ok(body) => body,
        Err((status, error)) => {
            if status == 429 {
                db.fail(EVERYTHING, &error, now + LIMIT_PAUSE_SECONDS)
                    .map_err(store)?;
            }
            return Err(error);
        }
    };
    serde_json::from_str(&body).map_err(|err| format!("unexpected FMP answer: {err}"))
}

/// The key goes in a header, so that it can't end up in an error message.
fn request(path: &str, key: &str) -> Result<String, (u16, String)> {
    let failed = |err: reqwest::Error| (0, format!("FMP request failed: {err}"));
    let response = net::http()
        .get(format!("{BASE_URL}/{path}"))
        .timeout(Duration::from_secs(10))
        .header("apikey", key)
        .send()
        .map_err(failed)?;
    let status = response.status().as_u16();
    match status {
        200 => {
            let body = response.text().map_err(failed)?;
            // Some errors come as an object with status 200.
            match serde_json::from_str::<Vec<Value>>(&body) {
                Ok(_) => Ok(body),
                Err(_) => Err((0, "unexpected FMP answer".to_string())),
            }
        }
        401 => Err((status, "FMP did not accept the API key".to_string())),
        402 | 403 => Err((status, NOT_COVERED.to_string())),
        429 => Err((status, "FMP says today's calls are used up".to_string())),
        _ => Err((status, format!("FMP answered HTTP {status}"))),
    }
}

/// The analysts' price targets. One call per stock and day.
pub fn price_target(symbol: &str) -> Result<Target, String> {
    let mut query = reqwest::Url::parse(BASE_URL).map_err(|err| err.to_string())?;
    query.query_pairs_mut().append_pair("symbol", symbol);
    let path = format!(
        "price-target-consensus?{}",
        query.query().unwrap_or_default()
    );
    target(&rows(&path, DAY)?).ok_or_else(|| "none published".to_string())
}

fn target(rows: &[Value]) -> Option<Target> {
    let row = rows.first()?;
    let value = |key: &str| row[key].as_f64();
    Some(Target {
        average: value("targetConsensus")?,
        median: value("targetMedian")?,
        low: value("targetLow")?,
        high: value("targetHigh")?,
        firms: None,
    })
}

pub fn target_text(target: &Target) -> String {
    let firms = target
        .firms_text()
        .map_or(String::new(), |firms| format!(" ({firms}; no consensus)"));
    format!(
        "{:.2} on average, {:.2} median, from {:.2} to {:.2}{firms}",
        target.average, target.median, target.low, target.high
    )
}

/// Treasury yields, the economy and sectors, as text for the panel and the
/// model. About a dozen calls a day at most, whatever number of stocks is
/// loaded.
pub fn market_backdrop() -> Result<String, String> {
    static BACKDROP: LazyLock<Shared<String>> =
        LazyLock::new(|| Shared::new(Duration::from_secs(5 * 60)));
    BACKDROP.get("", ask_market_backdrop)
}

fn ask_market_backdrop() -> Result<String, String> {
    let indicator = |(label, name, unit): (&str, &str, &str)| {
        rows(&format!("economic-indicators?name={name}"), DAY)
            .map(|rows| indicator_text(label, unit, &rows).unwrap_or(format!("{label}: no data")))
    };
    let (treasury, economy, sectors) = thread::scope(|scope| {
        let economy = [
            ("Consumer prices (CPI index)", "CPI", ""),
            ("Fed funds rate", "federalFunds", "%"),
            ("Unemployment", "unemploymentRate", "%"),
        ]
        .map(|series| scope.spawn(move || indicator(series)));
        let sectors = scope.spawn(|| sector_rows(Utc::now()));
        let treasury = rows("treasury-rates", 6 * HOUR)
            .and_then(|rows| treasury_text(&rows).ok_or_else(|| "no yields".to_string()));
        let panicked = |_| Err("the FMP fetch panicked".to_string());
        (
            treasury,
            economy.map(|call| call.join().unwrap_or_else(panicked)),
            sectors
                .join()
                .unwrap_or_else(|_| Err("the FMP fetch panicked".to_string())),
        )
    });

    if let (Err(error), Err(_), true) = (&treasury, &sectors, economy.iter().all(Result::is_err)) {
        return Err(error.clone());
    }
    let mut lines = Vec::new();
    match treasury {
        Ok(text) => lines.push(text),
        Err(error) => lines.push(format!("TREASURY YIELDS: unavailable, {error}")),
    }
    lines.push("\nECONOMY, LATEST MONTH:".to_string());
    lines.extend(economy.map(|line| line.unwrap_or_else(|error| format!("Unavailable, {error}"))));
    lines.push(String::new());
    lines.push(match sectors {
        Ok((date, rows)) => sector_text(date, &rows),
        Err(error) => format!("SECTORS: unavailable, {error}"),
    });
    Ok(lines.join("\n"))
}

fn treasury_text(rows: &[Value]) -> Option<String> {
    let latest = rows.first()?;
    let month_ago = NaiveDate::parse_from_str(latest["date"].as_str()?, "%Y-%m-%d").ok()?
        - ChronoDuration::days(30);
    let month_ago = month_ago.to_string();
    let earlier = rows.iter().find(|row| {
        row["date"]
            .as_str()
            .is_some_and(|date| date <= &month_ago[..])
    });
    let mut lines = vec![format!(
        "TREASURY YIELDS, {}:",
        latest["date"].as_str().unwrap_or_default()
    )];
    for (label, key) in [
        ("3-month", "month3"),
        ("2-year", "year2"),
        ("10-year", "year10"),
        ("30-year", "year30"),
    ] {
        let Some(now) = latest[key].as_f64() else {
            continue;
        };
        let change = |row: Option<&Value>, period: &str| {
            row.and_then(|row| row[key].as_f64())
                .map(|then| format!(", {:+.2} points in {period}", now - then))
                .unwrap_or_default()
        };
        lines.push(format!(
            "{label}: {now:.2}%{}{}",
            change(rows.get(1), "a day"),
            change(earlier, "30 days")
        ));
    }
    if let (Some(two), Some(ten)) = (latest["year2"].as_f64(), latest["year10"].as_f64()) {
        lines.push(format!(
            "10-year minus 2-year: {:+.2} points{}",
            ten - two,
            if ten < two { " (inverted)" } else { "" }
        ));
    }
    Some(lines.join("\n"))
}

fn indicator_text(label: &str, unit: &str, rows: &[Value]) -> Option<String> {
    let latest = rows.first()?;
    let month = |row: &Value| -> Option<String> {
        let date = NaiveDate::parse_from_str(row["date"].as_str()?, "%Y-%m-%d").ok()?;
        Some(date.format("%b %Y").to_string())
    };
    let before = rows
        .get(1)
        .and_then(|row| {
            Some(format!(
                ", {}{unit} in {}",
                row["value"].as_f64()?,
                month(row)?
            ))
        })
        .unwrap_or_default();
    Some(format!(
        "{label}: {}{unit} in {}{before}",
        latest["value"].as_f64()?,
        month(latest)?
    ))
}

/// The newest trading day with figures, going back over holidays.
fn sector_rows(now: DateTime<Utc>) -> Result<(NaiveDate, Vec<Value>), String> {
    let mut day = last_session(now);
    for _ in 0..3 {
        let path = format!("sector-performance-snapshot?date={day}");
        let rows = rows(&path, 12 * HOUR)?;
        if !rows.is_empty() {
            return Ok((day, rows));
        }
        day = weekday_on_or_before(day - ChronoDuration::days(1));
    }
    Err("no recent figures".to_string())
}

/// The last weekday whose US trading was over by `now`, at 22:00 UTC.
fn last_session(now: DateTime<Utc>) -> NaiveDate {
    weekday_on_or_before((now - ChronoDuration::hours(22)).date_naive())
}

fn weekday_on_or_before(mut day: NaiveDate) -> NaiveDate {
    while matches!(day.weekday(), Weekday::Sat | Weekday::Sun) {
        day -= ChronoDuration::days(1);
    }
    day
}

fn sector_text(date: NaiveDate, rows: &[Value]) -> String {
    let mut sectors: Vec<(&str, f64)> = rows
        .iter()
        .filter_map(|row| Some((row["sector"].as_str()?, row["averageChange"].as_f64()?)))
        .collect();
    sectors.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut lines = vec![format!("SECTORS, AVERAGE NASDAQ STOCK ON {date}:")];
    lines.extend(
        sectors
            .iter()
            .map(|(name, change)| format!("{name}: {change:+.2}%")),
    );
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn store() -> FmpStore {
        FmpStore::open(Path::new(":memory:")).unwrap()
    }

    #[test]
    fn answers_are_reused_until_they_are_old() {
        let mut db = store();
        assert_eq!(db.plan("a", 1_000).unwrap(), Plan::Fetch);
        db.save("a", "[1]", 1_100).unwrap();
        let saved = Plan::Saved(Ok("[1]".to_string()));
        assert_eq!(db.plan("a", 1_099).unwrap(), saved);
        assert_eq!(db.calls_left(1_099).unwrap(), DAILY_CALLS - 1);
        assert_eq!(db.plan("a", 1_100).unwrap(), Plan::Fetch);
        assert_eq!(db.calls_left(1_100).unwrap(), DAILY_CALLS - 2);
    }

    #[test]
    fn no_call_is_made_past_the_limit_and_old_ones_expire() {
        let mut db = store();
        for call in 0..DAILY_CALLS {
            assert_eq!(db.plan(&format!("p{call}"), 1_000).unwrap(), Plan::Fetch);
        }
        db.save("p1", "[1]", 1_010).unwrap();
        assert_eq!(db.calls_left(2_000).unwrap(), 0);
        // An old answer is better than none.
        assert_eq!(
            db.plan("p1", 2_000).unwrap(),
            Plan::Saved(Ok("[1]".to_string()))
        );
        assert!(matches!(db.plan("new", 2_000), Ok(Plan::Saved(Err(_)))));
        assert_eq!(db.calls_left(1_000 + DAY).unwrap(), DAILY_CALLS);
        assert_eq!(db.plan("new", 1_000 + DAY).unwrap(), Plan::Fetch);
    }

    #[test]
    fn failures_keep_the_last_answer_and_wait() {
        let mut db = store();
        db.save("a", "[1]", 0).unwrap();
        let kept = db.fail("a", "HTTP 500", 100).unwrap();
        assert_eq!(kept.as_deref(), Some("[1]"));
        assert_eq!(db.fail("MU", NOT_COVERED, 100).unwrap(), None);
        assert_eq!(
            db.plan("MU", 50).unwrap(),
            Plan::Saved(Err(NOT_COVERED.to_string()))
        );
        db.fail(EVERYTHING, "limit", 500).unwrap();
        assert!(matches!(db.plan("other", 200), Ok(Plan::Saved(Err(_)))));
        assert_eq!(db.plan("other", 500).unwrap(), Plan::Fetch);
    }

    #[test]
    fn yields_show_changes_and_the_curve() {
        let row =
            |date: &str, two: f64, ten: f64| json!({"date": date, "year2": two, "year10": ten});
        let text = treasury_text(&[
            row("2026-12-24", 4.85, 5.04),
            row("2026-12-23", 4.86, 5.0),
            row("2026-11-24", 4.5, 4.54),
        ])
        .unwrap();
        assert!(text.starts_with("TREASURY YIELDS, 2026-12-24:"));
        assert!(text.contains("10-year: 5.04%, +0.04 points in a day, +0.50 points in 30 days"));
        assert!(text.contains("10-year minus 2-year: +0.19 points"));
        assert!(treasury_text(&[]).is_none());
    }

    #[test]
    fn economy_sectors_and_targets_read_well() {
        let rows = [
            json!({"date": "2026-11-01", "value": 4}),
            json!({"date": "2026-10-01", "value": 4.1}),
        ];
        assert_eq!(
            indicator_text("Unemployment", "%", &rows).unwrap(),
            "Unemployment: 4% in Nov 2026, 4.1% in Oct 2026"
        );
        let day = NaiveDate::from_ymd_opt(2026, 12, 24).unwrap();
        let text = sector_text(
            day,
            &[
                json!({"sector": "Energy", "averageChange": -1.0}),
                json!({"sector": "Technology", "averageChange": 0.149}),
            ],
        );
        assert!(text.ends_with("Technology: +0.15%\nEnergy: -1.00%"));
        let row = json!({"targetHigh": 350, "targetLow": 154, "targetConsensus": 234.34, "targetMedian": 222.5});
        assert_eq!(
            target_text(&target(&[row]).unwrap()),
            "234.34 on average, 222.50 median, from 154.00 to 350.00"
        );
        assert!(target(&[]).is_none());
    }

    #[test]
    fn sectors_use_the_last_finished_weekday() {
        let session = |time: &str| last_session(time.parse().unwrap()).to_string();
        assert_eq!(session("2026-12-24T21:00:00Z"), "2026-12-23");
        assert_eq!(session("2026-12-24T22:30:00Z"), "2026-12-24");
        assert_eq!(session("2026-12-27T12:00:00Z"), "2026-12-25");
    }
}
