//! Massive (once Polygon.io): short sales, news sentiment, and the whole
//! market's daily prices for the screener. Its free plan allows 5 calls a
//! minute and has prices up to yesterday. Answers may be kept for personal use,
//! so they are, in `market.db`, but not passed on: nothing here goes to alerts.

use super::net::{self, Purpose, SUPERSEDED};
use super::news::is_blocked;
use super::news_store::state_dir;
use super::ninjas::is_us_symbol;
use crate::env::env_value;
use chrono::{DateTime, NaiveDate, Utc};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

const BASE_URL: &str = "https://api.massive.com";
pub const NEEDS_KEY: &str = "set ROMINALS_MASSIVE_API_KEY to see this";
const NOT_COVERED: &str = "Only US stocks and funds are covered.";
pub const SENTIMENT_TITLE: &str = "News Sentiment";
/// Ends a short sales report from here, which says where it is from.
pub const SOURCE_LINE: &str = "Data: Massive, from FINRA";
/// Starts the rows of a short sales report: date, shares and days to cover.
pub const TREND_LINE: &str = "REPORTS:";

const PER_MINUTE: usize = 5;
/// What filling the screener may use of a minute, and how little of it while
/// someone is opening stocks.
const BACKGROUND: usize = 4;
const BACKGROUND_WHILE_USED: usize = 2;
const IN_USE_FOR: i64 = 5 * 60 * 1000;
/// A second over, as the site's clock isn't this one.
const MINUTE: i64 = 61 * 1000;

const HOUR: i64 = 60 * 60;
const DAY: i64 = 24 * HOUR;
/// Longer than this and API Ninjas is asked for the short sales instead.
const SHORT_PATIENCE: Duration = Duration::from_secs(10);
const NEWS_PATIENCE: Duration = Duration::from_secs(150);

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS calls (at INTEGER NOT NULL, background INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS answers (
    path TEXT PRIMARY KEY,
    body TEXT NOT NULL,
    next_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS days (date TEXT PRIMARY KEY, bars BLOB NOT NULL);
";

pub fn open(path: &Path) -> rusqlite::Result<Connection> {
    /// Switching a new file to WAL fails when two threads do it at once.
    static OPENING: Mutex<()> = Mutex::new(());
    let _one_at_a_time = OPENING.lock();
    let db = Connection::open(path)?;
    db.busy_timeout(Duration::from_secs(10))?;
    db.pragma_update(None, "journal_mode", "WAL")?;
    db.execute_batch(SCHEMA)?;
    Ok(db)
}

pub fn open_default() -> Result<Connection, String> {
    let dir = state_dir();
    // Opening the file reports the error if this fails.
    let _ = std::fs::create_dir_all(&dir);
    open(&dir.join("market.db")).map_err(stored)
}

pub fn stored(err: rusqlite::Error) -> String {
    format!("market.db: {err}")
}

fn api_key() -> Option<String> {
    env_value("ROMINALS_MASSIVE_API_KEY")
}

pub fn enabled() -> bool {
    api_key().is_some()
}

/// Counts a call before it is made, or gives the milliseconds to wait. In the
/// database, so that two copies of Rominals share the five.
fn take(db: &mut Connection, now: i64, background: bool) -> rusqlite::Result<Option<i64>> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // A call in the future is from before the clock was set back.
    tx.execute(
        "DELETE FROM calls WHERE at <= ?1 OR at > ?2",
        [now - IN_USE_FOR, now],
    )?;
    let in_use: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM calls WHERE background = 0)",
        [],
        |row| row.get(0),
    )?;
    let limit = match (background, in_use) {
        (false, _) => PER_MINUTE,
        (true, false) => BACKGROUND,
        (true, true) => BACKGROUND_WHILE_USED,
    };
    let recent: Vec<i64> = tx
        .prepare("SELECT at FROM calls WHERE at > ?1 ORDER BY at")?
        .query_map([now - MINUTE], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if let Some(last_in_the_way) = recent.len().checked_sub(limit) {
        return Ok(Some((recent[last_in_the_way] + MINUTE - now).max(1)));
    }
    tx.execute(
        "INSERT INTO calls (at, background) VALUES (?1, ?2)",
        params![now, background],
    )?;
    tx.commit()?;
    Ok(None)
}

