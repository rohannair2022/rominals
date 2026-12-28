//! Decides what counts as a massive move. No network and no clock here.

use crate::api::yahoo::{Candle, CandleRange, QuoteSnapshot};
use crate::env::env_value;
use crate::tui::candles::finished;
use crate::tui::indicators::latest_rsi;

/// For stocks with too little history to know their usual move.
const DEFAULT_DAY_PERCENT: f64 = 5.0;
/// How many times its usual daily move a stock has to make.
const TIMES_USUAL: f64 = 3.0;
/// Whatever is usual, smaller moves never count and bigger ones always do.
const SCALED_PERCENT: (f64, f64) = (2.0, 20.0);
const FAST_SECONDS: i64 = 15 * 60;
const RSI_HIGH: f64 = 80.0;
const RSI_LOW: f64 = 20.0;

/// The same limit for every stock, if the user has set one.
pub(super) fn fixed_percent() -> Option<f64> {
    env_value("ROMINALS_MOVE_PERCENT")
        .and_then(|raw| raw.trim_end_matches('%').parse().ok())
        .filter(|percent| (1.0..=50.0).contains(percent))
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Limits {
    /// Change since the last close, in percent, that counts as massive. Each
    /// further multiple of it counts again.
    pub(super) day: f64,
}

impl Limits {
    /// `fixed` is the user's own limit. `usual` is the stock's usual daily
    /// move, which already includes a fund's `leverage`.
    pub(super) fn new(fixed: Option<f64>, usual: Option<f64>, leverage: f64) -> Self {
        let day = match (fixed, usual) {
            (Some(fixed), _) => fixed * leverage,
            (None, Some(usual)) => (usual * TIMES_USUAL).clamp(SCALED_PERCENT.0, SCALED_PERCENT.1),
            (None, None) => DEFAULT_DAY_PERCENT * leverage,
        };
        Self { day }
    }

    /// Change within `FAST_SECONDS` that counts.
    fn fast(self) -> f64 {
        self.day * 0.6
    }

    /// Technical signals only count on a day with at least this change; on
    /// quiet days they are noise.
    fn technical(self) -> f64 {
        self.day * 0.5
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Trigger {
    /// Counts once a day, unless `level` goes up.
    pub(super) kind: String,
    pub(super) level: i64,
    /// The change over the day, which is reported whatever came before it.
    pub(super) main: bool,
    pub(super) text: String,
}

pub(super) fn triggers(snapshot: &QuoteSnapshot, limits: Limits) -> Vec<Trigger> {
    let meta = &snapshot.meta;
    let (Some(price), Some(previous), Some(last)) = (
        meta.regular_market_price,
        meta.chart_previous_close.filter(|close| *close > 0.0),
        snapshot.candles.last(),
    ) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    let mut add = |kind: String, level: i64, main: bool, text: String| {
        found.push(Trigger {
            kind,
            level,
            main,
            text,
        });
    };
    let way = |change: f64| if change < 0.0 { "down" } else { "up" };

    let change = (price / previous - 1.0) * 100.0;
    let level = (change.abs() / limits.day) as i64;
    if level > 0 {
        let text = format!("{} {:.1}% today", way(change), change.abs());
        add(way(change).to_string(), level, true, text);
    }

    if let Some(before) = price_before(&snapshot.candles, last.timestamp - FAST_SECONDS) {
        let fast = (price / before - 1.0) * 100.0;
        if fast.abs() >= limits.fast() {
            // By the hour, so that a second plunge later on counts again.
            let kind = format!("fast {} {}", way(fast), last.timestamp / 3600);
            let text = format!("{} {:.1}% in 15 minutes", way(fast), fast.abs());
            add(kind, 1, false, text);
        }
    }

    if change.abs() >= limits.technical() {
        // Yahoo's yearly high and low include today.
        let reached = |today: Option<f64>, year: Option<f64>, high: bool| match (today, year) {
            (Some(today), Some(year)) if high => today >= year,
            (Some(today), Some(year)) => today <= year,
            _ => false,
        };
        let (high, low) = (meta.regular_market_day_high, meta.regular_market_day_low);
        if change > 0.0 && reached(high, meta.fifty_two_week_high, true) {
            add("52w high".into(), 1, false, "new 52-week high".into());
        }
        if change < 0.0 && reached(low, meta.fifty_two_week_low, false) {
            add("52w low".into(), 1, false, "new 52-week low".into());
        }
        let candles = finished(&snapshot.candles, CandleRange::Day).unwrap_or_default();
        match latest_rsi(&candles) {
            Some(rsi) if rsi >= RSI_HIGH => {
                let text = format!("RSI {rsi:.0}, overbought");
                add("rsi high".into(), 1, false, text);
            }
            Some(rsi) if rsi <= RSI_LOW => {
                let text = format!("RSI {rsi:.0}, oversold");
                add("rsi low".into(), 1, false, text);
            }
            _ => {}
        }
    }
    found
}

/// The close at `time`, if there was trading shortly before it.
fn price_before(candles: &[Candle], time: i64) -> Option<f64> {
    candles
        .iter()
        .rev()
        .find(|candle| candle.timestamp <= time)
        .filter(|candle| candle.timestamp > time - 10 * 60 && candle.close > 0.0)
        .map(|candle| candle.close)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::api::yahoo::Meta;

    /// One candle a minute; the previous close is 100.
    pub(in crate::watch) fn snapshot(closes: &[f64]) -> QuoteSnapshot {
        let candles: Vec<Candle> = closes
            .iter()
            .enumerate()
            .map(|(index, close)| Candle {
                timestamp: 1_797_949_800 + index as i64 * 60,
                open: *close,
                high: *close,
                low: *close,
                close: *close,
                volume: None,
            })
            .collect();
        QuoteSnapshot {
            meta: Meta {
                symbol: "TEST".to_string(),
                regular_market_price: closes.last().copied(),
                chart_previous_close: Some(100.0),
                ..Meta::default()
            },
            candles,
        }
    }

    fn kinds(snapshot: &QuoteSnapshot) -> Vec<(String, i64)> {
        triggers(snapshot, Limits { day: 5.0 })
            .into_iter()
            .map(|trigger| {
                let kind = trigger.kind.trim_end_matches(|c: char| c.is_ascii_digit());
                (kind.trim().to_string(), trigger.level)
            })
            .collect()
    }

    #[test]
    fn limits_follow_the_stock_unless_the_user_sets_one() {
        let day = |fixed, usual, leverage| Limits::new(fixed, usual, leverage).day;
        assert_eq!(day(None, Some(1.5), 1.0), 4.5);
        // The usual move of a leveraged fund is already three times as big.
        assert_eq!(day(None, Some(4.0), 3.0), 12.0);
        assert_eq!(day(None, Some(0.3), 1.0), 2.0);
        assert_eq!(day(None, Some(12.0), 3.0), 20.0);
        assert_eq!(day(None, None, 3.0), 15.0);
        assert_eq!(day(Some(4.0), Some(1.5), 3.0), 12.0);
    }

    #[test]
    fn day_moves_count_from_the_limit_and_again_at_each_multiple() {
        assert!(kinds(&snapshot(&[104.9])).is_empty());
        assert_eq!(kinds(&snapshot(&[105.1])), [("up".to_string(), 1)]);
        assert_eq!(kinds(&snapshot(&[88.0])), [("down".to_string(), 2)]);
        assert!(triggers(&snapshot(&[]), Limits { day: 5.0 }).is_empty());
    }

    #[test]
    fn a_plunge_within_minutes_counts_on_an_otherwise_flat_day() {
        let mut closes = vec![102.0; 30];
        closes.extend([101.0, 98.5]);
        assert_eq!(kinds(&snapshot(&closes)), [("fast down".to_string(), 1)]);
        // The same fall over the whole session does not.
        let slow: Vec<f64> = (0..120)
            .map(|minute| 102.0 - f64::from(minute) * 0.03)
            .collect();
        assert!(kinds(&snapshot(&slow)).is_empty());
    }

    #[test]
    fn technical_signals_need_a_big_day() {
        let with_high = |price: f64| {
            let mut snapshot = snapshot(&[price]);
            snapshot.meta.regular_market_day_high = Some(price);
            snapshot.meta.fifty_two_week_high = Some(price);
            kinds(&snapshot)
        };
        assert!(with_high(101.0).is_empty());
        assert_eq!(with_high(103.0), [("52w high".to_string(), 1)]);

        // A steady climb of 4%: no big day move, but overbought.
        let climb: Vec<f64> = (0..200)
            .map(|minute| 100.0 + f64::from(minute) * 0.02)
            .collect();
        assert_eq!(kinds(&snapshot(&climb)), [("rsi high".to_string(), 1)]);
    }
}
