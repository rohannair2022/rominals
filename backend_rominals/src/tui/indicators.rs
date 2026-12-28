//! Technical indicators, worked out here from the closing prices of the
//! candles on screen. Every function returns one value per price, `None`
//! until there are enough prices.

use super::theme;
use crate::api::yahoo::Candle;
use ratatui::style::Color;

pub(super) const FAST: usize = 9;
pub(super) const SLOW: usize = 21;
const BAND_PERIOD: usize = 20;
const BAND_WIDTH: f64 = 2.0;
const RSI_PERIOD: usize = 14;
const MACD_FAST: usize = 12;
const MACD_SLOW: usize = 26;
const MACD_SIGNAL: usize = 9;

type Series = Vec<Option<f64>>;

/// Which lines the price chart shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Overlay {
    #[default]
    Averages,
    Bands,
    Kalman,
    Off,
}

impl Overlay {
    pub(crate) fn next(self) -> Self {
        match self {
            Self::Averages => Self::Bands,
            Self::Bands => Self::Kalman,
            Self::Kalman => Self::Off,
            Self::Off => Self::Averages,
        }
    }
}

/// One line on the price chart.
pub(super) struct Curve {
    pub(super) name: String,
    pub(super) color: Color,
    pub(super) values: Series,
}

impl Curve {
    pub(super) fn latest(&self) -> Option<f64> {
        self.values.last().copied().flatten()
    }
}

/// The MACD line and its signal line, at the newest candle.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Macd {
    pub(crate) line: f64,
    pub(crate) signal: f64,
}

pub(super) fn curves(candles: &[Candle], overlay: Overlay) -> Vec<Curve> {
    let closes = closes(candles);
    let curve = |name: String, color, values| Curve {
        name,
        color,
        values,
    };
    match overlay {
        Overlay::Averages => vec![
            curve(format!("EMA{FAST}"), theme::CYAN, ema(&closes, FAST)),
            curve(format!("EMA{SLOW}"), theme::MAGENTA, ema(&closes, SLOW)),
        ],
        Overlay::Bands => {
            let (upper, middle, lower) = bollinger(&closes);
            vec![
                curve("BB HIGH".to_string(), theme::CYAN, upper),
                curve("MID".to_string(), theme::MAGENTA, middle),
                curve("LOW".to_string(), theme::CYAN, lower),
            ]
        }
        Overlay::Kalman => vec![curve("KALMAN".to_string(), theme::CYAN, kalman(candles))],
        Overlay::Off => Vec::new(),
    }
}

fn closes(candles: &[Candle]) -> Vec<f64> {
    candles.iter().map(|candle| candle.close).collect()
}

fn mean(values: &[f64]) -> f64 {
    values.iter().sum::<f64>() / values.len() as f64
}

/// Exponential moving average, started from the simple average.
fn ema(prices: &[f64], period: usize) -> Series {
    let mut result = vec![None; prices.len()];
    if period == 0 || prices.len() < period {
        return result;
    }
    let weight = 2.0 / (period as f64 + 1.0);
    let mut average = mean(&prices[..period]);
    result[period - 1] = Some(average);
    for index in period..prices.len() {
        average += (prices[index] - average) * weight;
        result[index] = Some(average);
    }
    result
}

/// Kalman filter: the price under the noise. Each close moves the estimate by
/// a gain that depends on the candle: long wicks for this chart mean a noisy
/// price, which counts for less. On ordinary candles it is about as quick as
/// EMA 9. It only looks back, so past values never change.
///
/// On daily candles it is no better than that: an average of equal lag was
/// nearer to the next close on 63 stocks and wobbled half as much
/// (`eval_kalman`). Big moves leave long wicks too, and it doubts them.
fn kalman(candles: &[Candle]) -> Series {
    kalman_steps(candles, KALMAN_NOISE)
        .map(|step| Some(step.estimate))
        .collect()
}

/// Noise of an ordinary candle, against how far the real price drifts in one.
/// This gives a gain of 0.2.
pub(crate) const KALMAN_NOISE: f64 = 20.0;

