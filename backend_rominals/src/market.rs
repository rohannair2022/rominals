//! Every US stock's daily prices, for the screener. Massive gives one day of
//! all stocks per call. Only as many days are loaded as the screener's filters
//! have needed, newest first, and they are kept in `market.db`. Prices are kept
//! as they were traded and splits are applied when they are read, since a
//! split tomorrow changes what every earlier price means.

use crate::api::massive::{self, SPLITS, Splits, shares_since, split_of, split_rows, stored};
use crate::api::net::Purpose;
use crate::api::yahoo::{Candle, DailyBar, is_weekend};
use crate::screener::{MarketNote, Scope, Screen, Stock};
use chrono::{DateTime, Duration as Days, NaiveDate, NaiveTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// Enough for a change over 252 trading days, with every holiday.
const CALENDAR_DAYS: i64 = 375;
/// Older prices are thrown away.
const KEPT_DAYS: i64 = 400;
/// An empty answer for a day this old means that the market was closed.
const SETTLED_AFTER_DAYS: i64 = 4;
/// Without prices for this many trading days, what came before may be another
/// company with the same ticker.
const LONGEST_GAP: usize = 5;
/// Cheaper or less traded stocks are left out: their changes are mostly noise.
pub(crate) const LEAST_PRICE: f64 = 1.0;
/// Dollars a day, in millions.
pub(crate) const LEAST_TRADED: f64 = 1.0;

const NAMES: &str = "names";
const NAMES_KEPT: i64 = 7 * 24 * 60 * 60;
/// Once a day, a little early so that the hour doesn't creep.
const SPLITS_KEPT: i64 = 20 * 60 * 60;
const PATIENCE: Duration = Duration::from_secs(10 * 60);
const LOOK_AGAIN: Duration = Duration::from_secs(20 * 60);
const AFTER_AN_ERROR: Duration = Duration::from_secs(2 * 60);

/// What last went wrong while filling.
static PROBLEM: Mutex<Option<String>> = Mutex::new(None);

/// Trading days that the screener has needed since the start; none until it is
/// first opened.
static DEPTH: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn want(days: usize) {
    DEPTH.fetch_max(days, Ordering::Relaxed);
}

fn problem() -> std::sync::MutexGuard<'static, Option<String>> {
    PROBLEM
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The date in New York, up to an hour late in summer: a day's prices are
/// there only after midnight anyway.
fn new_york(now: DateTime<Utc>) -> NaiveDate {
    (now - Days::hours(5)).date_naive()
}

/// The weekdays to have, newest first. Today is never among them.
fn wanted_days(today: NaiveDate) -> Vec<NaiveDate> {
    (1..=CALENDAR_DAYS)
        .map(|back| today - Days::days(back))
        .filter(|day| !is_weekend(*day))
        .collect()
}

/// A stock on one day.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Bar {
    close: f64,
    high: f64,
    volume: f64,
}

/// Packs a day's rows: the ticker's length, the ticker, and three numbers.
fn pack(data: &Value) -> Vec<u8> {
    let mut bytes = Vec::new();
    for row in data["results"].as_array().into_iter().flatten() {
        let number = |key: &str| row[key].as_f64().filter(|number| *number > 0.0);
        let (Some(ticker), Some(close), Some(high)) = (row["T"].as_str(), number("c"), number("h"))
        else {
            continue;
        };
        let Ok(length) = u8::try_from(ticker.len()) else {
            continue;
        };
        bytes.push(length);
        bytes.extend(ticker.as_bytes());
        for value in [close, high, number("v").unwrap_or(0.0)] {
            bytes.extend((value as f32).to_le_bytes());
        }
    }
    bytes
}