/// After a refusal: the site counted calls this file doesn't know of.
fn use_up(db: &mut Connection, now: i64) -> rusqlite::Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for _ in 0..PER_MINUTE {
        tx.execute("INSERT INTO calls (at, background) VALUES (?1, 1)", [now])?;
    }
    tx.commit()
}

fn wait_for_turn(db: &mut Connection, purpose: Purpose, until: Instant) -> Result<(), String> {
    const LOOK_AGAIN: Duration = Duration::from_millis(250);
    let background = purpose == Purpose::Background;
    loop {
        if !purpose.is_wanted() {
            return Err(SUPERSEDED.to_string());
        }
        // Calls that can't be counted aren't made.
        let now = Utc::now().timestamp_millis();
        let Some(wait) = take(db, now, background).map_err(stored)? else {
            return Ok(());
        };
        let wait = Duration::from_millis(wait as u64);
        if Instant::now() + wait > until {
            return Err("this minute's 5 Massive calls are used up".to_string());
        }
        // Someone opening a stock should not find the turn taken.
        thread::sleep(if background {
            wait.max(LOOK_AGAIN)
        } else {
            wait.min(LOOK_AGAIN)
        });
    }
}

/// One call. `path` may also be the whole address of a next page.
pub fn get(
    db: &mut Connection,
    path: &str,
    purpose: Purpose,
    patience: Duration,
) -> Result<Value, String> {
    let key = api_key().ok_or(NEEDS_KEY)?;
    let path = path.strip_prefix(BASE_URL).unwrap_or(path);
    if !path.starts_with('/') {
        return Err("Massive gave an address on another site".to_string());
    }
    wait_for_turn(db, purpose, Instant::now() + patience)?;
    let failed = |err: reqwest::Error| format!("Massive request failed: {}", err.without_url());
    // The key goes in a header, so that it can't end up in an error message.
    let response = net::http()
        .get(format!("{BASE_URL}{path}"))
        .timeout(Duration::from_secs(30))
        .bearer_auth(key)
        .send()
        .map_err(failed)?;
    let status = response.status().as_u16();
    let body = response.text().map_err(failed)?;
    if status == 429 {
        use_up(db, Utc::now().timestamp_millis()).map_err(stored)?;
    }
    answer(status, &body)
}

fn answer(status: u16, body: &str) -> Result<Value, String> {
    match status {
        200 => serde_json::from_str(body).map_err(|_| "unexpected Massive answer".to_string()),
        401 => Err("Massive did not accept the API key".to_string()),
        403 => Err("not in the free Massive plan".to_string()),
        429 => Err("Massive says this minute's calls are used up".to_string()),
        _ => Err(format!("Massive answered HTTP {status}")),
    }
}

