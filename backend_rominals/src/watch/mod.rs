//! The watchlist: live quotes, alerts on massive moves, and the news behind
//! them.
//!
//! One thread polls the quotes and spots moves (`moves`). A second one looks
//! for the news that explains each move (`cause`) and sends it to WhatsApp, so
//! that neither the model nor Docker holds up the quotes.

pub(crate) mod cause;
mod funds;
mod moves;
pub(crate) mod notes;
mod store;

pub(crate) use store::StockMove;

use crate::alerts::parse_watchlist;
use crate::api::funds::Fund;
use crate::api::google_news::run_parallel;
use crate::api::mlx::ensure_llm_ready;
use crate::api::net::Purpose;
use crate::api::news_store::state_dir;
use crate::api::openclaw::{OpenClawSender, SendOutcome};
use crate::api::yahoo::{
    CandleRange, QuoteSnapshot, fetch_daily_candles, fetch_quote_live, percent_change,
};
use crate::env::env_value;
use crate::quant;
use crate::tui::candles::finished;
use crate::tui::indicators::{Verdict, latest_rsi, verdict};
use cause::{News, Shift};
use chrono::Utc;
use moves::Limits;
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};
use store::MoveStore;

pub(crate) const MAX_TICKERS: usize = 30;
const POLL_INTERVAL: Duration = Duration::from_secs(30);
const PARALLEL_QUOTES: usize = 4;
/// Candles older than this mean the market is closed, so nothing is sent.
const LIVE_SECONDS: i64 = 10 * 60;
/// How long a move may wait for Docker before it is too old to send.
const SEND_WITHIN_SECONDS: i64 = 30 * 60;
/// News often follows the move, so unexplained ones are looked at again.
const RECHECK: Duration = Duration::from_secs(10 * 60);
const RECHECK_FOR_SECONDS: i64 = 2 * 60 * 60;
/// How soon to ask again for daily prices that could not be loaded.
const HISTORY_RETRY: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct WatchQuote {
    pub(crate) price: f64,
    pub(crate) change_pct: f64,
    pub(crate) rsi: Option<f64>,
    pub(crate) verdict: Option<Verdict>,
    /// The trading day, as in `StockMove::day`.
    pub(crate) day: String,
}

pub(crate) enum WatchEvent {
    Quote {
        ticker: String,
        result: Result<WatchQuote, String>,
    },
    /// A move, sent again when its cause is found. `fresh` only the first
    /// time, and only while the market is open.
    Move {
        stock_move: Box<StockMove>,
        fresh: bool,
    },
}

fn list_file() -> PathBuf {
    state_dir().join("watchlist.txt")
}

/// The saved list or, before one is saved, ROMINALS_ALERTS_WATCHLIST.
pub(crate) fn load_list() -> Vec<String> {
    let text = std::fs::read_to_string(list_file())
        .ok()
        .or_else(|| env_value("ROMINALS_ALERTS_WATCHLIST"));
    let mut list = parse_list(&text.unwrap_or_default());
    list.truncate(MAX_TICKERS);
    list
}

fn parse_list(text: &str) -> Vec<String> {
    let lines: Vec<&str> = text
        .lines()
        .map(|line| line.split('#').next().unwrap_or_default())
        .collect();
    parse_watchlist(&lines.join(" "))
}

pub(crate) fn save_list(tickers: &[String]) -> io::Result<()> {
    save_list_to(&list_file(), tickers)
}

fn save_list_to(path: &Path, tickers: &[String]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // Through a second file, so that a crash can't leave half a list.
    let partial = path.with_extension("tmp");
    std::fs::write(&partial, tickers.join("\n") + "\n")?;
    std::fs::rename(partial, path)
}

/// Whether moves go to WhatsApp as well as on screen.
pub(crate) fn sending_enabled() -> bool {
    env_value("ROMINALS_WHATSAPP_GROUP_JID").is_some()
        && env_value("ROMINALS_MOVE_ALERTS")
            .and_then(|raw| crate::env::parse_env_bool(&raw))
            .unwrap_or(true)
}

/// Yahoo's errors can hold a whole JSON reply.
fn short_error(err: &str) -> String {
    if err.contains("404 Not Found") {
        "not found on Yahoo".to_string()
    } else if err.starts_with("HTTP ") {
        err.split(" from Yahoo").next().unwrap_or(err).to_string()
    } else {
        "no answer from Yahoo".to_string()
    }
}