/// The Kalman line after one candle.
#[derive(Clone, Copy, Debug)]
// Only `quant::compare` reads the gain and the expected surprise.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct KalmanStep {
    pub(crate) estimate: f64,
    /// How much of the surprise in this close was believed.
    pub(crate) gain: f64,
    /// How large that surprise was expected to be, against the drift.
    pub(crate) expected: f64,
}

pub(crate) fn kalman_steps(candles: &[Candle], noise: f64) -> impl Iterator<Item = KalmanStep> {
    let wick = |candle: &Candle| (candle.high - candle.low) - (candle.close - candle.open).abs();
    let mut estimate = candles.first().map_or(0.0, |first| first.close);
    let mut doubt = noise;
    let mut wicks = 0.0;
    candles.iter().enumerate().map(move |(index, candle)| {
        wicks += wick(candle);
        let usual = wicks / (index + 1) as f64;
        let ratio = if usual > f64::EPSILON {
            wick(candle) / usual
        } else {
            1.0
        };
        let noise = noise * ratio.powi(2).clamp(0.25, 16.0);
        doubt += 1.0;
        let expected = doubt + noise;
        let gain = doubt / expected;
        estimate += gain * (candle.close - estimate);
        doubt *= 1.0 - gain;
        KalmanStep {
            estimate,
            gain,
            expected,
        }
    })
}

/// Upper, middle and lower Bollinger Bands.
fn bollinger(prices: &[f64]) -> (Series, Series, Series) {
    let empty = vec![None; prices.len()];
    let (mut upper, mut middle, mut lower) = (empty.clone(), empty.clone(), empty);
    for (start, window) in prices.windows(BAND_PERIOD).enumerate() {
        let average = mean(window);
        let variance = window
            .iter()
            .map(|price| (price - average).powi(2))
            .sum::<f64>()
            / BAND_PERIOD as f64;
        let distance = variance.sqrt() * BAND_WIDTH;
        let index = start + BAND_PERIOD - 1;
        upper[index] = Some(average + distance);
        middle[index] = Some(average);
        lower[index] = Some(average - distance);
    }
    (upper, middle, lower)
}

/// What the indicators say together about the newest candle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    Good,
    Bad,
    Mixed,
}

/// Good when the trend and MACD both point up and RSI is not overbought, bad
/// when both point down and it is not oversold, otherwise mixed. Comes with
/// the reasons; `None` until there are enough candles.
pub(crate) fn verdict(candles: &[Candle]) -> Option<(Verdict, String)> {
    let closes = closes(candles);
    let latest = |period| ema(&closes, period).last().copied().flatten();
    let trend_up = latest(FAST)? > latest(SLOW)?;
    let macd = latest_macd(candles)?;
    let macd_up = macd.line > macd.signal;
    let rsi = latest_rsi(candles)?;

    let verdict = match (trend_up, macd_up) {
        (true, true) if rsi < 70.0 => Verdict::Good,
        (false, false) if rsi > 30.0 => Verdict::Bad,
        _ => Verdict::Mixed,
    };
    let mut reasons = format!(
        "trend {}, momentum {}",
        if trend_up { "up" } else { "down" },
        if macd_up { "up" } else { "down" }
    );
    if rsi >= 70.0 {
        reasons.push_str(", overbought");
    } else if rsi <= 30.0 {
        reasons.push_str(", oversold");
    }
    Some((verdict, reasons))
}

/// A moment when the indicators lined up for a rise. It means "look now",
/// not "buy": in tests on daily and shorter candles these did no better than
/// chance (`evalstats::evidence_for`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct EntrySetup {
    pub(crate) timestamp: i64,
    pub(crate) price: f64,
}

/// How many finished candles a setup stays on screen for.
const SETUP_CANDLES: usize = 5;

