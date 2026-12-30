use super::net::{self, Gate, LastGood, Purpose, Refusal, Shared, Turn};
use crate::valuation_report::Split;
use chrono::{DateTime, Datelike, NaiveDate, Utc, Weekday};
use serde::Deserialize;
use std::collections::HashMap;
use std::error::Error;
use std::io;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

/// A daily candle younger than this may still be changing.
const SESSION_OVER_SECONDS: i64 = 8 * 60 * 60;
const USER_AGENT: &str = "Mozilla/5.0 (rust-yfinance/0.1)";
const TIMEOUT: Duration = Duration::from_secs(10);
/// Finished days don't change, so this only has to notice a new one.
const HISTORY_KEPT: Duration = Duration::from_secs(10 * 60);

/// Yahoo names no limit for this address. This is room for the chart on
/// screen, 30 calls a minute, and a long watchlist. Background work gets two
/// thirds, so that it can't hold up the ticker on screen.
const CALLS_PER_MINUTE: usize = 120;
const CALLS_PER_SECOND: usize = 8;
const BACKGROUND_PER_MINUTE: usize = 80;
/// How long a caller without anything to show waits for its turn.
const PATIENCE: Duration = Duration::from_secs(8);
const RETRIES: usize = 2;
/// Older prices are not shown, even with a mark.
const OLDEST_QUOTE: Duration = Duration::from_secs(24 * 60 * 60);
const OLDEST_HISTORY: Duration = Duration::from_secs(12 * 60 * 60);
const SAVED_QUOTES: usize = 200;
const SAVED_HISTORIES: usize = 100;

#[derive(Debug, Deserialize)]
struct ChartResponse {
    chart: Chart,
}

#[derive(Debug, Deserialize)]
struct Chart {
    result: Option<Vec<ChartResult>>,
    error: Option<ChartApiError>,
}

#[derive(Debug, Deserialize)]
struct ChartResult {
    meta: Meta,
    timestamp: Option<Vec<i64>>,
    indicators: Option<Indicators>,
    events: Option<Events>,
}

#[derive(Debug, Deserialize)]
struct Events {
    splits: Option<HashMap<String, SplitEvent>>,
}

#[derive(Debug, Deserialize)]
struct SplitEvent {
    date: i64,
    numerator: f64,
    denominator: f64,
}

#[derive(Debug, Deserialize)]
struct Indicators {
    quote: Option<Vec<QuoteSeries>>,
}

#[derive(Debug, Deserialize)]
struct QuoteSeries {
    open: Option<Vec<Option<f64>>>,
    high: Option<Vec<Option<f64>>>,
    low: Option<Vec<Option<f64>>>,
    close: Option<Vec<Option<f64>>>,
    volume: Option<Vec<Option<f64>>>,
}

#[derive(Debug, Deserialize)]
struct ChartApiError {
    code: Option<String>,
    description: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Meta {
    pub symbol: String,
    pub currency: Option<String>,
    pub full_exchange_name: Option<String>,
    pub long_name: Option<String>,
    pub short_name: Option<String>,
    /// EQUITY, ETF, INDEX, CURRENCY and so on.
    pub instrument_type: Option<String>,
    pub regular_market_price: Option<f64>,
    /// When that price was traded.
    pub regular_market_time: Option<i64>,
    pub chart_previous_close: Option<f64>,
    pub regular_market_day_high: Option<f64>,
    pub regular_market_day_low: Option<f64>,
    pub regular_market_volume: Option<i64>,
    pub fifty_two_week_high: Option<f64>,
    pub fifty_two_week_low: Option<f64>,
    /// Seconds between the exchange's time and UTC.
    #[serde(rename = "gmtoffset")]
    pub gmt_offset: Option<i64>,
    /// How old this is, in seconds, when Yahoo gave no new answer and the last
    /// good one is shown instead. `None` for a new answer.
    #[serde(skip)]
    pub stale_seconds: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Candle {
    pub timestamp: i64,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: Option<f64>,
}

/// One finished trading day.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DailyBar {
    /// The day at the exchange.
    pub date: NaiveDate,
    pub candle: Candle,
}

#[derive(Clone, Debug)]
pub struct DailyHistory {
    /// Finished days only, oldest first.
    pub bars: Vec<DailyBar>,
    /// Today at the exchange.
    pub today: NaiveDate,
    /// Splits among these days, oldest first; `None` when one can't be read.
    pub splits: Option<Vec<Split>>,
}

impl DailyHistory {
    pub fn candles(&self) -> Vec<Candle> {
        self.bars.iter().map(|bar| bar.candle).collect()
    }
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub enum CandleRange {
    #[default]
    Day,
    Week,
    Month,
    Year,
    All,
}

impl CandleRange {
    pub const ORDERED: [Self; 5] = [Self::Day, Self::Week, Self::Month, Self::Year, Self::All];

