//! API Ninjas: short interest, Congress trades, big holders, layoff notices
//! and the market-wide Radar tab. Its free plan allows 3,000 calls a month and
//! no storing of its data, so answers are only kept while they are on screen.
//! The calls themselves are counted in `news.db`, across restarts and copies.

use super::net;
use super::news_store::state_dir;
use crate::env::env_value;
use chrono::{DateTime, Datelike, NaiveDate, NaiveTime, Utc};
use rusqlite::{Connection, TransactionBehavior, params};
use serde_json::{Value, json};
use std::path::Path;
use std::thread;
use std::time::Duration;

const BASE_URL: &str = "https://api.api-ninjas.com";
/// The plan's calls in a month. Only counted here: past it the site refuses.
pub const MONTHLY_CALLS: u32 = 3_000;
/// The plan's calls in any hour. No call is made past it.
const HOURLY_CALLS: u32 = 100;
const HOUR: i64 = 60 * 60;
const NEEDS_KEY: &str = "set ROMINALS_NINJAS_API_KEY to see this";
const NOT_COVERED: &str = "Only US stocks and funds are covered.";

pub const SHORT_TITLE: &str = "Short Interest";
pub const CONGRESS_TITLE: &str = "Congress Trades";
pub const HOLDERS_TITLE: &str = "Big Holders";
pub const LAYOFFS_TITLE: &str = "Layoff Notices";
pub const PRICES_TITLE: &str = "Commodities & Rates";
pub const LISTINGS_TITLE: &str = "New Listings";
/// In the order `stock_panels` returns them.
pub const STOCK_TITLES: [&str; 3] = [CONGRESS_TITLE, HOLDERS_TITLE, LAYOFFS_TITLE];
/// In the order `radar_panels` returns them.
pub const RADAR_TITLES: [&str; 4] = [PRICES_TITLE, LISTINGS_TITLE, CONGRESS_TITLE, LAYOFFS_TITLE];

/// Text or JSON for each panel.
pub type Panels = [Result<String, String>; 4];

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS ninjas_calls (at INTEGER NOT NULL);";

/// Midnight UTC on the first of the month. The site doesn't say when its
/// month starts, so the calendar's is used.
fn month_start(now: i64) -> i64 {
    DateTime::from_timestamp(now, 0)
        .and_then(|time| time.date_naive().with_day(1))
        .map_or(0, |first| {
            first.and_time(NaiveTime::MIN).and_utc().timestamp()
        })
}

struct CallCounter {
    db: Connection,
}

impl CallCounter {
    fn open(path: &Path) -> rusqlite::Result<Self> {
        let db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(10))?;
        // The other stores switch the file to WAL. Doing it here too would fail
        // on a new file, as these calls start at the same moment.
        db.execute_batch(SCHEMA)?;
        Ok(Self { db })
    }

    fn open_default() -> rusqlite::Result<Self> {
        let dir = state_dir();
        // Opening the file reports the error if this fails.
        let _ = std::fs::create_dir_all(&dir);
        Self::open(&dir.join("news.db"))
    }

    /// Calls left this month.
    fn left(&self, now: i64) -> rusqlite::Result<u32> {
        let used: u32 = self.db.query_row(
            "SELECT COUNT(*) FROM ninjas_calls WHERE at >= ?1",
            [month_start(now)],
            |row| row.get(0),
        )?;
        Ok(MONTHLY_CALLS.saturating_sub(used))
    }

    /// Counts a call before it is made. False when the hour's are used up.
    fn take(&mut self, now: i64) -> rusqlite::Result<bool> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Early in a month the last hour reaches into the month before.
        tx.execute(
            "DELETE FROM ninjas_calls WHERE at < ?1",
            [month_start(now).min(now - HOUR)],
        )?;
        let taken = tx.execute(
            "INSERT INTO ninjas_calls (at)
             SELECT ?1 WHERE (SELECT COUNT(*) FROM ninjas_calls WHERE at > ?2) < ?3",
            params![now, now - HOUR, HOURLY_CALLS],
        )?;
        tx.commit()?;
        Ok(taken == 1)
    }
}