/// The newest recent setup that still holds: MACD crossed above its signal
/// while EMA 9 was above EMA 21, the price above EMA 9 and RSI from 40 to 70.
/// It ends early if the trend or MACD turns down.
pub(crate) fn entry_setup(finished: &[Candle]) -> Option<EntrySetup> {
    let rising = |count: usize| {
        let candles = &finished[..count];
        let closes = closes(candles);
        let latest = |period| ema(&closes, period).last().copied().flatten();
        let (fast, slow) = (latest(FAST)?, latest(SLOW)?);
        let macd = latest_macd(candles)?;
        Some((fast, fast > slow, macd.line > macd.signal))
    };
    let (_, trend_up, macd_up) = rising(finished.len())?;
    if !trend_up || !macd_up {
        return None;
    }
    let oldest = finished.len().saturating_sub(SETUP_CANDLES) + 1;
    (oldest.max(2)..=finished.len()).rev().find_map(|count| {
        let candle = finished[count - 1];
        let (fast, trend_up, macd_up) = rising(count)?;
        let (_, _, macd_was_up) = rising(count - 1)?;
        let rsi = latest_rsi(&finished[..count])?;
        let fits = trend_up
            && macd_up
            && !macd_was_up
            && candle.close > fast
            && (40.0..70.0).contains(&rsi);
        fits.then_some(EntrySetup {
            timestamp: candle.timestamp,
            price: candle.close,
        })
    })
}

/// The newest RSI, with Wilder's smoothing. 50 when the price has not moved.
pub(crate) fn latest_rsi(candles: &[Candle]) -> Option<f64> {
    let closes = closes(candles);
    if closes.len() <= RSI_PERIOD {
        return None;
    }
    let changes: Vec<f64> = closes.windows(2).map(|pair| pair[1] - pair[0]).collect();
    let period = RSI_PERIOD as f64;
    let (first, rest) = changes.split_at(RSI_PERIOD);
    let mut gain = first.iter().map(|change| change.max(0.0)).sum::<f64>() / period;
    let mut loss = first.iter().map(|change| (-change).max(0.0)).sum::<f64>() / period;
    for change in rest {
        gain = (gain * (period - 1.0) + change.max(0.0)) / period;
        loss = (loss * (period - 1.0) + (-change).max(0.0)) / period;
    }
    if gain + loss <= f64::EPSILON {
        return Some(50.0);
    }
    Some(100.0 * gain / (gain + loss))
}

pub(crate) fn latest_macd(candles: &[Candle]) -> Option<Macd> {
    let closes = closes(candles);
    let line: Vec<f64> = ema(&closes, MACD_FAST)
        .into_iter()
        .zip(ema(&closes, MACD_SLOW))
        .filter_map(|(fast, slow)| Some(fast? - slow?))
        .collect();
    let signal = ema(&line, MACD_SIGNAL).last().copied().flatten()?;
    Some(Macd {
        line: *line.last()?,
        signal,
    })
}