    pub fn index(self) -> usize {
        match self {
            Self::Day => 0,
            Self::Week => 1,
            Self::Month => 2,
            Self::Year => 3,
            Self::All => 4,
        }
    }

    pub fn tab_label(self) -> &'static str {
        match self {
            Self::Day => "D",
            Self::Week => "W",
            Self::Month => "M",
            Self::Year => "Y",
            Self::All => "ALL",
        }
    }

    pub fn title_label(self) -> &'static str {
        match self {
            Self::Day => "Daily",
            Self::Week => "Weekly",
            Self::Month => "Monthly",
            Self::Year => "Yearly",
            Self::All => "All",
        }
    }

    fn yahoo_query(self) -> (&'static str, &'static str) {
        match self {
            Self::Day => ("1d", "1m"),
            Self::Week => ("1wk", "5m"),
            Self::Month => ("1mo", "15m"),
            Self::Year => ("1y", "1d"),
            Self::All => ("max", "1wk"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct QuoteSnapshot {
    pub meta: Meta,
    pub candles: Vec<Candle>,
}

fn safe_ratio(numerator: f64, denominator: f64) -> Option<f64> {
    if denominator.abs() <= f64::EPSILON {
        None
    } else {
        Some(numerator / denominator)
    }
}

pub fn percent_change(current: Option<f64>, baseline: Option<f64>) -> Option<f64> {
    let (current, baseline) = (current?, baseline?);
    safe_ratio(current - baseline, baseline).map(|value| value * 100.0)
}

/// A new answer from Yahoo, or an error.
pub fn fetch_quote_snapshot(
    ticker: &str,
    candle_range: CandleRange,
) -> Result<QuoteSnapshot, Box<dyn Error>> {
    fetch_quote_live(ticker, candle_range, Purpose::User)
}

/// The same for a caller that says who waits for it.
pub fn fetch_quote_live(
    ticker: &str,
    candle_range: CandleRange,
    purpose: Purpose,
) -> Result<QuoteSnapshot, Box<dyn Error>> {
    Ok(YAHOO.quote(ticker, candle_range, purpose, false)?)
}

/// A new answer, or while Yahoo gives none the last good one, which then has
/// `meta.stale_seconds` set. For the screen only: alerts need new prices.
pub fn fetch_quote_or_last(
    ticker: &str,
    candle_range: CandleRange,
    purpose: Purpose,
) -> Result<QuoteSnapshot, Box<dyn Error>> {
    Ok(YAHOO.quote(ticker, candle_range, purpose, true)?)
}

/// Five years of finished daily candles, oldest first.
pub fn fetch_daily_candles(ticker: &str) -> Result<Vec<Candle>, Box<dyn Error>> {
    Ok(fetch_daily_history(ticker)?.candles())
}

/// The same five years, with dates and volumes. Prices are adjusted for
/// splits, not for dividends. Kept for some minutes: the watchlist, a loaded
/// ticker and every comparison with the market use the same ones.
pub fn fetch_daily_history(ticker: &str) -> Result<DailyHistory, Box<dyn Error>> {
    static SHARED: LazyLock<Shared<DailyHistory>> = LazyLock::new(|| Shared::new(HISTORY_KEPT));
    let answer = SHARED.get(ticker, || {
        let saved = HISTORIES.get(ticker, Instant::now()).is_some();
        let history = download_daily_history(ticker, saved)?;
        HISTORIES.put(ticker, history.clone(), Instant::now());
        Ok(history)
    });
    // Outside of `SHARED`, which would keep it like a new one.
    answer.or_else(|err| match HISTORIES.get(ticker, Instant::now()) {
        Some((age, history)) if age < OLDEST_HISTORY => Ok(history),
        _ => Err(err),
    })
}

/// Enough for every figure of the screener, for a stock that is only looked at
/// in passing: not kept, and after everyone else's calls.
pub fn fetch_two_years(ticker: &str) -> Result<DailyHistory, Box<dyn Error>> {
    let body = YAHOO.chart(ticker, "2y", "1d", Purpose::Background, false)?;
    daily_history(&first_result(body, ticker)?, Utc::now().timestamp())
        .ok_or_else(|| io::Error::other(format!("Yahoo sent bad dates for {ticker}")).into())
}

static HISTORIES: LazyLock<LastGood<DailyHistory>> =
    LazyLock::new(|| LastGood::new(SAVED_HISTORIES));

/// The age of a ticker's daily prices when they are older than they should be
/// because Yahoo gave no new ones.
pub fn stale_history(ticker: &str) -> Option<Duration> {
    let (age, _) = HISTORIES.get(ticker, Instant::now())?;
    (age > HISTORY_KEPT).then_some(age)
}

fn download_daily_history(ticker: &str, saved: bool) -> Result<DailyHistory, Box<dyn Error>> {
    let body = YAHOO.chart(ticker, "5y", "1d", Purpose::User, saved)?;
    daily_history(&first_result(body, ticker)?, Utc::now().timestamp())
        .ok_or_else(|| io::Error::other(format!("Yahoo sent bad dates for {ticker}")).into())
}

pub fn is_weekend(date: NaiveDate) -> bool {
    matches!(date.weekday(), Weekday::Sat | Weekday::Sun)
}

fn daily_history(result: &ChartResult, now: i64) -> Option<DailyHistory> {
    let offset = result.meta.gmt_offset.unwrap_or(0);
    let date = |timestamp: i64| Some(DateTime::from_timestamp(timestamp + offset, 0)?.date_naive());
    let today = date(now)?;
    let mut bars = extract_bars(result)
        .into_iter()
        .map(|candle| {
            Some(DailyBar {
                date: date(candle.timestamp)?,
                candle,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    // What trades at weekends trades around the clock, until midnight.
    let nonstop = bars.iter().any(|bar| is_weekend(bar.date));
    if bars.last().is_some_and(|last| {
        now - last.candle.timestamp < SESSION_OVER_SECONDS || (nonstop && last.date == today)
    }) {
        bars.pop();
    }
    let events = result.events.as_ref().and_then(|e| e.splits.as_ref());
    let splits: Option<Vec<Split>> = events
        .into_iter()
        .flat_map(|splits| splits.values())
        .map(|split| {
            let ratio = split.numerator / split.denominator;
            Some(Split {
                date: date(split.date)?,
                ratio: (ratio.is_finite() && ratio > 0.0).then_some(ratio)?,
            })
        })
        .collect();
    let splits = splits.map(|mut splits| {
        splits.sort_by_key(|split| split.date);
        splits
    });
    Some(DailyHistory {
        bars,
        today,
        splits,
    })
}

struct Reply {
    status: u16,
    retry_after: Option<String>,
    body: String,
}

type Send = dyn Fn(&str, &str, &str) -> Result<Reply, String> + std::marker::Send + Sync;

/// Every call to Yahoo goes through here. The clock and the network can be
/// swapped in tests.
struct Yahoo {
    gate: Gate,
    quotes: LastGood<QuoteSnapshot>,
    send: Box<Send>,
    now: Box<dyn Fn() -> Instant + std::marker::Send + Sync>,
    sleep: Box<dyn Fn(Duration) + std::marker::Send + Sync>,
}

static YAHOO: LazyLock<Yahoo> = LazyLock::new(|| {
    Yahoo::new(
        Box::new(|ticker, range, interval| {
            send("https://query1.finance.yahoo.com", ticker, range, interval)
        }),
        Box::new(Instant::now),
        Box::new(std::thread::sleep),
    )
});

fn send(site: &str, ticker: &str, range: &str, interval: &str) -> Result<Reply, String> {
    let resp = net::http()
        .get(format!("{site}/v8/finance/chart/{ticker}"))
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .timeout(TIMEOUT)
        // Splits come with the same answer, and only the daily history asks for them.
        .query(&[("range", range), ("interval", interval)])
        .query(if range == "5y" {
            &[("events", "split")][..]
        } else {
            &[]
        })
        .send()
        .map_err(|err| err.to_string())?;
    let retry_after = resp
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| Some(value.to_str().ok()?.to_string()));
    Ok(Reply {
        status: resp.status().as_u16(),
        retry_after,
        body: resp.text().map_err(|err| err.to_string())?,
    })
}

/// An error, and whether a later try could go better.
struct Failure {
    text: String,
    passing: bool,
}

impl From<Failure> for Box<dyn Error> {
    fn from(failure: Failure) -> Self {
        io::Error::other(failure.text).into()
    }
}

impl Yahoo {
    fn new(
        send: Box<Send>,
        now: Box<dyn Fn() -> Instant + std::marker::Send + Sync>,
        sleep: Box<dyn Fn(Duration) + std::marker::Send + Sync>,
    ) -> Self {
        Self {
            gate: Gate::new(CALLS_PER_MINUTE, CALLS_PER_SECOND, BACKGROUND_PER_MINUTE),
            quotes: LastGood::new(SAVED_QUOTES),
            send,
            now,
            sleep,
        }
    }

    fn quote(
        &self,
        ticker: &str,
        candle_range: CandleRange,
        purpose: Purpose,
        or_last: bool,
    ) -> Result<QuoteSnapshot, Failure> {
        let (range, interval) = candle_range.yahoo_query();
        let key = format!("{ticker} {range}");
        let last = || {
            let saved = self.quotes.get(&key, (self.now)());
            saved.filter(|(age, _)| or_last && *age < OLDEST_QUOTE)
        };
        let answer = self
            .chart(ticker, range, interval, purpose, last().is_some())
            .and_then(|body| {
                extract_snapshot(body, ticker).map_err(|err| Failure {
                    text: err.to_string(),
                    passing: false,
                })
            });
        match answer {
            Ok(snapshot) => {
                self.quotes.put(&key, snapshot.clone(), (self.now)());
                Ok(snapshot)
            }
            Err(failure) => match last().filter(|_| failure.passing) {
                Some((age, mut snapshot)) => {
                    snapshot.meta.stale_seconds = Some(age.as_secs());
                    Ok(snapshot)
                }
                None => Err(failure),
            },
        }
    }

    /// Sleeps while it waits for its turn, so never call it from the thread
    /// that draws. With something `saved` to show, it gives up at once while
    /// Yahoo is in trouble.
    fn chart(
        &self,
        ticker: &str,
        range: &str,
        interval: &str,
        purpose: Purpose,
        saved: bool,
    ) -> Result<ChartResponse, Failure> {
        const LOOK_AGAIN: Duration = Duration::from_millis(250);
        let passing = |text: String| Failure {
            text,
            passing: true,
        };
        let deadline = (self.now)() + PATIENCE;
        let mut retries = if saved { 0 } else { RETRIES };
        loop {
            if !purpose.is_wanted() {
                return Err(passing(net::SUPERSEDED.to_string()));
            }
            let started = (self.now)();
            let (wait, closed) = match self.gate.turn(purpose, started) {
                Turn::Go => (Duration::ZERO, false),
                Turn::Wait(wait) => (wait, false),
                Turn::Closed(wait) => (wait, true),
            };
            if !wait.is_zero() {
                if (closed && saved) || started + wait > deadline {
                    let seconds = wait.as_secs() + 1;
                    return Err(passing(format!(
                        "Yahoo calls are paused, next try in {seconds} s"
                    )));
                }
                (self.sleep)(wait.min(LOOK_AGAIN));
                continue;
            }
            let (refusal, text) = match (self.send)(ticker, range, interval) {
                Err(err) => (Refusal::Unreachable, format!("Yahoo did not answer: {err}")),
                Ok(reply) => {
                    let asked = reply
                        .retry_after
                        .and_then(|header| net::retry_after(&header, Utc::now()));
                    let text = || {
                        // Error pages can be whole HTML documents.
                        let body: String = reply.body.chars().take(200).collect();
                        format!("HTTP {} from Yahoo for {ticker}: {body}", reply.status)
                    };
                    match reply.status {
                        200..=299 => {
                            self.gate.answered(started);
                            return serde_json::from_str(&reply.body).map_err(|err| {
                                passing(format!("Yahoo sent a bad answer for {ticker}: {err}"))
                            });
                        }
                        429 => (Refusal::TooMany(asked), text()),
                        500..=599 => (Refusal::Broken(asked), text()),
                        _ => {
                            self.gate.answered(started);
                            return Err(Failure {
                                text: text(),
                                passing: false,
                            });
                        }
                    }
                }
            };
            let now = (self.now)();
            self.gate.refused(refusal, started, now, net::random());
            if retries == 0 || now >= deadline {
                return Err(passing(text));
            }
            retries -= 1;
        }
    }
}

fn extract_snapshot(body: ChartResponse, ticker: &str) -> Result<QuoteSnapshot, io::Error> {
    let result = first_result(body, ticker)?;
    let candles = extract_bars(&result).into_iter().collect();
    Ok(QuoteSnapshot {
        meta: result.meta,
        candles,
    })
}

fn first_result(body: ChartResponse, ticker: &str) -> Result<ChartResult, io::Error> {
    let Chart { result, error } = body.chart;

    if let Some(api_error) = error {
        let code = api_error.code.unwrap_or_else(|| "unknown".to_string());
        let description = api_error
            .description
            .unwrap_or_else(|| "No description provided".to_string());
        return Err(io::Error::other(format!(
            "Yahoo API error for {ticker} [{code}]: {description}"
        )));
    }

    result
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("Yahoo response did not include quote results for {ticker}"),
            )
        })?
        .into_iter()
        .next()
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("Yahoo returned an empty result list for {ticker}"),
            )
        })
}

/// Candles with a price missing are left out.
fn extract_bars(result: &ChartResult) -> Vec<Candle> {
    let Some(timestamps) = result.timestamp.as_ref() else {
        return Vec::new();
    };
    let Some(series) = result
        .indicators
        .as_ref()
        .and_then(|indicators| indicators.quote.as_ref())
        .and_then(|quotes| quotes.first())
    else {
        return Vec::new();
    };

    let mut candles = Vec::with_capacity(timestamps.len());

    for (index, timestamp) in timestamps.iter().copied().enumerate() {
        let Some(open) = series_value(&series.open, index) else {
            continue;
        };
        let Some(high) = series_value(&series.high, index) else {
            continue;
        };
        let Some(low) = series_value(&series.low, index) else {
            continue;
        };
        let Some(close) = series_value(&series.close, index) else {
            continue;
        };

        if high < low {
            continue;
        }

        candles.push(Candle {
            timestamp,
            open,
            high,
            low,
            close,
            volume: series_value(&series.volume, index),
        });
    }

    candles
}

fn series_value(series: &Option<Vec<Option<f64>>>, index: usize) -> Option<f64> {
    let value = series.as_ref()?.get(index).copied().flatten()?;
    if value.is_finite() { Some(value) } else { None }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    fn sample_meta(symbol: &str) -> Meta {
        Meta {
            symbol: symbol.to_string(),
            ..Default::default()
        }
    }

    /// The shape Yahoo sends with `events=split`: Apple's four for one.
    #[test]
    fn splits_are_read_by_exchange_date() {
        let body = |denominator: &str| {
            format!(
                r#"{{"meta":{{"symbol":"AAPL","instrumentType":"EQUITY","gmtoffset":-14400}},
                "timestamp":[1598880600],"indicators":{{"quote":[{{"open":[1.0],"high":[1.0],
                "low":[1.0],"close":[1.0],"volume":[1]}}]}},"events":{{"splits":{{"1598880600":
                {{"date":1598880600,"numerator":4.0,"denominator":{denominator},
                "splitRatio":"4:1"}}}}}}}}"#
            )
        };
        let read = |text: String| {
            let result: ChartResult = serde_json::from_str(&text).unwrap();
            assert_eq!(result.meta.instrument_type.as_deref(), Some("EQUITY"));
            daily_history(&result, 1_700_000_000).unwrap().splits
        };
        let splits = read(body("1.0")).unwrap();
        assert_eq!(splits.len(), 1);
        assert_eq!(splits[0].date.to_string(), "2020-08-31");
        assert_eq!(splits[0].ratio, 4.0);
        // Unreadable is not the same as none.
        assert_eq!(read(body("0.0")), None);
    }

    #[test]
    fn meta_default_sets_empty_symbol_and_none_optionals() {
        let meta = Meta::default();
        assert_eq!(meta.symbol, "");
        assert!(meta.long_name.is_none());
        assert!(meta.regular_market_price.is_none());
    }

    #[test]
    fn extract_meta_returns_first_result_meta() {
        let body = ChartResponse {
            chart: Chart {
                result: Some(vec![ChartResult {
                    events: None,
                    meta: sample_meta("AAPL"),
                    timestamp: None,
                    indicators: None,
                }]),
                error: None,
            },
        };

        let snapshot = extract_snapshot(body, "AAPL").unwrap();
        assert_eq!(snapshot.meta.symbol, "AAPL");
        assert!(snapshot.candles.is_empty());
    }

    #[test]
    fn extract_meta_returns_api_error_details() {
        let body = ChartResponse {
            chart: Chart {
                result: None,
                error: Some(ChartApiError {
                    code: Some("Not Found".to_string()),
                    description: Some("No data found".to_string()),
                }),
            },
        };

        let err = extract_snapshot(body, "INVALID").unwrap_err();
        assert_eq!(
            err.to_string(),
            "Yahoo API error for INVALID [Not Found]: No data found"
        );
    }

    #[test]
    fn extract_snapshot_parses_ohlc_candles() {
        let body = ChartResponse {
            chart: Chart {
                result: Some(vec![ChartResult {
                    meta: sample_meta("AAPL"),
                    timestamp: Some(vec![1, 2, 3]),
                    events: None,
                    indicators: Some(Indicators {
                        quote: Some(vec![QuoteSeries {
                            open: Some(vec![Some(10.0), Some(12.0), None]),
                            high: Some(vec![Some(11.0), Some(13.0), Some(15.0)]),
                            low: Some(vec![Some(9.5), Some(11.5), Some(14.0)]),
                            close: Some(vec![Some(10.5), Some(12.5), Some(14.5)]),
                            volume: Some(vec![Some(700.0), None, Some(1.0)]),
                        }]),
                    }),
                }]),
                error: None,
            },
        };

        let snapshot = extract_snapshot(body, "AAPL").unwrap();
        assert_eq!(snapshot.candles.len(), 2);
        assert_eq!(
            snapshot.candles[0],
            Candle {
                timestamp: 1,
                open: 10.0,
                high: 11.0,
                low: 9.5,
                close: 10.5,
                volume: Some(700.0),
            }
        );
    }

    #[test]
    fn daily_history_uses_exchange_dates_and_drops_the_unfinished_day() {
        // Sydney, 11 hours ahead: 23:00 UTC on Sunday is Monday's open.
        const SUNDAY_23H: i64 = 1_797_807_600;
        const DAY: i64 = 86_400;
        let result = |offset, first: i64| ChartResult {
            meta: Meta {
                gmt_offset: Some(offset),
                ..Default::default()
            },
            timestamp: Some(vec![first, first + DAY]),
            events: None,
            indicators: Some(Indicators {
                quote: Some(vec![QuoteSeries {
                    open: Some(vec![Some(1.0); 2]),
                    high: Some(vec![Some(1.0); 2]),
                    low: Some(vec![Some(1.0); 2]),
                    close: Some(vec![Some(1.0); 2]),
                    volume: Some(vec![Some(5.0), None]),
                }]),
            }),
        };
        let days = |result: &ChartResult, now| -> Vec<String> {
            let history = daily_history(result, now).unwrap();
            history.bars.iter().map(|b| b.date.to_string()).collect()
        };
        let sydney = result(11 * 3600, SUNDAY_23H);
        let last = SUNDAY_23H + DAY;
        assert_eq!(days(&sydney, last + 3600), ["2026-12-21"]);
        assert_eq!(days(&sydney, last + 9 * 3600), ["2026-12-21", "2026-12-22"]);
        assert_eq!(
            daily_history(&sydney, last).unwrap().bars[0].candle.volume,
            Some(5.0)
        );
        // Bitcoin's Sunday lasts until midnight.
        let bitcoin = result(0, SUNDAY_23H - 23 * 3600 - DAY);
        let sunday = SUNDAY_23H - 23 * 3600;
        assert_eq!(days(&bitcoin, sunday + 20 * 3600), ["2026-12-19"]);
        assert_eq!(days(&bitcoin, sunday + DAY).len(), 2);
    }

    const GOOD: &str = r#"{"chart":{"result":[{"meta":{"symbol":"AAPL","regularMarketPrice":210.0},
        "timestamp":null,"indicators":null}],"error":null}}"#;

    fn reply(status: u16, retry_after: Option<&str>) -> Result<Reply, String> {
        Ok(Reply {
            status,
            retry_after: retry_after.map(str::to_string),
            body: if status == 200 { GOOD } else { "no" }.to_string(),
        })
    }

    /// Yahoo with a clock that only moves when something sleeps, or by hand.
    struct Fake {
        yahoo: Arc<Yahoo>,
        clock: Arc<Mutex<Instant>>,
        calls: Arc<AtomicUsize>,
    }

    impl Fake {
        /// `answer` gets the number of the call, from 0.
        fn new(
            answer: impl Fn(usize) -> Result<Reply, String> + std::marker::Send + Sync + 'static,
        ) -> Self {
            let clock = Arc::new(Mutex::new(Instant::now()));
            let calls = Arc::new(AtomicUsize::new(0));
            let (count, read, slept) = (calls.clone(), clock.clone(), clock.clone());
            let yahoo = Yahoo::new(
                Box::new(move |_, _, _| answer(count.fetch_add(1, Ordering::SeqCst))),
                Box::new(move || *read.lock().unwrap()),
                Box::new(move |wait| *slept.lock().unwrap() += wait),
            );
            Self {
                yahoo: Arc::new(yahoo),
                clock,
                calls,
            }
        }

        fn pass(&self, seconds: u64) {
            *self.clock.lock().unwrap() += Duration::from_secs(seconds);
        }

        fn quote(&self, or_last: bool) -> Result<QuoteSnapshot, String> {
            let quote = self
                .yahoo
                .quote("AAPL", CandleRange::Day, Purpose::User, or_last);
            quote.map_err(|failure| failure.text)
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    #[test]
    fn while_yahoo_refuses_the_last_quote_is_shown_with_its_age() {
        let fake = Fake::new(|call| match call {
            0 => reply(200, None),
            1 => reply(429, Some("60")),
            _ => reply(200, None),
        });
        assert_eq!(fake.quote(true).unwrap().meta.stale_seconds, None);
        fake.pass(10);
        let old = fake.quote(true).unwrap();
        assert_eq!(old.meta.stale_seconds, Some(10));
        assert_eq!(old.meta.regular_market_price, Some(210.0));
        // During the pause nothing is asked and nobody waits.
        fake.pass(40);
        assert_eq!(fake.quote(true).unwrap().meta.stale_seconds, Some(50));
        assert_eq!(fake.calls(), 2);
        // Alerts never get an old price.
        assert!(fake.quote(false).unwrap_err().contains("paused"));
        fake.pass(30);
        assert_eq!(fake.quote(true).unwrap().meta.stale_seconds, None);
        assert_eq!(fake.calls(), 3);
    }

    #[test]
    fn a_first_load_tries_again_and_gives_up_in_time() {
        let recovers = Fake::new(|call| reply(if call < 2 { 503 } else { 200 }, None));
        assert!(recovers.quote(true).is_ok());
        assert_eq!(recovers.calls(), 3);

        let down = Fake::new(|_| Err("no route".to_string()));
        let start = *down.clock.lock().unwrap();
        assert!(down.quote(true).unwrap_err().contains("no route"));
        assert_eq!(down.calls(), 3);
        assert!(*down.clock.lock().unwrap() - start <= PATIENCE);
    }

    #[test]
    fn an_unknown_ticker_is_an_error_and_not_a_pause() {
        let fake = Fake::new(|call| reply(if call == 1 { 404 } else { 200 }, None));
        fake.quote(true).unwrap();
        // Not the last good one: Yahoo did answer.
        assert!(fake.quote(true).unwrap_err().contains("HTTP 404"));
        assert!(fake.quote(true).is_ok());
    }

    #[test]
    fn a_long_watchlist_does_not_hold_up_the_quote_on_screen() {
        let fake = Fake::new(|_| reply(200, None));
        let start = *fake.clock.lock().unwrap();
        for second in 0..120 {
            let now = start + Duration::from_secs(second);
            // More background calls than there is room for.
            for _ in 0..7 {
                fake.yahoo.gate.turn(Purpose::Background, now);
            }
            if second % 2 == 0 {
                assert_eq!(
                    fake.yahoo.gate.turn(Purpose::User, now),
                    Turn::Go,
                    "{second}"
                );
            }
        }
    }

    #[test]
    fn threads_share_one_limit() {
        let fake = Fake::new(|_| reply(200, None));
        let now = *fake.clock.lock().unwrap();
        let gone = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    for _ in 0..10 {
                        if fake.yahoo.gate.turn(Purpose::User, now) == Turn::Go {
                            gone.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                });
            }
        });
        assert_eq!(gone.load(Ordering::SeqCst), CALLS_PER_SECOND);
    }

    #[test]
    fn a_refusal_is_read_from_a_real_answer() {
        use std::io::{Read, Write};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let site = format!("http://{}", server.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = server.accept().unwrap();
            let mut request = [0; 2048];
            let size = stream.read(&mut request).unwrap();
            stream
                .write_all(
                    b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 7\r\nContent-Length: 4\r\n\
                      Connection: close\r\n\r\nslow",
                )
                .unwrap();
            String::from_utf8_lossy(&request[..size]).to_string()
        });
        let reply = send(&site, "AAPL", "1d", "1m").unwrap();
        assert_eq!((reply.status, reply.body.as_str()), (429, "slow"));
        assert_eq!(reply.retry_after.as_deref(), Some("7"));
        let request = handle.join().unwrap();
        assert!(request.starts_with("GET /v8/finance/chart/AAPL?range=1d&interval=1m "));
    }
}