fn api_key() -> Option<String> {
    env_value("ROMINALS_NINJAS_API_KEY")
}

pub fn enabled() -> bool {
    api_key().is_some()
}

/// Calls left this month, or `None` without a key.
pub fn calls_left() -> Option<u32> {
    api_key()?;
    CallCounter::open_default()
        .and_then(|counter| counter.left(Utc::now().timestamp()))
        .ok()
}

/// The key goes in a header, so that it can't end up in an error message.
fn get(path: &str, query: &[(&str, &str)]) -> Result<Value, String> {
    let key = api_key().ok_or(NEEDS_KEY)?;
    let taken = CallCounter::open_default()
        .and_then(|mut counter| counter.take(Utc::now().timestamp()))
        // Calls that can't be counted aren't made.
        .map_err(|err| format!("API Ninjas call counter: {err}"))?;
    if !taken {
        return Err("this hour's 100 API Ninjas calls are used up".to_string());
    }
    let failed = |err: reqwest::Error| format!("API Ninjas request failed: {err}");
    let response = net::http()
        .get(format!("{BASE_URL}/{path}"))
        .timeout(Duration::from_secs(12))
        .query(query)
        .header("X-Api-Key", key)
        .send()
        .map_err(failed)?;
    let status = response.status().as_u16();
    let body = response.text().map_err(failed)?;
    answer(status, &body)
}

fn answer(status: u16, body: &str) -> Result<Value, String> {
    let data: Option<Value> = serde_json::from_str(body).ok();
    if status == 200 {
        return data.ok_or_else(|| "unexpected API Ninjas answer".to_string());
    }
    let reason = data
        .as_ref()
        .and_then(|data| data["error"].as_str().or_else(|| data["message"].as_str()))
        .map_or_else(|| format!("HTTP {status}"), str::to_string);
    Err(format!("API Ninjas: {reason}"))
}

/// Leaves out indexes, currencies, crypto and foreign listings, which would
/// only waste calls.
pub(super) fn is_us_symbol(symbol: &str) -> bool {
    let share_class = |suffix: &str| suffix.len() == 1;
    symbol
        .chars()
        .all(|letter| letter.is_ascii_alphanumeric() || matches!(letter, '.' | '-'))
        && !symbol.ends_with("-USD")
        && symbol
            .split_once('.')
            .is_none_or(|(_, suffix)| share_class(suffix))
}

/// Only these fields of each row. The free plan fills the paid ones with an
/// advert.
fn trimmed(data: &Value, keys: &[&str]) -> Vec<Value> {
    data.as_array()
        .into_iter()
        .flatten()
        .map(|row| {
            keys.iter()
                .map(|key| (key.to_string(), row[*key].clone()))
                .collect::<serde_json::Map<_, _>>()
                .into()
        })
        .collect()
}

fn to_text(rows: Vec<Value>) -> String {
    Value::Array(rows).to_string()
}

const CONGRESS_KEYS: [&str; 9] = [
    "disclosure_date",
    "transaction_date",
    "member",
    "party",
    "state",
    "owner",
    "ticker",
    "transaction_type",
    "amount",
];

fn layoff_rows(data: &Value) -> Vec<Value> {
    let keys = ["employer", "state", "event_type", "workers"];
    let rows = data.as_array().into_iter().flatten();
    rows.zip(trimmed(data, &keys))
        // Some states' files have the form's name where the employer goes.
        .filter(|(row, _)| {
            !row["employer"]
                .as_str()
                .is_some_and(|name| name.starts_with("Worker Adjustment and Retraining"))
        })
        .map(|(row, mut kept)| {
            kept["date"] = ["notice_date", "received_date", "first_seen"]
                .iter()
                .map(|key| &row[*key])
                .find(|date| date.is_string())
                .cloned()
                .unwrap_or_default();
            kept
        })
        .collect()
}