fn unpack(mut bytes: &[u8]) -> impl Iterator<Item = (&str, Bar)> {
    std::iter::from_fn(move || {
        let (length, rest) = bytes.split_first()?;
        let (ticker, rest) = rest.split_at_checked(usize::from(*length))?;
        let (numbers, rest) = rest.split_at_checked(12)?;
        bytes = rest;
        let number = |at: usize| {
            let bytes = numbers[at..at + 4].try_into().unwrap_or_default();
            f64::from(f32::from_le_bytes(bytes))
        };
        // Prices have at most four decimals; the rest is from the packing.
        let price = |at: usize| (number(at) * 1e4).round() / 1e4;
        let bar = Bar {
            close: price(0),
            high: price(4),
            volume: number(8),
        };
        Some((std::str::from_utf8(ticker).ok()?, bar))
    })
}

fn known_days(db: &Connection) -> rusqlite::Result<HashMap<NaiveDate, bool>> {
    db.prepare("SELECT date, LENGTH(bars) > 0 FROM days")?
        .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get(1)?)))?
        .filter_map(|row| {
            row.map(|(date, open)| Some((date.parse().ok()?, open)))
                .transpose()
        })
        .collect()
}

fn keep_day(db: &Connection, day: NaiveDate, bars: &[u8], today: NaiveDate) -> Result<(), String> {
    db.execute(
        "INSERT OR REPLACE INTO days (date, bars) VALUES (?1, ?2)",
        params![day.to_string(), bars],
    )
    .and_then(|_| {
        let oldest = today - Days::days(KEPT_DAYS);
        db.execute("DELETE FROM days WHERE date < ?1", [oldest.to_string()])
    })
    .map_err(stored)?;
    Ok(())
}

type Get<'a> = &'a mut dyn FnMut(&mut Connection, &str) -> Result<Value, String>;

/// Ordinary shares and foreign companies' receipts, with their names. Funds,
/// warrants and preferred shares are not among them.
fn fetch_names(db: &mut Connection, get: Get) -> Result<Value, String> {
    const MOST_PAGES: usize = 15;
    let mut names = serde_json::Map::new();
    for kind in ["CS", "ADRC"] {
        let mut next = Some(format!(
            "/v3/reference/tickers?type={kind}&market=stocks&active=true&limit=1000"
        ));
        for _ in 0..MOST_PAGES {
            let Some(path) = next.take() else { break };
            let page = get(db, &path)?;
            for row in page["results"].as_array().into_iter().flatten() {
                if let Some(ticker) = row["ticker"].as_str() {
                    names.insert(ticker.to_string(), row["name"].clone());
                }
            }
            next = page["next_url"].as_str().map(str::to_string);
        }
    }
    if names.is_empty() {
        return Err("Massive gave no list of stocks".to_string());
    }
    Ok(names.into())
}

/// Makes the calls that are due for `depth` trading days, or gives the first
/// error. `depth` may grow meanwhile.
fn fill(
    db: &mut Connection,
    now: DateTime<Utc>,
    tried: &mut HashMap<NaiveDate, Instant>,
    depth: &dyn Fn() -> usize,
    get: Get,
) -> Result<(), String> {
    let today = new_york(now);
    let fresh = |db: &Connection, name| {
        massive::saved(db, name, now.timestamp()).is_some_and(|(_, fresh)| fresh)
    };
    if !fresh(db, NAMES) {
        let names = fetch_names(db, get)?;
        massive::save(db, NAMES, &names, now.timestamp() + NAMES_KEPT)?;
    }
    if !fresh(db, SPLITS) {
        let from = today - Days::days(KEPT_DAYS);
        let mut rows = Vec::new();
        let mut next = Some(format!(
            "/stocks/v1/splits?execution_date.gte={from}&limit=5000&sort=execution_date.desc"
        ));
        while let Some(path) = next {
            let page = get(db, &path)?;
            rows.extend(split_rows(&page));
            next = page["next_url"].as_str().map(str::to_string);
        }
        massive::save(db, SPLITS, &json!(rows), now.timestamp() + SPLITS_KEPT)?;
    }
    let known = known_days(db).map_err(stored)?;
    let mut open = 0;
    for day in wanted_days(today) {
        if open >= depth() {
            break;
        }
        open += usize::from(known.get(&day) == Some(&true));
        let again = tried
            .get(&day)
            .is_some_and(|time| time.elapsed() < LOOK_AGAIN);
        if known.contains_key(&day) || again {
            continue;
        }
        let path = format!("/v2/aggs/grouped/locale/us/market/stocks/{day}?adjusted=false");
        let bars = pack(&get(db, &path)?);
        // With a later day there already, an empty one was a holiday.
        let settled = open > 0 || (today - day).num_days() >= SETTLED_AFTER_DAYS;
        if bars.is_empty() && !settled {
            // A holiday, or prices that aren't there yet.
            tried.insert(day, Instant::now());
            continue;
        }
        keep_day(db, day, &bars, today)?;
        open += usize::from(!bars.is_empty());
    }
    Ok(())
}