/// 80 closes that climb, dip and recover, with one setup at the 70th.
#[cfg(test)]
pub(super) fn dip_and_recovery() -> Vec<f64> {
    let steps = [(49, 0.1), (10, -0.2), (20, 0.1)];
    let mut closes = vec![100.0];
    for (count, step) in steps {
        for _ in 0..count {
            closes.push(closes[closes.len() - 1] + step);
        }
    }
    closes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candles(closes: &[f64]) -> Vec<Candle> {
        closes
            .iter()
            .enumerate()
            .map(|(index, close)| Candle {
                timestamp: index as i64 * 60,
                open: *close,
                high: *close,
                low: *close,
                close: *close,
                volume: None,
            })
            .collect()
    }

    #[test]
    fn kalman_follows_the_price_but_trusts_long_wicks_less() {
        let mut closes = vec![100.0; 30];
        closes.push(110.0);
        let mut chart = candles(&closes);
        for candle in &mut chart {
            candle.high += 0.5;
            candle.low -= 0.5;
        }
        let last = |chart: &[Candle]| kalman(chart).last().copied().flatten().unwrap();
        let ordinary = last(&chart);
        assert!((101.5..102.5).contains(&ordinary), "{ordinary}");
        chart[30].high += 5.0;
        assert!(last(&chart) < ordinary - 0.5);
        // Later candles don't change earlier values.
        assert_eq!(kalman(&chart)[..20], kalman(&chart[..20]));
        assert!(kalman(&[]).is_empty());
    }

    #[test]
    fn ema_starts_from_the_simple_average() {
        assert_eq!(
            ema(&[1.0, 2.0, 3.0, 4.0, 5.0], 3),
            [None, None, Some(2.0), Some(3.0), Some(4.0)]
        );
        assert_eq!(ema(&[1.0, 2.0], 3), [None, None]);
    }

    #[test]
    fn bands_sit_two_deviations_from_the_average() {
        let prices: Vec<f64> = (0..20)
            .map(|i| if i % 2 == 0 { 9.0 } else { 11.0 })
            .collect();
        let (upper, middle, lower) = bollinger(&prices);
        assert_eq!(upper[18], None);
        assert_eq!(
            (upper[19], middle[19], lower[19]),
            (Some(12.0), Some(10.0), Some(8.0))
        );
    }

    #[test]
    fn verdict_needs_trend_momentum_and_rsi_to_agree() {
        let up = dip_and_recovery();
        let down: Vec<f64> = up.iter().map(|close| 200.0 - close).collect();
        let at = |closes: &[f64], count: usize| verdict(&candles(&closes[..count]));
        let expect = |kind, text: &str| Some((kind, text.to_string()));

        assert_eq!(at(&up, 33), None);
        assert_eq!(at(&up, 70), expect(Verdict::Good, "trend up, momentum up"));
        assert_eq!(
            at(&down, 70),
            expect(Verdict::Bad, "trend down, momentum down")
        );
        // Early in the dip: still an uptrend, but losing momentum.
        assert_eq!(
            at(&up, 53),
            expect(Verdict::Mixed, "trend up, momentum down")
        );

        // A faster and faster climb agrees on direction but is overbought.
        let steep: Vec<f64> = (0..60).map(|i| 100.0 + f64::from(i * i) * 0.01).collect();
        assert_eq!(
            at(&steep, 60),
            expect(Verdict::Mixed, "trend up, momentum up, overbought")
        );
    }

    #[test]
    fn a_setup_appears_when_a_dip_recovers_then_expires() {
        let all = candles(&dip_and_recovery());
        for count in 0..=all.len() {
            let shown = (70..70 + SETUP_CANDLES).contains(&count);
            let expected = shown.then(|| EntrySetup {
                timestamp: all[69].timestamp,
                price: all[69].close,
            });
            assert_eq!(entry_setup(&all[..count]), expected, "{count} candles");
        }

        // A crash ends it at once.
        let mut crashed = all[..70].to_vec();
        crashed.extend(candles(&[90.0]));
        assert_eq!(entry_setup(&crashed), None);
    }

    /// The widely published 14-day worked example (StockCharts).
    #[test]
    fn rsi_matches_a_published_example() {
        let closes = [
            44.3389, 44.0902, 44.1497, 43.6124, 44.3278, 44.8264, 45.0955, 45.4245, 45.8433,
            46.0826, 45.8931, 46.0328, 45.6140, 46.2820, 46.2820, 46.0028, 46.0328,
        ];
        let at = |count: usize| latest_rsi(&candles(&closes[..count]));
        assert_eq!(at(14), None);
        for (count, expected) in [(15, 70.53), (16, 66.32), (17, 66.55)] {
            assert!((at(count).unwrap() - expected).abs() < 0.02);
        }
    }

    #[test]
    fn rsi_handles_one_way_and_flat_prices() {
        let rising: Vec<f64> = (0..30).map(f64::from).collect();
        let falling: Vec<f64> = rising.iter().rev().copied().collect();
        assert_eq!(latest_rsi(&candles(&rising)), Some(100.0));
        assert_eq!(latest_rsi(&candles(&falling)), Some(0.0));
        assert_eq!(latest_rsi(&candles(&[5.0; 30])), Some(50.0));
    }

    #[test]
    fn macd_needs_34_prices_and_follows_the_trend() {
        let rising: Vec<f64> = (0..40).map(f64::from).collect();
        assert_eq!(latest_macd(&candles(&rising[..33])), None);
        // On a straight line each average lags by (period - 1) / 2.
        let macd = latest_macd(&candles(&rising)).unwrap();
        assert!((macd.line - 7.0).abs() < 1e-9 && (macd.signal - 7.0).abs() < 1e-9);
    }
}