fn short_text(interest: &Value, volume: &Value) -> Option<String> {
    let mut lines = Vec::new();
    if let Some(shares) = interest["shares_short"].as_f64() {
        let date = interest["settlement_date"].as_str().unwrap_or("undated");
        let mut line = format!(
            "SHORT INTEREST: {:.2} million shares sold short on {date}",
            shares / 1e6
        );
        if let Some(percent) = interest["short_percent_outstanding"].as_f64() {
            line.push_str(&format!(", {percent:.1}% of all shares"));
        }
        lines.push(line);
        if let Some(change) = interest["change_percent"].as_f64() {
            lines.push(format!("Change from the report before: {change:+.1}%"));
        }
        if let Some(days) = interest["days_to_cover"].as_f64() {
            lines.push(format!("Days of usual volume to buy them back: {days:.1}"));
        }
    }
    let latest = &volume["latest"];
    if let (Some(ratio), Some(date)) = (
        latest["short_volume_ratio"].as_f64(),
        latest["date"].as_str(),
    ) {
        lines.push(String::new());
        lines.push(format!(
            "SHORT VOLUME: {ratio:.0}% of the off-exchange volume on {date} was short sales"
        ));
        if let Some(usual) = volume["average_short_volume_ratio_20d"].as_f64() {
            lines.push(format!("Average of the last 20 days: {usual:.0}%"));
        }
        lines.push("Most of this is market makers at work, not bets against the stock.".into());
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// Runs the calls side by side.
fn together<const N: usize>(calls: [(&str, &[(&str, &str)]); N]) -> [Result<Value, String>; N] {
    thread::scope(|scope| {
        calls
            .map(|(path, query)| scope.spawn(move || get(path, query)))
            .map(|call| {
                call.join()
                    .unwrap_or_else(|_| Err("the API Ninjas fetch panicked".to_string()))
            })
    })
}

/// The short sales of one stock. Two calls.
pub fn short_panel(symbol: &str) -> Result<String, String> {
    if !enabled() {
        return Err(NEEDS_KEY.to_string());
    }
    if !is_us_symbol(symbol) {
        return Ok(NOT_COVERED.to_string());
    }
    let ticker = [("ticker", symbol)];
    match together([("v1/shortinterest", &ticker), ("v1/shortvolume", &ticker)]) {
        [Err(error), Err(_)] => Err(error),
        [interest, volume] => Ok(short_text(
            &interest.unwrap_or_default(),
            &volume.unwrap_or_default(),
        )
        .unwrap_or_else(|| "No short sale reports for this stock.".to_string())),
    }
}

/// The other panels of one stock, in the order of `STOCK_TITLES`. Three calls.
pub fn stock_panels(symbol: &str) -> [Result<String, String>; 3] {
    if !enabled() {
        return [(); 3].map(|()| Err(NEEDS_KEY.to_string()));
    }
    if !is_us_symbol(symbol) {
        return [(); 3].map(|()| Ok(NOT_COVERED.to_string()));
    }
    let ticker = [("ticker", symbol)];
    let limited = [("ticker", symbol), ("limit", "25")];
    let [congress, holders, layoffs] = together([
        ("v1/congresstrades", &ticker),
        ("v1/institutionalownership", &limited),
        ("v1/layoffnotices", &limited),
    ]);
    let holder_keys = [
        "manager_name",
        "shares",
        "market_value",
        "percent_of_portfolio",
        "period",
    ];
    [
        congress.map(|data| to_text(trimmed(&data, &CONGRESS_KEYS))),
        holders.map(|data| to_text(trimmed(&data, &holder_keys))),
        layoffs.map(|data| to_text(layoff_rows(&data))),
    ]
}

/// A number that may come as text.
fn number(value: &Value) -> Option<f64> {
    value.as_f64().or_else(|| value.as_str()?.parse().ok())
}

fn day_of(timestamp: &Value) -> Option<String> {
    let time = DateTime::from_timestamp(timestamp.as_i64()?, 0)?;
    Some(time.format("%Y-%m-%d").to_string())
}

fn commodity_row(name: &str, unit: &str, data: &Value) -> Value {
    json!({
        "name": name, "unit": unit, "price": number(&data["price"]),
        "change": number(&data["change_24h_percent"]),
        "low": number(&data["low_52w"]), "high": number(&data["high_52w"]),
        "date": day_of(&data["updated"]),
    })
}

fn rate_row(name: &str, rate: Option<f64>, date: Option<String>) -> Value {
    json!({"name": name, "unit": "%", "price": rate, "date": date})
}

/// The market-wide panels, in the order of `RADAR_TITLES`. Twelve calls.
pub fn radar_panels() -> Panels {
    if !enabled() {
        return [(); 4].map(|()| Err(NEEDS_KEY.to_string()));
    }
    let [
        oil,
        brent,
        gold,
        silver,
        bitcoin,
        fed,
        mortgage,
        listed,
        filed,
        bought,
        sold,
        layoffs,
    ] = together([
        ("v1/commodityprice", &[("name", "crude_oil")]),
        ("v1/commodityprice", &[("name", "brent_crude_oil")]),
        ("v1/commodityprice", &[("name", "gold")]),
        ("v1/commodityprice", &[("name", "silver")]),
        ("v1/bitcoin", &[]),
        ("v2/interestrate", &[("rate", "central_bank_us")]),
        ("v2/mortgagerate", &[]),
        (
            "v1/ipocalendar",
            &[
                ("status", "listed,priced"),
                ("deal_type", "ipo"),
                ("limit", "10"),
            ],
        ),
        (
            "v1/ipocalendar",
            &[("status", "filed"), ("deal_type", "ipo"), ("limit", "10")],
        ),
        (
            "v1/congresstrades",
            &[("transaction_type", "purchase"), ("limit", "10")],
        ),
        (
            "v1/congresstrades",
            &[("transaction_type", "sale"), ("limit", "10")],
        ),
        (
            "v1/layoffnotices",
            &[("min_workers", "200"), ("limit", "25")],
        ),
    ]);

    let mut prices = Vec::new();
    let mut problem = String::new();
    let mut add = |data: Result<Value, String>, build: &dyn Fn(&Value) -> Vec<Value>| match data {
        Ok(data) => prices.extend(build(&data)),
        Err(error) => problem = error,
    };
    for (name, unit, data) in [
        ("WTI crude oil", "$/barrel", oil),
        ("Brent crude oil", "$/barrel", brent),
        ("Gold", "$/ounce", gold),
        ("Silver", "$/ounce", silver),
    ] {
        add(data, &|data| vec![commodity_row(name, unit, data)]);
    }
    add(bitcoin, &|data| {
        vec![json!({
            "name": "Bitcoin", "unit": "$", "price": number(&data["price"]),
            "change": number(&data["24h_price_change_percent"]),
            "date": day_of(&data["timestamp"]),
        })]
    });
    add(fed, &|data| {
        let changed = data["last_updated"]
            .as_str()
            .and_then(|date| NaiveDate::parse_from_str(date, "%m-%d-%Y").ok())
            .map(|date| date.to_string());
        vec![rate_row(
            "Fed policy rate",
            number(&data["rate_pct"]),
            changed,
        )]
    });
    add(mortgage, &|data| {
        let date = || data[0]["date"].as_str().map(str::to_string);
        vec![
            rate_row("30-year mortgage", number(&data[0]["frm_30"]), date()),
            rate_row("15-year mortgage", number(&data[0]["frm_15"]), date()),
        ]
    });

    [
        if prices.is_empty() {
            Err(problem)
        } else {
            Ok(to_text(prices))
        },
        merged(listed, filed, |data| {
            let keys = ["ticker", "name", "status", "exchange", "industry"];
            let rows = data.as_array().into_iter().flatten();
            rows.zip(trimmed(data, &keys))
                .map(|(row, mut kept)| {
                    kept["date"] = ["listing_date", "priced_date", "filing_date"]
                        .iter()
                        .map(|key| &row[*key])
                        .find(|date| date.is_string())
                        .cloned()
                        .unwrap_or_default();
                    kept
                })
                .collect()
        }),
        merged(bought, sold, |data| {
            let mut rows = trimmed(data, &CONGRESS_KEYS);
            // The rest are mostly city and state bonds.
            rows.retain(|row| row["ticker"].is_string());
            rows
        })
        .map(newest_disclosed),
        layoffs.map(|data| to_text(layoff_rows(&data))),
    ]
}

/// The rows of both answers, or of the one that worked.
fn merged(
    first: Result<Value, String>,
    second: Result<Value, String>,
    rows: impl Fn(&Value) -> Vec<Value>,
) -> Result<String, String> {
    match (first, second) {
        (Err(error), Err(_)) => Err(error),
        (first, second) => {
            let mut all = rows(&first.unwrap_or_default());
            all.extend(rows(&second.unwrap_or_default()));
            Ok(to_text(all))
        }
    }
}

fn newest_disclosed(text: String) -> String {
    let mut rows: Vec<Value> = serde_json::from_str(&text).unwrap_or_default();
    rows.sort_by(|a, b| {
        let date = |row: &Value| row["disclosure_date"].as_str().map(str::to_string);
        date(b).cmp(&date(a))
    });
    to_text(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_stop_at_the_hourly_limit_and_come_back_an_hour_later() {
        let mut counter = CallCounter::open(Path::new(":memory:")).unwrap();
        for _ in 0..HOURLY_CALLS {
            assert!(counter.take(1_000).unwrap());
        }
        assert!(!counter.take(1_001).unwrap());
        assert_eq!(counter.left(1_001).unwrap(), MONTHLY_CALLS - 100);
        assert!(counter.take(1_000 + HOUR).unwrap());
        assert_eq!(counter.left(1_000 + HOUR).unwrap(), MONTHLY_CALLS - 101);
    }

    #[test]
    fn the_month_is_counted_but_does_not_stop_calls() {
        let time = |text: &str| DateTime::parse_from_rfc3339(text).unwrap().timestamp();
        let mut counter = CallCounter::open(Path::new(":memory:")).unwrap();
        let start = time("2026-12-01T00:00:00Z");
        for call in 0..i64::from(MONTHLY_CALLS) {
            assert!(counter.take(start + call * 60).unwrap());
        }
        let end = time("2026-12-31T23:59:00Z");
        assert_eq!(counter.left(end).unwrap(), 0);
        for _ in 0..HOURLY_CALLS {
            assert!(counter.take(end).unwrap());
        }
        // A new month starts at 3,000, but the last hour still counts.
        let next = time("2027-01-01T00:01:00Z");
        assert_eq!(counter.left(next).unwrap(), MONTHLY_CALLS);
        assert!(!counter.take(next).unwrap());
        assert!(counter.take(end + HOUR).unwrap());
        assert_eq!(counter.left(end + HOUR).unwrap(), MONTHLY_CALLS - 1);
    }

    #[test]
    fn copies_can_start_at_once_on_a_new_database() {
        let dir = std::env::temp_dir().join(format!("rominals-race-{}", std::process::id()));
        for round in 0..20 {
            let _ = std::fs::create_dir_all(&dir);
            let path = dir.join(format!("{round}.db"));
            let results: Vec<_> = thread::scope(|scope| {
                let all: Vec<_> = (0..12)
                    .map(|_| scope.spawn(|| CallCounter::open(&path)?.take(1_000)))
                    .collect();
                all.into_iter().map(|one| one.join().unwrap()).collect()
            });
            let failed: Vec<_> = results.iter().filter(|r| !matches!(r, Ok(true))).collect();
            assert!(failed.is_empty(), "round {round}: {failed:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_us_symbols_are_asked_for() {
        for symbol in ["AAPL", "BRK.B", "BRK-B", "SOXL"] {
            assert!(is_us_symbol(symbol), "{symbol}");
        }
        for symbol in ["^GSPC", "BTC-USD", "SHOP.TO", "EURUSD=X"] {
            assert!(!is_us_symbol(symbol), "{symbol}");
        }
    }

    #[test]
    fn errors_say_what_the_site_said() {
        assert!(answer(200, "[]").is_ok());
        assert_eq!(
            answer(400, r#"{"error": "Invalid API Key."}"#).unwrap_err(),
            "API Ninjas: Invalid API Key."
        );
        assert_eq!(answer(502, "<html>").unwrap_err(), "API Ninjas: HTTP 502");
    }

    #[test]
    fn short_sales_are_put_into_words() {
        let interest = json!({"shares_short": 333748482, "settlement_date": "2026-11-30",
            "short_percent_outstanding": 1.3848, "change_percent": 9.31, "days_to_cover": 1,
            "short_percent_float": "This field is for premium subscribers only."});
        let volume = json!({"latest": {"date": "2026-12-24", "short_volume_ratio": 35.3352},
            "average_short_volume_ratio_20d": 33.0831});
        let text = short_text(&interest, &volume).unwrap();
        for part in [
            "333.75 million shares sold short on 2026-11-30, 1.4% of all shares",
            "+9.3%",
            "35% of the off-exchange volume on 2026-12-24",
            "20 days: 33%",
        ] {
            assert!(text.contains(part), "{part} missing from {text}");
        }
        assert!(!text.contains("premium"));
        let nothing = json!({"ticker": "ZZZZQ", "message": "No short interest data found"});
        assert_eq!(short_text(&nothing, &nothing), None);
    }

    #[test]
    fn layoffs_get_a_date_and_lose_misread_employers() {
        let data = json!([
            {"employer": "Boeing", "state": "WA", "workers": 835, "event_type": "layoff",
             "notice_date": null, "first_seen": "2026-12-11", "notice_url": "premium"},
            {"employer": "Worker Adjustment and Retraining Notification", "workers": 271},
        ]);
        assert_eq!(
            layoff_rows(&data),
            [json!({"employer": "Boeing", "state": "WA", "workers": 835,
                "event_type": "layoff", "date": "2026-12-11"})]
        );
    }

    #[test]
    fn one_failed_answer_does_not_hide_the_other() {
        let rows = |data: &Value| data.as_array().cloned().unwrap_or_default();
        let failed = || Err("down".to_string());
        assert_eq!(merged(failed(), Ok(json!([1])), rows).unwrap(), "[1]");
        assert_eq!(merged(failed(), failed(), rows).unwrap_err(), "down");
    }

    /// `cargo test --release live_ninjas -- --ignored --nocapture`, 17 calls.
    #[test]
    #[ignore = "needs the network and an API Ninjas key"]
    fn live_ninjas() {
        let ticker = std::env::var("ROMINALS_TEST_TICKERS").unwrap_or_else(|_| "NVDA".into());
        let (stock, radar) = (stock_panels(&ticker), radar_panels());
        println!("{SHORT_TITLE}: {}", short_panel(&ticker).unwrap());
        for (title, panel) in STOCK_TITLES
            .iter()
            .chain(&RADAR_TITLES)
            .zip(stock.iter().chain(&radar))
        {
            let text = panel.as_ref().unwrap();
            println!("{title}: {}", text.chars().take(900).collect::<String>());
            assert!(!text.contains("subscribers"), "{title} has an advert in it");
        }
        println!("calls left: {:?}", calls_left());
    }
}