/// Keeps `market.db` up to date once the screener has looked at the market.
pub(crate) fn keep_filled() {
    if !massive::enabled() {
        return;
    }
    const BRIEFLY: Duration = Duration::from_millis(500);
    let depth = || DEPTH.load(Ordering::Relaxed);
    let mut tried = HashMap::new();
    loop {
        if depth() == 0 {
            thread::sleep(BRIEFLY);
            continue;
        }
        let mut get = |db: &mut Connection, path: &str| {
            let data = massive::get(db, path, Purpose::Background, PATIENCE)?;
            // A call that worked settles whatever went wrong before.
            *problem() = None;
            Ok(data)
        };
        let filled = massive::open_default()
            .and_then(|mut db| fill(&mut db, Utc::now(), &mut tried, &depth, &mut get));
        let (ended, filled_to, worked) = (Instant::now(), depth(), filled.is_ok());
        *problem() = filled.err();
        // Another filter may need more days before the next look.
        while if worked {
            ended.elapsed() < LOOK_AGAIN && depth() <= filled_to
        } else {
            ended.elapsed() < AFTER_AN_ERROR
        } {
            thread::sleep(BRIEFLY);
        }
    }
}

/// The days to measure with, newest first: without a hole, as one would shift
/// every change over a week or a month.
fn unbroken(wanted: &[NaiveDate], known: &HashMap<NaiveDate, bool>) -> Vec<NaiveDate> {
    wanted
        .iter()
        // The newest day may not be out yet.
        .skip_while(|day| !known.contains_key(day))
        .map_while(|day| known.get(day).map(|open| (*day, *open)))
        .filter(|(_, open)| *open)
        .map(|(day, _)| day)
        .collect()
}

/// Every stock's figures, from what is saved so far of `depth` trading days.
pub(crate) fn screen(depth: usize) -> Screen {
    let mut screen = if massive::enabled() {
        massive::open_default()
            .and_then(|db| measure(&db, new_york(Utc::now()), depth))
            .unwrap_or_else(|error| empty(Some(error)))
    } else {
        empty(Some(massive::NEEDS_KEY.to_string()))
    };
    if let Some(note) = &mut screen.market
        && note.problem.is_none()
    {
        note.problem = problem().clone();
    }
    screen
}

fn empty(problem: Option<String>) -> Screen {
    Screen {
        scope: Scope::Market,
        market: Some(MarketNote {
            problem,
            ..MarketNote::default()
        }),
        at: Utc::now().timestamp(),
        ..Screen::default()
    }
}

