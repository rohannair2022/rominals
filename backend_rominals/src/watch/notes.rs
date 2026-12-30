//! News notes on the price chart: finds the moves that stand out and the
//! story behind each. Moves without a convincing story get no note.

use super::cause::{self, Cause, News, Shift};
use crate::api::mlx::ensure_llm_ready;
use crate::api::yahoo::{Candle, CandleRange};
use crate::tui::candles::for_notes;
use chrono::Utc;
use std::collections::HashMap;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

/// Moves looked into on one chart.
const MAX_MOVES: usize = 5;
/// How many times the usual candle a move has to be.
const TIMES_USUAL: f64 = 3.0;
const GAP_SECONDS: i64 = 3 * 60 * 60;
const SESSION_SECONDS: i64 = 13 * 30 * 60;
/// Wire stories reach the news sites some minutes after the price moves.
const NEWS_DELAY_SECONDS: i64 = 20 * 60;
/// News for a recent move may still come out.
const RECENT_SECONDS: i64 = 2 * 60 * 60;
const TRY_AGAIN: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ChartNote {
    /// Start of the candle where the move began.
    pub(crate) timestamp: i64,
    pub(crate) percent: f64,
    pub(crate) cause: Cause,
}

pub(crate) struct NotesRequest {
    pub(crate) ticker: String,
    pub(crate) name: Option<String>,
    pub(crate) range: CandleRange,
    pub(crate) candles: Vec<Candle>,
    pub(crate) previous_close: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ChartMove {
    timestamp: i64,
    percent: f64,
    from: i64,
    until: i64,
}

/// The least change in percent that can stand out on a chart, and the length
/// of its candles. No notes on ALL: the news doesn't go back that far.
fn settings(range: CandleRange) -> Option<(f64, i64)> {
    match range {
        CandleRange::Day => Some((0.8, 5 * 60)),
        CandleRange::Week => Some((1.5, 30 * 60)),
        CandleRange::Month => Some((2.5, SESSION_SECONDS)),
        CandleRange::Year => Some((4.0, SESSION_SECONDS)),
        CandleRange::All => None,
    }
}

/// The moves that stand out, oldest first. Candles next to each other that go
/// the same way are one move.
fn find_moves(
    candles: &[Candle],
    range: CandleRange,
    previous_close: Option<f64>,
) -> Vec<ChartMove> {
    let (Some((least, length)), Some(candles)) = (settings(range), for_notes(candles, range))
    else {
        return Vec::new();
    };
    let changes: Vec<f64> = candles
        .iter()
        .enumerate()
        .map(|(index, candle)| {
            let before = match index {
                0 => previous_close.unwrap_or(candle.open),
                _ => candles[index - 1].close,
            };
            if before > 0.0 {
                (candle.close / before - 1.0) * 100.0
            } else {
                0.0
            }
        })
        .collect();
    let mut sizes: Vec<f64> = changes.iter().map(|change| change.abs()).collect();
    sizes.sort_by(f64::total_cmp);
    let usual = sizes.get(sizes.len() / 2).copied().unwrap_or(0.0);
    let limit = least.max(usual * TIMES_USUAL);

    let daily = length == SESSION_SECONDS;
    let mut moves: Vec<ChartMove> = Vec::new();
    let mut last_index = None;
    for (index, change) in changes.iter().enumerate() {
        if change.abs() < limit {
            continue;
        }
        let time = candles[index].timestamp;
        let until = time + length + NEWS_DELAY_SECONDS;
        let previous = index.checked_sub(1).map(|index| candles[index].timestamp);
        if let Some(last) = moves.last_mut()
            && last_index == previous.map(|_| index - 1)
            && last.percent.signum() == change.signum()
        {
            last.percent = ((1.0 + last.percent / 100.0) * (1.0 + change / 100.0) - 1.0) * 100.0;
            last.until = until;
        } else {
            let from = match previous {
                None => cause::previous_close_time(time),
                Some(previous) if daily => previous + SESSION_SECONDS,
                Some(previous) if time - previous > GAP_SECONDS => previous,
                Some(_) => time - 60 * 60,
            };
            moves.push(ChartMove {
                timestamp: time,
                percent: *change,
                from,
                until,
            });
        }
        last_index = Some(index);
    }
    moves.sort_by(|left, right| right.percent.abs().total_cmp(&left.percent.abs()));
    moves.truncate(MAX_MOVES);
    moves.sort_by_key(|found| found.timestamp);
    moves
}

type Key = (String, usize, i64);

/// Answers requests until the sender is gone; give it a thread of its own.
/// Only the newest request counts. `on_notes` gets the notes found so far
/// after each move, and returns false once nobody is listening.
pub(crate) fn run(
    requests: &Receiver<NotesRequest>,
    on_notes: impl Fn(&str, CandleRange, Vec<ChartNote>) -> bool,
) {
    let mut known: HashMap<Key, (Instant, Option<Cause>)> = HashMap::new();
    let mut next = None;
    loop {
        let Some(mut request) = next.take().or_else(|| requests.recv().ok()) else {
            return;
        };
        while let Ok(newer) = requests.try_recv() {
            request = newer;
        }
        let mut news = News::default();
        let mut notes = Vec::new();
        for found in find_moves(&request.candles, request.range, request.previous_close) {
            let key = (
                request.ticker.clone(),
                request.range.index(),
                found.timestamp,
            );
            let recent = Utc::now().timestamp() - found.timestamp < RECENT_SECONDS;
            let cause = match known.get(&key) {
                Some((checked, cause))
                    if cause.is_some() || !recent || checked.elapsed() < TRY_AGAIN =>
                {
                    cause.clone()
                }
                _ => match look_up(&request, &found, &mut news) {
                    Ok(cause) => {
                        known.insert(key, (Instant::now(), cause.clone()));
                        cause
                    }
                    // Without the model there are no notes; the next request
                    // tries again.
                    Err(_) => break,
                },
            };
            if let Some(cause) = cause {
                notes.push(ChartNote {
                    timestamp: found.timestamp,
                    percent: found.percent,
                    cause,
                });
                if !on_notes(&request.ticker, request.range, notes.clone()) {
                    return;
                }
            }
            // Don't finish a chart that is no longer on screen.
            if let Ok(newer) = requests.try_recv() {
                let same = newer.ticker == request.ticker && newer.range == request.range;
                next = Some(newer);
                if !same {
                    break;
                }
            }
        }
        // Also when there are none, to clear ones that no longer apply.
        if next.is_none() && !on_notes(&request.ticker, request.range, notes) {
            return;
        }
    }
}

fn look_up(
    request: &NotesRequest,
    found: &ChartMove,
    news: &mut News,
) -> Result<Option<Cause>, String> {
    ensure_llm_ready(|_| {}).map_err(|err| err.to_string())?;
    let shift = Shift {
        ticker: request.ticker.clone(),
        name: request.name.clone(),
        percent: found.percent,
        from: found.from,
        until: found.until,
        anchor: found.timestamp,
        span: match request.range {
            CandleRange::Day | CandleRange::Week => "within minutes",
            _ => "in a day",
        }
        .to_string(),
    };
    let stories = news.stories(&shift, false);
    cause::find(&shift, stories)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candles(closes: &[f64], step: i64) -> Vec<Candle> {
        closes
            .iter()
            .enumerate()
            .map(|(index, close)| Candle {
                // Thursday, 14:30 UTC.
                timestamp: 1_798_122_600 + index as i64 * step,
                open: *close,
                high: close + 0.01,
                low: close - 0.01,
                close: *close,
                volume: None,
            })
            .collect()
    }

    #[test]
    fn moves_that_stand_out_are_found_and_neighbours_joined() {
        let mut closes = vec![100.0; 20];
        // Two days down, a quiet stretch, then one up.
        closes.extend([94.0, 88.0, 88.0, 88.5, 88.0, 95.0, 95.0]);
        let day = 86_400;
        let daily = candles(&closes, day);
        let found = find_moves(&daily, CandleRange::Year, Some(100.0));
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].timestamp, daily[20].timestamp);
        assert!((found[0].percent + 12.0).abs() < 1e-9);
        // From the close before the first to just after the second.
        assert_eq!(found[0].from, daily[19].timestamp + SESSION_SECONDS);
        assert_eq!(
            found[0].until,
            daily[21].timestamp + SESSION_SECONDS + NEWS_DELAY_SECONDS
        );
        assert!(found[1].percent > 7.0);
        assert!(find_moves(&daily, CandleRange::All, None).is_empty());
    }

    #[test]
    fn a_jumpy_stock_needs_a_bigger_move() {
        let closes: Vec<f64> = (0..40)
            .map(|index| if index % 2 == 0 { 100.0 } else { 105.0 })
            .collect();
        assert!(find_moves(&candles(&closes, 86_400), CandleRange::Year, None).is_empty());
    }

    #[test]
    fn an_opening_gap_looks_at_the_news_since_the_last_close() {
        let minutes = candles(&[104.0; 60], 60);
        let found = find_moves(&minutes, CandleRange::Day, Some(100.0));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].timestamp, minutes[0].timestamp);
        assert_eq!(minutes[0].timestamp - found[0].from, 63_000);
        assert!(find_moves(&[], CandleRange::Day, None).is_empty());
    }

    /// Prints the notes for real charts:
    /// `cargo test live_notes -- --ignored --nocapture`.
    /// ROMINALS_TEST_TICKERS picks the stocks.
    #[test]
    #[ignore = "needs the network and the local model"]
    fn live_notes() {
        use crate::api::yahoo::fetch_quote_snapshot;
        let tickers =
            std::env::var("ROMINALS_TEST_TICKERS").unwrap_or_else(|_| "NVDA,MU".to_string());
        for ticker in tickers.split(',') {
            for range in [CandleRange::Day, CandleRange::Month, CandleRange::Year] {
                let snapshot = fetch_quote_snapshot(ticker, range).unwrap();
                let request = NotesRequest {
                    ticker: ticker.to_string(),
                    name: snapshot.meta.long_name.clone(),
                    range,
                    previous_close: snapshot.meta.chart_previous_close,
                    candles: snapshot.candles,
                };
                println!("== {ticker} {}", range.title_label());
                let mut news = News::default();
                for found in find_moves(&request.candles, range, request.previous_close) {
                    let time = chrono::DateTime::from_timestamp(found.timestamp, 0).unwrap();
                    print!("{} {:+.1}%  ", time.format("%Y-%m-%d %H:%M"), found.percent);
                    match look_up(&request, &found, &mut news) {
                        Ok(Some(cause)) => {
                            println!("{}: {}\n    {}", cause.source, cause.headline, cause.reason);
                        }
                        other => println!("{other:?}"),
                    }
                }
            }
        }
    }
}