fn trading_day(timestamp: i64) -> String {
    chrono::DateTime::from_timestamp(timestamp, 0)
        .map(|time| time.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

fn watch_quote(snapshot: &QuoteSnapshot) -> Option<WatchQuote> {
    let meta = &snapshot.meta;
    let candles = finished(&snapshot.candles, CandleRange::Day).unwrap_or_default();
    Some(WatchQuote {
        price: meta.regular_market_price?,
        change_pct: percent_change(meta.regular_market_price, meta.chart_previous_close)?,
        rsi: latest_rsi(&candles),
        verdict: verdict(&candles).map(|(verdict, _)| verdict),
        day: trading_day(snapshot.candles.last()?.timestamp),
    })
}

/// Each stock's usual daily move, worked out once per trading day from the
/// days before it, so that a stock's limit stays the same all day.
#[derive(Default)]
struct UsualMoves {
    known: Mutex<HashMap<String, Usual>>,
}

struct Usual {
    /// When that day's trading began.
    open_at: i64,
    tried: Instant,
    /// Whether the prices could be loaded.
    loaded: bool,
    percent: Option<f64>,
}

impl UsualMoves {
    /// `None` when the stock is too new or its prices can't be loaded.
    fn get(&self, ticker: &str, open_at: i64) -> Option<f64> {
        if let Ok(known) = self.known.lock()
            && let Some(usual) = known.get(ticker)
            && usual.open_at == open_at
            && (usual.loaded || usual.tried.elapsed() < HISTORY_RETRY)
        {
            return usual.percent;
        }
        let candles = fetch_daily_candles(ticker).ok();
        let loaded = candles.is_some();
        let percent = candles.and_then(|mut candles| {
            candles.retain(|candle| candle.timestamp < open_at);
            quant::usual_move(&candles)
        });
        if let Ok(mut known) = self.known.lock() {
            let usual = Usual {
                open_at,
                tried: Instant::now(),
                loaded,
                percent,
            };
            known.insert(ticker.to_string(), usual);
        }
        percent
    }
}

/// Watches the list until `on_event` returns false. Give it a thread of its
/// own. A message on `wake` makes it look at once, after the list changed.
pub(crate) fn run(
    wake: Receiver<()>,
    send: bool,
    log: impl Fn(&str) + Clone + Send + 'static,
    on_event: impl Fn(WatchEvent) -> bool + Clone + Send + 'static,
) -> rusqlite::Result<()> {
    let fixed = moves::fixed_percent();
    let usual_moves = UsualMoves::default();
    let mut store = MoveStore::open_default()?;
    let (found, to_explain) = mpsc::channel();
    let explainer = Explainer {
        store: MoveStore::open_default()?,
        send,
        log: log.clone(),
        on_event: on_event.clone(),
        reported: String::new(),
    };
    thread::spawn(move || explainer.run(&to_explain));

    let mut shown: HashMap<String, StockMove> = HashMap::new();
    loop {
        let started = Instant::now();
        let tickers = load_list();
        let results = run_parallel(PARALLEL_QUOTES, tickers.len(), |index| {
            let ticker = &tickers[index];
            let snapshot = fetch_quote_live(ticker, CandleRange::Day, Purpose::Background)
                .map_err(|err| err.to_string())?;
            let usual = snapshot
                .candles
                .first()
                .and_then(|first| usual_moves.get(ticker, first.timestamp));
            Ok((snapshot, usual))
        });
        for (ticker, result) in tickers.iter().zip(results) {
            let quote = result
                .as_ref()
                .map_err(|err: &String| short_error(err))
                .and_then(|(snapshot, _)| {
                    watch_quote(snapshot).ok_or_else(|| "no price today".to_string())
                });
            let day = quote.as_ref().ok().map(|quote| quote.day.clone());
            if !on_event(WatchEvent::Quote {
                ticker: ticker.clone(),
                result: quote,
            }) {
                return Ok(());
            }
            let (Ok((snapshot, usual)), Some(day)) = (result, day) else {
                continue;
            };
            let outcome = check(&mut store, ticker, &day, &snapshot, (fixed, usual), &found)
                .and_then(|fresh| Ok((fresh, store.latest(ticker, &day)?)));
            match outcome {
                Ok((fresh, Some(stock_move))) if shown.get(ticker) != Some(&stock_move) => {
                    shown.insert(ticker.clone(), stock_move.clone());
                    let stock_move = Box::new(stock_move);
                    on_event(WatchEvent::Move { stock_move, fresh });
                }
                Ok(_) => {}
                Err(err) => log(&format!("watchlist: {ticker} could not be saved: {err}")),
            }
        }
        let wait = POLL_INTERVAL.saturating_sub(started.elapsed());
        if let Err(RecvTimeoutError::Disconnected) = wake.recv_timeout(wait) {
            return Ok(());
        }
        // Several quick changes need only one look.
        while wake.try_recv().is_ok() {}
    }
}

/// Saves a move, if there is a new one, and hands it on to be explained.
/// Returns whether one was found while the market is open.
fn check(
    store: &mut MoveStore,
    ticker: &str,
    day: &str,
    snapshot: &QuoteSnapshot,
    (fixed, usual): (Option<f64>, Option<f64>),
    found: &Sender<StockMove>,
) -> rusqlite::Result<bool> {
    let leverage = Fund::find(ticker).map_or(1.0, |fund| fund.leverage);
    let triggers = moves::triggers(snapshot, Limits::new(fixed, usual, leverage));
    let (Some(last), false) = (snapshot.candles.last(), triggers.is_empty()) else {
        return Ok(false);
    };
    let meta = &snapshot.meta;
    let (Some(price), Some(previous_close)) =
        (meta.regular_market_price, meta.chart_previous_close)
    else {
        return Ok(false);
    };
    let stock_move = StockMove {
        id: 0,
        ticker: ticker.to_string(),
        name: meta.long_name.clone().or_else(|| meta.short_name.clone()),
        day: day.to_string(),
        at: last.timestamp,
        price,
        previous_close,
        change_pct: (price / previous_close - 1.0) * 100.0,
        usual_pct: usual,
        currency: meta.currency.clone(),
        triggers: Vec::new(),
        open_at: snapshot.candles[0].timestamp,
        live: Utc::now().timestamp() - last.timestamp <= LIVE_SECONDS,
        market: None,
        holdings: None,
        checked: false,
        problem: None,
        cause: None,
    };
    let live = stock_move.live;
    let Some(stock_move) = store.claim(stock_move, &triggers)? else {
        return Ok(false);
    };
    let _ = found.send(stock_move);
    Ok(live)
}

struct Explainer<L, E> {
    store: MoveStore,
    send: bool,
    log: L,
    on_event: E,
    /// The last problem logged, so that a closed Docker is logged once.
    reported: String,
}

impl<L: Fn(&str), E: Fn(WatchEvent) -> bool> Explainer<L, E> {
    fn run(mut self, moves: &Receiver<StockMove>) {
        let mut last_recheck = Instant::now();
        loop {
            match moves.recv_timeout(Duration::from_secs(60)) {
                Ok(stock_move) => {
                    self.explain(stock_move, true);
                    // Everything that moved together goes in one message.
                    while let Ok(next) = moves.try_recv() {
                        self.explain(next, true);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            if last_recheck.elapsed() >= RECHECK {
                last_recheck = Instant::now();
                let since = Utc::now().timestamp() - RECHECK_FOR_SECONDS;
                for stock_move in self.store.unexplained(since).unwrap_or_default() {
                    self.explain(stock_move, false);
                }
            }
            if self.send {
                self.send_waiting();
            }
        }
    }

    fn explain(&mut self, mut stock_move: StockMove, queue: bool) {
        let found = match Fund::find(&stock_move.ticker) {
            Some(fund) => ensure_llm_ready(|_| {})
                .map_err(|err| err.to_string())
                .and_then(|()| {
                    let (holdings, found) = funds::explain(fund, &stock_move);
                    stock_move.holdings = holdings;
                    found
                }),
            None => find_cause(&stock_move),
        };
        match found {
            Ok(cause) => {
                stock_move.cause = cause;
                stock_move.problem = None;
            }
            Err(err) => stock_move.problem = Some(err),
        }
        if stock_move.market.is_none() {
            stock_move.market = market_moves();
        }
        stock_move.checked = true;
        (self.log)(&format!(
            "move: {} {:+.1}% ({}). {}",
            stock_move.ticker,
            stock_move.change_pct,
            stock_move.triggers.join("; "),
            stock_move.why(),
        ));
        let queue = queue && stock_move.live;
        if let Err(err) = self.store.update(&stock_move, queue) {
            (self.log)(&format!("move could not be saved: {err}"));
        }
        (self.on_event)(WatchEvent::Move {
            stock_move: Box::new(stock_move),
            fresh: false,
        });
    }

    fn send_waiting(&mut self) {
        let since = Utc::now().timestamp() - SEND_WITHIN_SECONDS;
        let waiting = self.store.waiting(since).unwrap_or_default();
        if waiting.is_empty() {
            return;
        }
        let sender = OpenClawSender::from_env().and_then(|sender| {
            sender.preflight()?;
            Ok(sender)
        });
        let sender = match sender {
            Ok(sender) => sender,
            Err(err) => {
                let err = err.to_string();
                if err != self.reported {
                    (self.log)(&format!("move alerts are waiting: {err}"));
                    self.reported = err;
                }
                return;
            }
        };
        self.reported.clear();
        // Marked before sending: a crash must not post the same move twice,
        // and another copy of Rominals may be about to send it.
        let texts: Vec<String> = waiting
            .iter()
            .filter(|stock_move| self.store.take(stock_move.id).unwrap_or(false))
            .map(StockMove::message)
            .collect();
        if texts.is_empty() {
            return;
        }
        match sender.send(&texts.join("\n\n")) {
            SendOutcome::Sent { .. } => {
                (self.log)(&format!("sent {} move(s) to WhatsApp", texts.len()));
            }
            SendOutcome::Failed { detail, .. } => {
                (self.log)(&format!(
                    "move send failed, not retried: {}",
                    detail.replace('\n', " | ")
                ));
            }
        }
    }
}

fn find_cause(stock_move: &StockMove) -> Result<Option<cause::Cause>, String> {
    ensure_llm_ready(|_| {}).map_err(|err| err.to_string())?;
    let shift = Shift {
        ticker: stock_move.ticker.clone(),
        name: stock_move.name.clone(),
        percent: stock_move.change_pct,
        from: cause::previous_close_time(stock_move.open_at),
        // For a recheck: later stories may be about this move too.
        until: Utc::now().timestamp(),
        anchor: stock_move.at,
        span: "since yesterday's close".to_string(),
    };
    let stories = News::default().stories(&shift, true);
    cause::find(&shift, stories)
}

/// How the whole market is doing, since that is often the reason.
fn market_moves() -> Option<String> {
    let parts: Vec<String> = [("^GSPC", "S&P 500"), ("^IXIC", "Nasdaq")]
        .into_iter()
        .filter_map(|(symbol, name)| {
            let snapshot = fetch_quote_live(symbol, CandleRange::Day, Purpose::Background).ok()?;
            let change = watch_quote(&snapshot)?.change_pct;
            Some(format!("{name} {change:+.1}%"))
        })
        .collect();
    (!parts.is_empty()).then(|| parts.join(", "))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) use super::store::tests::sample;

    /// Watches the saved list for one round and prints the moves and their
    /// messages; sends nothing. Use ROMINALS_MOVE_PERCENT to get some:
    /// `cargo test live_moves -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs the network and the local model"]
    fn live_moves() {
        let (_wake, woken) = mpsc::channel();
        let (tx, events) = mpsc::channel();
        thread::spawn(move || {
            run(
                woken,
                false,
                |line| println!("log: {line}"),
                move |event| tx.send(event).is_ok(),
            )
        });
        let end = Instant::now() + Duration::from_secs(50);
        while let Ok(event) = events.recv_timeout(end.saturating_duration_since(Instant::now())) {
            match event {
                WatchEvent::Quote { ticker, result } => println!("{ticker}: {result:?}"),
                WatchEvent::Move { stock_move, fresh } => {
                    println!("-- fresh: {fresh}\n{}", stock_move.message());
                }
            }
        }
    }

    /// Prints each stock's usual move and limit; saves and sends nothing:
    /// `cargo test live_limits -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs the network"]
    fn live_limits() {
        let usual_moves = UsualMoves::default();
        for ticker in load_list() {
            let snapshot =
                fetch_quote_live(&ticker, CandleRange::Day, Purpose::Background).unwrap();
            let open_at = snapshot.candles[0].timestamp;
            let usual = usual_moves.get(&ticker, open_at);
            assert_eq!(usual_moves.get(&ticker, open_at), usual);
            let leverage = Fund::find(&ticker).map_or(1.0, |fund| fund.leverage);
            let limits = Limits::new(None, usual, leverage);
            println!("{ticker}: usual {usual:.1?}, limit {:.1}%", limits.day);
        }
    }

    #[test]
    fn the_list_survives_a_save_and_skips_comments() {
        let dir = std::env::temp_dir().join(format!("rominals-watch-{}", std::process::id()));
        let path = dir.join("watchlist.txt");
        let list = ["NVDA", "SHOP.TO"].map(str::to_string);
        save_list_to(&path, &list).unwrap();
        save_list_to(&path, &list).unwrap();
        assert_eq!(parse_list(&std::fs::read_to_string(&path).unwrap()), list);
        assert_eq!(
            parse_list("# mine\namd # chips\n\nAMD, mu"),
            ["AMD", "MU"].map(str::to_string)
        );
        // An emptied list stays empty.
        save_list_to(&path, &[]).unwrap();
        assert!(parse_list(&std::fs::read_to_string(&path).unwrap()).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }
}