fn measure(db: &Connection, today: NaiveDate, depth: usize) -> Result<Screen, String> {
    let known = known_days(db).map_err(stored)?;
    let wanted = wanted_days(today);
    let days = unbroken(&wanted, &known);
    let mut screen = empty(None);
    let mut note = MarketNote {
        days_loaded: days.len().min(depth),
        days_wanted: depth,
        ..MarketNote::default()
    };
    let names = massive::saved(db, NAMES, 0).map(|(names, _)| names);
    let (Some(Value::Object(names)), Some(newest)) = (names, days.first().copied()) else {
        screen.market = Some(note);
        return Ok(screen);
    };
    let mut splits: HashMap<String, Splits> = HashMap::new();
    if let Some((rows, _)) = massive::saved(db, SPLITS, 0) {
        for (ticker, split) in rows.as_array().into_iter().flatten().filter_map(split_of) {
            splits.entry(ticker.to_string()).or_default().push(split);
        }
    }

    // Newest first, with the number of trading days back.
    let mut found: HashMap<String, Vec<(usize, Bar)>> = HashMap::new();
    let mut read = db
        .prepare("SELECT bars FROM days WHERE date = ?1")
        .map_err(stored)?;
    for (back, day) in days.iter().enumerate() {
        let bytes: Option<Vec<u8>> = read
            .query_row([day.to_string()], |row| row.get(0))
            .optional()
            .map_err(stored)?;
        for (ticker, bar) in unpack(&bytes.unwrap_or_default()) {
            if back == 0 {
                if names.contains_key(ticker) {
                    found.insert(ticker.to_string(), vec![(0, bar)]);
                }
            } else if let Some(bars) = found.get_mut(ticker)
                && back - bars[bars.len() - 1].0 <= LONGEST_GAP
            {
                bars.push((back, bar));
            }
        }
    }

    for (ticker, bars) in found {
        let own = splits.get(&ticker).map_or(&[][..], Vec::as_slice);
        let bars: Vec<DailyBar> = bars
            .iter()
            .rev()
            .map(|(back, bar)| {
                let date = days[*back];
                let shares = shares_since(own, date, newest);
                let close = bar.close / shares;
                DailyBar {
                    date,
                    candle: Candle {
                        timestamp: date.and_time(NaiveTime::MIN).and_utc().timestamp(),
                        open: close,
                        high: bar.high / shares,
                        low: close,
                        close,
                        volume: Some(bar.volume * shares),
                    },
                }
            })
            .collect();
        let name = names[&ticker].as_str().unwrap_or_default();
        // As Yahoo writes it, which loads the stock.
        let stock = Stock::from_bars(&ticker.replace('.', "-"), name, &bars);
        match stock {
            Some(stock)
                if stock.price >= LEAST_PRICE
                    && stock.traded.is_some_and(|traded| traded >= LEAST_TRADED) =>
            {
                screen.stocks.push(stock);
            }
            _ => note.left_out += 1,
        }
    }
    screen.stocks.sort_by(|a, b| a.ticker.cmp(&b.ticker));
    screen.market = Some(note);
    Ok(screen)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn day(text: &str) -> NaiveDate {
        text.parse().unwrap()
    }

    fn memory() -> Connection {
        massive::open(Path::new(":memory:")).unwrap()
    }

    fn row(ticker: &str, close: f64, volume: f64) -> Value {
        json!({"T": ticker, "c": close, "h": close + 1.0, "l": 1, "o": 1, "v": volume})
    }

    #[test]
    fn a_day_is_packed_and_read_back() {
        let data = json!({"results": [
            row("BRK.A", 734_120.5, 200.0),
            row("AAPL", 210.37, 5e7),
            {"T": "BAD", "c": 0, "h": 1, "v": 5},
        ]});
        let bytes = pack(&data);
        let back: Vec<_> = unpack(&bytes).collect();
        assert_eq!(back.len(), 2);
        assert_eq!(back[0].0, "BRK.A");
        assert_eq!(back[0].1.close, 734_120.5);
        assert_eq!(back[1].1.close, 210.37);
        assert_eq!(back[1].1.high, 211.37);
        assert_eq!(back[1].1.volume, 5e7);
        assert!(pack(&json!({"resultsCount": 0})).is_empty());
        // A cut file ends early instead of giving nonsense.
        assert_eq!(unpack(&bytes[..bytes.len() - 1]).count(), 1);
    }

    #[test]
    fn a_hole_ends_the_history_but_a_missing_newest_day_does_not() {
        let wanted = wanted_days(day("2026-12-30"));
        assert_eq!(wanted[0], day("2026-12-29"));
        assert!(wanted.len() > 260 && !wanted.contains(&day("2026-12-27")));
        let known = HashMap::from([
            (day("2026-12-28"), true),
            (day("2026-12-25"), false),
            (day("2026-12-24"), true),
            (day("2026-12-22"), true),
        ]);
        assert_eq!(
            unbroken(&wanted, &known),
            [day("2026-12-28"), day("2026-12-24")]
        );
        assert!(unbroken(&wanted, &HashMap::new()).is_empty());
    }

    /// Answers like the site, and writes down what was asked.
    fn site(asked: &mut Vec<String>, path: &str) -> Result<Value, String> {
        asked.push(path.to_string());
        Ok(if path.contains("type=CS") && !path.contains("cursor") {
            json!({"results": [{"ticker": "AAA", "name": "Triple A"}],
                "next_url": "https://api.massive.com/v3/reference/tickers?type=CS&cursor=2"})
        } else if path.contains("cursor") {
            json!({"results": [{"ticker": "B.B", "name": "Double B"},
                {"ticker": "PNNY", "name": "Penny"}]})
        } else if path.contains("tickers") {
            json!({"results": []})
        } else if path.contains("splits") {
            json!({"results": [{"ticker": "AAA", "execution_date": "2026-12-28",
                "split_from": 1, "split_to": 2}]})
        } else if path.contains("2026-12-25") || path.contains("2026-12-29") {
            json!({"resultsCount": 0})
        } else {
            // AAA was 200 before its split and is 110 since.
            let split = path.contains("2026-12-28");
            json!({"results": [
                row("AAA", if split { 110.0 } else { 200.0 }, if split { 2e6 } else { 1e6 }),
                row("B.B", 50.0, 1e6),
                row("PNNY", 0.5, 9e8),
                row("FUND", 50.0, 1e9),
            ]})
        })
    }

    #[test]
    fn the_market_is_filled_once_and_measured_across_a_split() {
        let mut db = memory();
        let now = DateTime::parse_from_rfc3339("2026-12-30T20:00:00Z")
            .unwrap()
            .to_utc();
        let (mut asked, mut tried) = (Vec::new(), HashMap::new());
        fill(&mut db, now, &mut tried, &|| 253, &mut |_, path| {
            site(&mut asked, path)
        })
        .unwrap();
        // 253 trading days, a holiday, and one that isn't there yet.
        assert_eq!(asked.len(), 3 + 1 + 253 + 2);
        // The 29th may still come, so it isn't taken for a holiday.
        assert!(asked[4].contains("2026-12-29") && tried.len() == 1);
        asked.clear();
        fill(&mut db, now, &mut tried, &|| 253, &mut |_, path| {
            site(&mut asked, path)
        })
        .unwrap();
        assert!(asked.is_empty(), "{asked:?}");

        let screen = measure(&db, new_york(now), 253).unwrap();
        let note = screen.market.as_ref().unwrap();
        assert_eq!((note.days_loaded, note.days_wanted), (253, 253));
        let tickers: Vec<&str> = screen.stocks.iter().map(|s| s.ticker.as_str()).collect();
        assert_eq!((tickers, note.left_out), (vec!["AAA", "B-B"], 1));
        let split = &screen.stocks[0];
        assert_eq!(split.name, "Triple A");
        assert_eq!((split.price, split.date), (110.0, day("2026-12-28")));
        assert!((split.day.unwrap() - 10.0).abs() < 1e-9);
        assert!((split.year.unwrap() - 10.0).abs() < 1e-9);
        assert!((split.volume.unwrap() - 1.0).abs() < 1e-9);
        assert!((split.averages[1].unwrap() - 100.2).abs() < 1e-9);
        assert_eq!(screen.stocks[1].day, Some(0.0));
    }

    #[test]
    fn only_the_days_a_filter_needs_are_loaded() {
        // The site has nothing for the 29th, only two days ago.
        let now = DateTime::parse_from_rfc3339("2026-12-31T20:00:00Z")
            .unwrap()
            .to_utc();
        let (mut db, mut asked) = (memory(), Vec::new());
        let mut load = |depth: usize| {
            asked.clear();
            fill(
                &mut db,
                now,
                &mut HashMap::new(),
                &|| depth,
                &mut |_, path| site(&mut asked, path),
            )
            .unwrap();
            let days = measure(&db, new_york(now), depth).unwrap();
            (asked.len(), days.market.unwrap().days_loaded)
        };
        // With the 30th there it is a holiday, and no hole in the history.
        assert_eq!(load(2), (4 + 3, 2));
        assert_eq!(load(2), (0, 2));
        assert_eq!(load(5), (4, 5));
        assert_eq!(load(2), (0, 2));
    }

    #[test]
    fn an_error_stops_the_filling_and_keeps_what_is_there() {
        let mut db = memory();
        let now = DateTime::parse_from_rfc3339("2026-12-30T20:00:00Z")
            .unwrap()
            .to_utc();
        let mut calls = 0;
        let mut asked = Vec::new();
        let error = fill(
            &mut db,
            now,
            &mut HashMap::new(),
            &|| 253,
            &mut |_, path| {
                calls += 1;
                if calls > 10 {
                    return Err("down".to_string());
                }
                site(&mut asked, path)
            },
        );
        assert_eq!(error, Err("down".to_string()));
        // Four calls for the names and splits, and one day without an answer.
        assert_eq!(known_days(&db).unwrap().len(), 5);
        // Nothing saved yet is a screen without stocks, not an error.
        let screen = measure(&memory(), new_york(now), 21).unwrap();
        assert!(screen.stocks.is_empty() && screen.market.unwrap().days_loaded == 0);
    }

    /// Fills the real `market.db`, for up to `ROMINALS_TEST_MINUTES`.
    /// `cargo test --release live_fill_market -- --ignored --nocapture`
    #[test]
    #[ignore = "needs the network and a Massive key, and takes an hour"]
    fn live_fill_market() {
        let mut db = massive::open_default().unwrap();
        let minutes = std::env::var("ROMINALS_TEST_MINUTES").ok();
        let minutes: u64 = minutes.and_then(|text| text.parse().ok()).unwrap_or(90);
        let until = Instant::now() + Duration::from_secs(minutes * 60);
        let result = fill(
            &mut db,
            Utc::now(),
            &mut HashMap::new(),
            &|| 253,
            &mut |db, path| {
                if Instant::now() > until {
                    return Err("time is up".to_string());
                }
                massive::get(db, path, Purpose::Background, PATIENCE)
            },
        );
        println!("{result:?}, {} days", known_days(&db).unwrap().len());
    }

    /// Compares saved figures with Yahoo's.
    /// `cargo test --release live_market_matches_yahoo -- --ignored --nocapture`
    #[test]
    #[ignore = "needs the network and a filled market.db"]
    fn live_market_matches_yahoo() {
        let began = Instant::now();
        let screen = screen(253);
        println!(
            "{} stocks in {:?}, {:?}",
            screen.stocks.len(),
            began.elapsed(),
            screen.market
        );
        let tickers = std::env::var("ROMINALS_TEST_TICKERS")
            .unwrap_or_else(|_| "AAPL,NVDA,MSFT,BRK-B,TSM,KO,F,PLTR".into());
        for ticker in tickers.split(',') {
            let ours = screen.stocks.iter().find(|stock| stock.ticker == ticker);
            let history = crate::api::yahoo::fetch_daily_history(ticker).unwrap();
            let Some(ours) = ours else {
                println!("{ticker}: not in the market list");
                continue;
            };
            let upto = history.bars.partition_point(|bar| bar.date <= ours.date);
            let theirs = Stock::from_bars(ticker, "", &history.bars[..upto]).unwrap();
            println!("{ticker} MASSIVE {ours:?}\n{ticker} YAHOO   {theirs:?}");
        }
    }
}