/// The saved answer, and whether it is still fresh.
pub fn saved(db: &Connection, name: &str, now: i64) -> Option<(Value, bool)> {
    let (body, next_at): (String, i64) = db
        .query_row(
            "SELECT body, next_at FROM answers WHERE path = ?1",
            [name],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .ok()??;
    Some((serde_json::from_str(&body).ok()?, next_at > now))
}

pub fn save(db: &Connection, name: &str, body: &Value, next_at: i64) -> Result<(), String> {
    db.execute(
        "INSERT INTO answers (path, body, next_at) VALUES (?1, ?2, ?3)
         ON CONFLICT (path) DO UPDATE SET body = ?2, next_at = ?3",
        params![name, body.to_string(), next_at],
    )
    .map_err(stored)?;
    Ok(())
}

/// An answer asked for at most once every `keep` seconds. Only what `trim`
/// leaves is saved. An older answer is better than none.
fn cached(
    db: &mut Connection,
    path: &str,
    keep: i64,
    (purpose, until): (Purpose, Instant),
    trim: impl Fn(&Value) -> Value,
) -> Result<Value, String> {
    let now = Utc::now().timestamp();
    let earlier = saved(db, path, now);
    if let Some((body, true)) = earlier {
        return Ok(body);
    }
    let patience = until.saturating_duration_since(Instant::now());
    match get(db, path, purpose, patience) {
        Ok(data) => {
            let body = trim(&data);
            save(db, path, &body, now + keep)?;
            Ok(body)
        }
        Err(error) => earlier.map(|(body, _)| body).ok_or(error),
    }
}

/// `BRK-B` at Yahoo is `BRK.B` here.
fn symbol_here(symbol: &str) -> String {
    symbol.replace('-', ".")
}

/// One stock's splits: the day and how many shares one became.
pub type Splits = Vec<(NaiveDate, f64)>;

pub const SPLITS: &str = "splits";

/// Rows of ticker, date and ratio, from the site's list.
pub fn split_rows(data: &Value) -> Vec<Value> {
    let rows = data["results"].as_array().into_iter().flatten();
    rows.filter_map(|row| {
        let ratio = row["split_to"].as_f64()? / row["split_from"].as_f64()?;
        (ratio.is_finite() && ratio > 0.0)
            .then(|| json!([row["ticker"], row["execution_date"], ratio]))
    })
    .collect()
}

pub fn split_of(row: &Value) -> Option<(&str, (NaiveDate, f64))> {
    Some((
        row[0].as_str()?,
        (row[1].as_str()?.parse().ok()?, row[2].as_f64()?),
    ))
}

/// How many of today's shares one share of `day` is.
pub fn shares_since(splits: &[(NaiveDate, f64)], day: NaiveDate, today: NaiveDate) -> f64 {
    splits
        .iter()
        .filter(|(date, _)| *date > day && *date <= today)
        .map(|(_, ratio)| ratio)
        .product()
}

/// The Short Interest panel. Three calls, at most twice a day for a stock.
pub fn short_panel(symbol: &str, purpose: Purpose) -> Result<String, String> {
    if !enabled() {
        return Err(NEEDS_KEY.to_string());
    }
    if !is_us_symbol(symbol) {
        return Ok(NOT_COVERED.to_string());
    }
    let symbol = symbol_here(symbol);
    let mut db = open_default()?;
    let results = |data: &Value| data["results"].clone();
    let turn = (purpose, Instant::now() + SHORT_PATIENCE);
    let interest = cached(
        &mut db,
        &format!(
            "/stocks/v1/short-interest?ticker={symbol}&limit=12&sort=settlement_date.desc\
             &fields=settlement_date,short_interest,days_to_cover"
        ),
        12 * HOUR,
        turn,
        results,
    )?;
    // The rest only adds to it.
    let float = cached(
        &mut db,
        &format!("/stocks/vX/float?ticker={symbol}"),
        7 * DAY,
        turn,
        results,
    );
    let volume = cached(
        &mut db,
        &format!(
            "/stocks/v1/short-volume?ticker={symbol}&limit=21&sort=date.desc\
             &fields=date,short_volume_ratio"
        ),
        6 * HOUR,
        turn,
        results,
    );
    let splits = saved(&db, SPLITS, 0).map_or_else(Vec::new, |(rows, _)| {
        let rows = rows.as_array().into_iter().flatten().filter_map(split_of);
        rows.filter(|(ticker, _)| *ticker == symbol)
            .map(|(_, split)| split)
            .collect()
    });
    Ok(short_text(
        &interest,
        &volume.unwrap_or_default(),
        float.unwrap_or_default()[0]["free_float"].as_f64(),
        &splits,
        Utc::now().date_naive(),
    )
    .unwrap_or_else(|| "No short sale reports for this stock.".to_string()))
}

/// The same labels as the API Ninjas report, which `facts.rs` reads.
fn short_text(
    interest: &Value,
    volume: &Value,
    float: Option<f64>,
    splits: &[(NaiveDate, f64)],
    today: NaiveDate,
) -> Option<String> {
    // Newest first, all in today's shares.
    let reports: Vec<(NaiveDate, f64, Option<f64>)> = interest
        .as_array()?
        .iter()
        .filter_map(|row| {
            let date = row["settlement_date"].as_str()?.parse().ok()?;
            let shares = row["short_interest"].as_f64()? * shares_since(splits, date, today);
            Some((date, shares, row["days_to_cover"].as_f64()))
        })
        .collect();
    let mut lines = Vec::new();
    if let Some((date, shares, days)) = reports.first() {
        let mut line = format!(
            "SHORT INTEREST: {:.2} million shares sold short on {date}",
            shares / 1e6
        );
        if let Some(float) = float.filter(|float| *float > 0.0) {
            line += &format!(", {:.1}% of the shares that trade", shares / float * 100.0);
        }
        lines.push(line);
        let change = |then: f64| (shares / then - 1.0) * 100.0;
        if let Some((_, before, _)) = reports.get(1).filter(|(_, before, _)| *before > 0.0) {
            lines.push(format!(
                "Change from the report before: {:+.1}%",
                change(*before)
            ));
        }
        if let Some((first, then, _)) = reports[1..].last().filter(|(_, then, _)| *then > 0.0)
            && reports.len() > 2
        {
            lines.push(format!("Change since {first}: {:+.1}%", change(*then)));
        }
        if let Some(days) = days {
            lines.push(format!("Days of usual volume to buy them back: {days:.1}"));
        }
    }
    let ratios: Vec<(&str, f64)> = volume
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| Some((row["date"].as_str()?, row["short_volume_ratio"].as_f64()?)))
        .collect();
    if let Some(((date, ratio), before)) = ratios.split_first() {
        lines.push(String::new());
        lines.push(format!(
            "SHORT VOLUME: {ratio:.0}% of the off-exchange volume on {date} was short sales"
        ));
        if !before.is_empty() {
            let usual = before.iter().map(|(_, ratio)| ratio).sum::<f64>() / before.len() as f64;
            lines.push(format!(
                "Average of the {} days before: {usual:.0}%",
                before.len()
            ));
        }
        lines.push("Most of this is market makers at work, not bets against the stock.".into());
    }
    if lines.is_empty() {
        return None;
    }
    lines.push(String::new());
    lines.push(SOURCE_LINE.to_string());
    if reports.len() > 1 {
        lines.push(TREND_LINE.to_string());
        for (date, shares, days) in &reports {
            let days = days.map_or(String::new(), |days| days.to_string());
            lines.push(format!("{date}\t{shares:.0}\t{days}"));
        }
    }
    Some(lines.join("\n"))
}

/// The News Sentiment panel: JSON rows, newest first. One call an hour.
pub fn sentiment_panel(symbol: &str, purpose: Purpose) -> Result<String, String> {
    if !enabled() {
        return Err(NEEDS_KEY.to_string());
    }
    if !is_us_symbol(symbol) {
        return Ok(NOT_COVERED.to_string());
    }
    let symbol = symbol_here(symbol);
    let rows = cached(
        &mut open_default()?,
        &format!("/v2/reference/news?ticker={symbol}&limit=100&order=desc&sort=published_utc"),
        HOUR,
        (purpose, Instant::now() + NEWS_PATIENCE),
        |data| sentiment_rows(data, &symbol),
    )?;
    Ok(rows.to_string())
}

/// The stories with a view on this stock. `opinion` marks the sites that the
/// other news panels leave out; here they are most of what there is.
fn sentiment_rows(data: &Value, symbol: &str) -> Value {
    let rows = data["results"].as_array().into_iter().flatten();
    rows.filter_map(|story| {
        let view = story["insights"]
            .as_array()?
            .iter()
            .find(|view| view["ticker"] == symbol)?;
        let sentiment = view["sentiment"]
            .as_str()
            .filter(|view| ["positive", "neutral", "negative"].contains(view))?;
        let time = DateTime::parse_from_rfc3339(story["published_utc"].as_str()?).ok()?;
        let source = story["publisher"]["name"].as_str().unwrap_or_default();
        let url = story["article_url"].as_str().unwrap_or_default();
        Some(json!({
            "datetime": time.timestamp(),
            "headline": story["title"],
            "source": source,
            "sentiment": sentiment,
            "reason": view["sentiment_reasoning"],
            "opinion": is_blocked(source, url),
        }))
    })
    .collect::<Vec<_>>()
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memory() -> Connection {
        open(Path::new(":memory:")).unwrap()
    }

    fn day(text: &str) -> NaiveDate {
        text.parse().unwrap()
    }

    #[test]
    fn five_calls_a_minute_and_no_more() {
        let mut db = memory();
        for second in 0..5 {
            assert_eq!(take(&mut db, second * 1000, false).unwrap(), None);
        }
        assert_eq!(take(&mut db, 10_000, false).unwrap(), Some(MINUTE - 10_000));
        assert_eq!(take(&mut db, MINUTE, false).unwrap(), None);
        // The next one frees up a second later.
        assert_eq!(take(&mut db, MINUTE, false).unwrap(), Some(1000));
    }

    #[test]
    fn filling_the_screener_leaves_calls_for_whoever_opens_a_stock() {
        let mut db = memory();
        for _ in 0..BACKGROUND {
            assert_eq!(take(&mut db, 0, true).unwrap(), None);
        }
        assert!(take(&mut db, 1, true).unwrap().is_some());
        assert_eq!(take(&mut db, 1, false).unwrap(), None);
        // Two a minute for a while after that.
        let later = 2 * MINUTE;
        for _ in 0..BACKGROUND_WHILE_USED {
            assert_eq!(take(&mut db, later, true).unwrap(), None);
        }
        assert!(take(&mut db, later, true).unwrap().is_some());
        for _ in 0..3 {
            assert_eq!(take(&mut db, later, false).unwrap(), None);
        }
        assert!(take(&mut db, later, false).unwrap().is_some());
    }

    #[test]
    fn a_refusal_or_a_clock_set_back_is_survived() {
        let mut db = memory();
        use_up(&mut db, 5_000).unwrap();
        assert_eq!(take(&mut db, 6_000, false).unwrap(), Some(MINUTE - 1_000));
        // These five are in the future now, and don't block until then.
        assert_eq!(take(&mut db, 1_000, false).unwrap(), None);
    }

    #[test]
    fn errors_are_plain_and_an_old_answer_is_marked() {
        assert!(answer(200, "{}").is_ok());
        assert!(answer(200, "<html>").is_err());
        assert!(answer(403, "{}").unwrap_err().contains("free Massive plan"));
        assert!(answer(502, "").unwrap_err().contains("502"));
        let db = memory();
        assert_eq!(saved(&db, "x", 0), None);
        save(&db, "x", &json!([1]), 100).unwrap();
        assert_eq!(saved(&db, "x", 99), Some((json!([1]), true)));
        assert_eq!(saved(&db, "x", 100), Some((json!([1]), false)));
    }

    #[test]
    fn short_sales_are_put_into_words_in_todays_shares() {
        let interest = json!([
            {"settlement_date": "2026-12-15", "short_interest": 4_000_000, "days_to_cover": 1.4},
            {"settlement_date": "2026-11-30", "short_interest": 1_000_000, "days_to_cover": 1.0},
            {"settlement_date": "2026-11-13", "short_interest": 500_000, "days_to_cover": 2.8},
        ]);
        let volume = json!([
            {"date": "2026-12-29", "short_volume_ratio": 25.46},
            {"date": "2026-12-28", "short_volume_ratio": 30.0},
            {"date": "2026-12-24", "short_volume_ratio": 40.0},
        ]);
        let today = day("2026-12-30");
        // Two for one, between the first two reports; the last is yet to come.
        let splits = [(day("2026-12-10"), 2.0), (day("2027-01-20"), 10.0)];
        let text = short_text(&interest, &volume, Some(80e6), &splits, today).unwrap();
        for part in [
            "SHORT INTEREST: 4.00 million shares sold short on 2026-12-15, 5.0% of the shares that trade",
            "report before: +100.0%",
            "Change since 2026-11-13: +300.0%",
            "buy them back: 1.4",
            "25% of the off-exchange volume on 2026-12-29",
            "2 days before: 35%",
            "2026-11-13\t1000000\t2.8",
        ] {
            assert!(text.contains(part), "{part} missing from {text}");
        }
        let bare = short_text(&interest, &Value::Null, None, &[], today).unwrap();
        assert!(!bare.contains('%') || !bare.contains("shares that trade"));
        assert!(!bare.contains("SHORT VOLUME"));
        assert_eq!(short_text(&json!([]), &json!([]), None, &[], today), None);
    }

    #[test]
    fn only_views_on_this_stock_are_kept_and_opinion_sites_are_marked() {
        let story = |source: &str, ticker: &str, sentiment: &str| {
            json!({"title": "T", "published_utc": "2026-12-30T20:30:02Z",
                "article_url": "https://example.test/1", "publisher": {"name": source},
                "insights": [{"ticker": ticker, "sentiment": sentiment,
                    "sentiment_reasoning": "why"}]})
        };
        let data = json!({"results": [
            story("The Motley Fool", "NVDA", "positive"),
            story("GlobeNewswire Inc.", "NVDA", "negative"),
            story("GlobeNewswire Inc.", "AMD", "positive"),
            story("GlobeNewswire Inc.", "NVDA", "great"),
            {"title": "no view"},
        ]});
        let rows = sentiment_rows(&data, "NVDA");
        let rows = rows.as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["opinion"], true);
        assert_eq!(rows[1]["opinion"], false);
        assert_eq!(rows[1]["sentiment"], "negative");
        assert_eq!(rows[0]["datetime"], 1_798_662_602);
    }

    #[test]
    fn splits_count_only_between_the_two_days() {
        let data = json!({"results": [
            {"ticker": "A", "execution_date": "2026-06-10", "split_from": 1, "split_to": 4},
            {"ticker": "A", "execution_date": "2026-09-01", "split_from": 10, "split_to": 1},
            {"ticker": "A", "execution_date": "2026-09-01", "split_from": 0, "split_to": 1},
        ]});
        let rows = split_rows(&data);
        let splits: Splits = rows.iter().map(|row| split_of(row).unwrap().1).collect();
        assert_eq!(splits.len(), 2);
        let today = day("2026-12-30");
        assert!((shares_since(&splits, day("2026-06-09"), today) - 0.4).abs() < 1e-12);
        // On the day itself the price is already the new one.
        assert!((shares_since(&splits, day("2026-06-10"), today) - 0.1).abs() < 1e-12);
        assert_eq!(shares_since(&splits, day("2026-09-01"), today), 1.0);
    }

    /// `cargo test --release live_massive_panels -- --ignored --nocapture`
    #[test]
    #[ignore = "needs the network and a Massive key"]
    fn live_massive_panels() {
        let ticker = std::env::var("ROMINALS_TEST_TICKERS").unwrap_or_else(|_| "NVDA".into());
        println!("{}", short_panel(&ticker, Purpose::User).unwrap());
        let rows = sentiment_panel(&ticker, Purpose::User).unwrap();
        println!("{}", rows.chars().take(1500).collect::<String>());
        assert!(rows.starts_with("[{"));
    }
}
