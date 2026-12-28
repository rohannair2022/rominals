//! Statistics on a stock's daily prices: how big a normal move is (GARCH and
//! daily ranges), whether the market in it is calm or volatile (hidden Markov
//! model), where the price could be in a week (Monte Carlo) and how often a
//! chart verdict was followed by a rise (Bayes). The fifth one, the Kalman
//! line, is drawn on the chart and lives in `tui::indicators`.
//!
//! None of these say which way the price will go. No network and no clock here.

use crate::api::yahoo::Candle;
use crate::risk::garman_klass;
use crate::tui::indicators::{Verdict, verdict};

#[cfg(test)]
mod compare;

/// Fewer daily changes than this are too few to fit anything to.
const MIN_RETURNS: usize = 120;
/// Trading days the price range looks ahead.
pub(crate) const RANGE_DAYS: usize = 5;
const YEAR_DAYS: usize = 252;
const PATHS: usize = 5_000;
/// Candles the daily verdict is worked out from.
const VERDICT_CANDLES: usize = 120;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Outlook {
    /// One standard deviation of the next day's change, in percent.
    pub(crate) usual_move: f64,
    /// `None` when the two regimes are too alike to tell apart.
    pub(crate) regime: Option<Regime>,
    /// Where 90% of the simulated prices end after `RANGE_DAYS`.
    pub(crate) range: (f64, f64),
    pub(crate) odds: Option<Odds>,
}

impl Outlook {
    /// From finished daily candles, oldest first.
    pub(crate) fn new(candles: &[Candle]) -> Option<Self> {
        let returns = returns(candles);
        let garch = Garch::fit(&returns)?;
        Some(Self {
            usual_move: next_move(&garch, candles),
            regime: Regime::detect(&returns),
            range: garch.range(candles.last()?.close),
            odds: Odds::after_latest(candles),
        })
    }
}

/// Only the price range of `Outlook`, for measuring how often it holds.
#[cfg(test)]
pub(crate) fn price_range(candles: &[Candle]) -> Option<(f64, f64)> {
    Some(Garch::fit(&returns(candles))?.range(candles.last()?.close))
}

/// The usual size of a day's change in percent, from finished daily candles.
pub(crate) fn usual_move(candles: &[Candle]) -> Option<f64> {
    Garch::fit(&returns(candles)).map(|garch| next_move(&garch, candles))
}

/// Days of prices `from_ranges` needs: two years. It was measured on five.
const RANGE_HISTORY: usize = 504;

/// The average of GARCH's variance and the one from daily ranges, as a move.
/// Together they were closer than either alone on 63 stocks over ten years
/// (`eval_volatility`). Just GARCH for a short history.
fn next_move(garch: &Garch, candles: &[Candle]) -> f64 {
    let shown = garch.next_variance;
    match from_ranges(candles, 1) {
        Some(ranges) if candles.len() >= RANGE_HISTORY => ((shown + ranges) / 2.0).sqrt(),
        _ => shown.sqrt(),
    }
}

/// Changes less their mean, and their variance.
fn centred(returns: &[f64]) -> (Vec<f64>, f64) {
    let average = mean(returns);
    let changes: Vec<f64> = returns.iter().map(|r| r - average).collect();
    let squares: Vec<f64> = changes.iter().map(|c| c * c).collect();
    let long_run = mean(&squares);
    (changes, long_run)
}

/// Corsi's HAR: the variance of the next `ahead` days together, from the last
/// day's, week's and month's. A day's variance is its high-low range (Garman
/// and Klass) and its overnight move, which say more than its close alone.
fn from_ranges(candles: &[Candle], ahead: usize) -> Option<f64> {
    if candles.len() < MIN_RETURNS || candles.iter().any(|c| c.close <= 0.0 || c.open <= 0.0) {
        return None;
    }
    let days: Vec<f64> = candles
        .windows(2)
        .map(|pair| {
            let night = (pair[1].open / pair[0].close).ln();
            // A high under the close can't be used, but the close can.
            let session = garman_klass(&pair[1..])
                .unwrap_or_else(|| (pair[1].close / pair[1].open).ln().powi(2));
            (session + night * night) * 1e4
        })
        .collect();
    let mut sums = vec![0.0];
    for day in &days {
        sums.push(sums[sums.len() - 1] + day);
    }
    let average = |end: usize, count: usize| (sums[end] - sums[end - count]) / count as f64;
    let look = |end: usize| [1.0, average(end, 1), average(end, 5), average(end, 22)];
    let rows: Vec<_> = (22..=days.len() - ahead)
        .map(|end| (look(end), sums[end + ahead] - sums[end]))
        .collect();
    let line = least_squares(&rows)?;
    let guess: f64 = line.iter().zip(look(days.len())).map(|(a, b)| a * b).sum();
    // Ranges come out smaller than changes from close to close.
    let (_, long_run) = centred(&returns(candles));
    let scaled = guess * long_run / mean(&days);
    scaled
        .is_finite()
        .then(|| scaled.max(0.1 * long_run * ahead as f64))
}

/// Least squares with a constant, by elimination. `None` when it can't tell.
fn least_squares(rows: &[([f64; 4], f64)]) -> Option<[f64; 4]> {
    let mut table = [[0.0; 5]; 4];
    for (x, y) in rows {
        for (a, line) in table.iter_mut().enumerate() {
            for (cell, b) in line.iter_mut().zip(x) {
                *cell += x[a] * b;
            }
            line[4] += x[a] * y;
        }
    }
    for column in 0..4 {
        let pivot = (column..4)
            .max_by(|a, b| table[*a][column].abs().total_cmp(&table[*b][column].abs()))?;
        table.swap(column, pivot);
        let top = table[column];
        if top[column].abs() < 1e-12 {
            return None;
        }
        for (row, line) in table.iter_mut().enumerate() {
            if row != column {
                let times = line[column] / top[column];
                for (cell, above) in line.iter_mut().zip(top) {
                    *cell -= times * above;
                }
            }
        }
    }
    Some([0, 1, 2, 3].map(|i| table[i][4] / table[i][i]))
}

/// One standard deviation of a year's change in percent, from the last year.
pub(crate) fn yearly_move(candles: &[Candle]) -> Option<f64> {
    let returns = returns(candles);
    let recent = &returns[returns.len().saturating_sub(YEAR_DAYS)..];
    if recent.len() < MIN_RETURNS {
        return None;
    }
    let average = mean(recent);
    let squares: Vec<f64> = recent.iter().map(|r| (r - average).powi(2)).collect();
    Some((mean(&squares) * YEAR_DAYS as f64).sqrt())
}

/// Daily changes in percent, as logarithms so that they add up.
fn returns(candles: &[Candle]) -> Vec<f64> {
    candles
        .windows(2)
        .filter(|pair| pair[0].close > 0.0 && pair[1].close > 0.0)
        .map(|pair| (pair[1].close / pair[0].close).ln() * 100.0)
        .collect()
}

fn mean(values: &[f64]) -> f64 {
    values.iter().sum::<f64>() / values.len() as f64
}

/// GARCH(1,1): tomorrow's variance is `omega + alpha * change² + beta *
/// today's variance`.
struct Garch {
    omega: f64,
    alpha: f64,
    beta: f64,
    next_variance: f64,
    /// Past changes divided by the move expected that day.
    surprises: Vec<f64>,
}

impl Garch {
    /// The most likely `alpha` and `beta` on a grid. `omega` follows from the
    /// long-run variance.
    fn fit(returns: &[f64]) -> Option<Self> {
        if returns.len() < MIN_RETURNS {
            return None;
        }
        let (changes, long_run) = centred(returns);
        if !long_run.is_finite() || long_run <= 1e-8 {
            return None;
        }
        let mut best = (f64::INFINITY, 0.0, 0.0);
        for persistence in [
            0.5, 0.7, 0.8, 0.85, 0.9, 0.93, 0.95, 0.97, 0.98, 0.99, 0.995,
        ] {
            for step in 0..=15 {
                let alpha = f64::from(step) * 0.02;
                let beta = persistence - alpha;
                let cost = Self::cost(&changes, long_run, alpha, beta);
                if cost < best.0 {
                    best = (cost, alpha, beta);
                }
            }
        }
        Some(Self::with(&changes, long_run, best.1, best.2))
    }

    /// How badly the parameters explain the changes: minus twice the
    /// likelihood, less a constant.
    fn cost(changes: &[f64], long_run: f64, alpha: f64, beta: f64) -> f64 {
        let omega = long_run * (1.0 - alpha - beta);
        let mut variance = long_run;
        let mut cost = 0.0;
        for change in changes {
            cost += variance.ln() + change * change / variance;
            variance = omega + alpha * change * change + beta * variance;
        }
        cost
    }

    fn with(changes: &[f64], long_run: f64, alpha: f64, beta: f64) -> Self {
        let omega = long_run * (1.0 - alpha - beta);
        let mut next_variance = long_run;
        let surprises = changes
            .iter()
            .map(|change| {
                let surprise = change / next_variance.sqrt();
                next_variance = omega + alpha * change * change + beta * next_variance;
                surprise
            })
            .collect();
        Self {
            omega,
            alpha,
            beta,
            next_variance,
            surprises,
        }
    }

    /// Variance of the next `ahead` days together.
    #[cfg(test)]
    fn total(&self, ahead: usize) -> f64 {
        let (mut variance, mut total) = (self.next_variance, 0.0);
        for _ in 0..ahead {
            total += variance;
            variance = self.omega + (self.alpha + self.beta) * variance;
        }
        total
    }

    /// Monte Carlo: plays the next days many times, each day with a surprise
    /// drawn from the stock's own past, and keeps the middle 90%. No trend is
    /// assumed. The draws are the same each time, so the range doesn't flicker.
    fn range(&self, price: f64) -> (f64, f64) {
        let mut random = Random(0x5eed);
        let mut ends: Vec<f64> = (0..PATHS)
            .map(|_| {
                let mut variance = self.next_variance;
                let mut total = 0.0;
                for _ in 0..RANGE_DAYS {
                    let change = random.pick(&self.surprises) * variance.sqrt();
                    total += change;
                    variance = self.omega + self.alpha * change * change + self.beta * variance;
                }
                total
            })
            .collect();
        ends.sort_by(f64::total_cmp);
        let at = |share: f64| price * (ends[(share * PATHS as f64) as usize] / 100.0).exp();
        (at(0.05), at(0.95))
    }
}

/// SplitMix64.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        value ^ (value >> 31)
    }

    fn pick(&mut self, values: &[f64]) -> f64 {
        values[(self.next() % values.len() as u64) as usize]
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Regime {
    /// How likely it is that the stock is in its volatile regime.
    pub(crate) volatile: f64,
    /// Chance of leaving the current regime on a given day.
    pub(crate) switch: f64,
}

impl Regime {
    const ROUNDS: usize = 60;
    /// First guess: the two variances against the overall one, and the chance
    /// of staying.
    const START: (f64, f64, f64) = (0.4, 2.5, 0.95);
    /// The volatile regime's moves must be this many times the calm one's.
    const MIN_RATIO: f64 = 1.3;

    /// Fits a hidden Markov model with a calm and a volatile state
    /// (Baum-Welch), and reads off the state at the last change.
    fn detect(returns: &[f64]) -> Option<Self> {
        if returns.len() < MIN_RETURNS {
            return None;
        }
        let average = mean(returns);
        let squares: Vec<f64> = returns.iter().map(|r| (r - average).powi(2)).collect();
        let overall = mean(&squares);
        if !overall.is_finite() || overall <= 1e-8 {
            return None;
        }
        Self::fit(&squares, overall, Self::START, Self::ROUNDS).0
    }

    /// The regime reached from one starting point, and the logarithm of its
    /// likelihood. The state is read from the days up to the last one only.
    fn fit(
        squares: &[f64],
        overall: f64,
        (calm, wild, staying): (f64, f64, f64),
        rounds: usize,
    ) -> (Option<Self>, f64) {
        let days = squares.len();
        let mut variance = [overall * calm, overall * wild];
        // Chance of staying in each state.
        let mut stay = [staying; 2];
        let mut likelihood = 0.0;
        let mut start = [0.5, 0.5];
        let mut forward = vec![[0.0; 2]; days];
        for round in 0..=rounds {
            let step = |from: usize, to: usize| {
                if from == to {
                    stay[from]
                } else {
                    1.0 - stay[from]
                }
            };
            let fit = |day: usize| {
                // The best exponent is taken out, or a crash would give 0 / 0.
                let logs = [0, 1].map(|state: usize| {
                    -0.5 * (variance[state].ln() + squares[day] / variance[state])
                });
                let top = logs[0].max(logs[1]);
                (logs.map(|log| (log - top).exp()), top)
            };
            likelihood = 0.0;
            for day in 0..days {
                let (likely, top) = fit(day);
                let before = match day {
                    0 => start,
                    _ => {
                        let last = forward[day - 1];
                        [0, 1].map(|to| last[0] * step(0, to) + last[1] * step(1, to))
                    }
                };
                let joint = [before[0] * likely[0], before[1] * likely[1]];
                likelihood += top + (joint[0] + joint[1]).ln();
                forward[day] = normal(joint);
            }
            if round == rounds {
                break;
            }

            let mut backward = [1.0, 1.0];
            let mut weight = [0.0; 2];
            let mut spread = [0.0; 2];
            let mut stayed = [0.0; 2];
            let mut left = [0.0; 2];
            for day in (0..days).rev() {
                let now = normal([forward[day][0] * backward[0], forward[day][1] * backward[1]]);
                for state in 0..2 {
                    weight[state] += now[state];
                    spread[state] += now[state] * squares[day];
                }
                if day == 0 {
                    start = now;
                    break;
                }
                let (likely, _) = fit(day);
                let ahead = [likely[0] * backward[0], likely[1] * backward[1]];
                let last = forward[day - 1];
                let pair = |from: usize, to: usize| last[from] * step(from, to) * ahead[to];
                let total = pair(0, 0) + pair(0, 1) + pair(1, 0) + pair(1, 1);
                for state in 0..2 {
                    stayed[state] += pair(state, state) / total;
                    left[state] += pair(state, 1 - state) / total;
                }
                backward =
                    normal([0, 1].map(|from| step(from, 0) * ahead[0] + step(from, 1) * ahead[1]));
            }
            for state in 0..2 {
                variance[state] = (spread[state] / weight[state].max(1e-9)).max(overall * 1e-3);
                stay[state] =
                    (stayed[state] / (stayed[state] + left[state]).max(1e-9)).clamp(0.01, 0.999);
            }
        }

        let high = usize::from(variance[1] > variance[0]);
        if (variance[high] / variance[1 - high]).sqrt() < Self::MIN_RATIO {
            return (None, likelihood);
        }
        let volatile = forward[days - 1][high];
        let current = if volatile >= 0.5 { high } else { 1 - high };
        let found = Self {
            volatile,
            switch: 1.0 - stay[current],
        };
        (Some(found), likelihood)
    }

    pub(crate) fn name(self) -> &'static str {
        if self.volatile >= 0.5 {
            "VOLATILE"
        } else {
            "CALM"
        }
    }

    pub(crate) fn sure(self) -> f64 {
        self.volatile.max(1.0 - self.volatile)
    }
}

fn normal(values: [f64; 2]) -> [f64; 2] {
    let total = values[0] + values[1];
    if total > 0.0 {
        values.map(|value| value / total)
    } else {
        [0.5, 0.5]
    }
}

/// How often the day after the latest daily verdict closed higher.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Odds {
    pub(crate) verdict: Verdict,
    /// Chance of a rise after this verdict, and after any day.
    pub(crate) up: f64,
    pub(crate) usual: f64,
    /// Whether the difference is more than chance would easily give.
    pub(crate) clear: bool,
}

impl Odds {
    /// The belief before any evidence, that the verdict changes nothing,
    /// counts as much as this many days.
    const PRIOR_DAYS: f64 = 50.0;

    /// Bayes with a Beta prior: every past day with the same verdict moves the
    /// belief a little.
    fn after_latest(candles: &[Candle]) -> Option<Self> {
        let verdict_at = |count: usize| {
            let first = count.saturating_sub(VERDICT_CANDLES);
            verdict(&candles[first..count]).map(|(verdict, _)| verdict)
        };
        let latest = verdict_at(candles.len())?;
        let (mut rises, mut days) = (0.0, 0.0);
        let (mut same_rises, mut same_days) = (0.0, 0.0);
        for count in VERDICT_CANDLES..candles.len() {
            let rose = f64::from(u8::from(candles[count].close > candles[count - 1].close));
            rises += rose;
            days += 1.0;
            if verdict_at(count) == Some(latest) {
                same_rises += rose;
                same_days += 1.0;
            }
        }
        if days < MIN_RETURNS as f64 {
            return None;
        }
        let usual = rises / days;
        Some(Self::update(latest, usual, same_rises, same_days))
    }

    fn update(verdict: Verdict, usual: f64, rises: f64, days: f64) -> Self {
        let total = Self::PRIOR_DAYS + days;
        let up = (usual * Self::PRIOR_DAYS + rises) / total;
        let error = (up * (1.0 - up) / (total + 1.0)).sqrt();
        Self {
            verdict,
            up,
            usual,
            clear: (up - usual).abs() > 1.96 * error,
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn daily(closes: &[f64]) -> Vec<Candle> {
        closes
            .iter()
            .enumerate()
            .map(|(index, close)| Candle {
                timestamp: index as i64 * 86_400,
                open: *close,
                high: *close,
                low: *close,
                close: *close,
                volume: None,
            })
            .collect()
    }

    /// Roughly normal, from twelve uniform draws.
    fn noise(random: &mut Random) -> f64 {
        (0..12)
            .map(|_| random.next() as f64 / u64::MAX as f64)
            .sum::<f64>()
            - 6.0
    }

    /// A price whose daily moves have the given sizes in percent.
    pub(crate) fn walk(sizes: &[f64]) -> Vec<Candle> {
        let mut random = Random(7);
        let mut price = 100.0;
        let mut closes = vec![price];
        for size in sizes {
            price *= (noise(&mut random) * size / 100.0).exp();
            closes.push(price);
        }
        daily(&closes)
    }

    #[test]
    fn the_usual_move_follows_the_stock() {
        let steady = usual_move(&walk(&[1.0; 600])).unwrap();
        assert!((0.85..1.15).contains(&steady), "{steady}");
        let wild = usual_move(&walk(&[4.0; 600])).unwrap();
        assert!((3.4..4.6).contains(&wild), "{wild}");
        let year = yearly_move(&walk(&[1.0; 600])).unwrap();
        assert!((14.0..18.0).contains(&year), "{year}");
        assert!(yearly_move(&walk(&[1.0; 50])).is_none());
        let mut sizes = vec![1.0; 500];
        sizes.extend([4.0; 40]);
        let woken = usual_move(&walk(&sizes)).unwrap();
        assert!(woken > 2.0, "{woken}");
    }

    /// Days that open where the last one closed, with a range around them.
    fn with_ranges(sizes: &[f64], width: f64) -> Vec<Candle> {
        let mut candles = walk(sizes);
        for index in 1..candles.len() {
            let open = candles[index - 1].close;
            let candle = &mut candles[index];
            let reach = 1.0 + width * sizes[index - 1] / 100.0;
            candle.open = open;
            candle.high = open.max(candle.close) * reach;
            candle.low = open.min(candle.close) / reach;
        }
        candles
    }

    #[test]
    fn ranges_help_to_tell_the_usual_move() {
        let quiet = with_ranges(&[1.0; 800], 0.3);
        let one = from_ranges(&quiet, 1).unwrap().sqrt();
        assert!((0.85..1.15).contains(&one), "{one}");
        // Five days have five times the variance, and doubling every move and
        // range doubles the answer.
        let five = from_ranges(&quiet, 5).unwrap().sqrt();
        assert!((five / one / 5.0_f64.sqrt() - 1.0).abs() < 0.1, "{five}");
        let mut sizes = vec![1.0; 700];
        for _ in 0..4 {
            sizes.extend([3.0; 40]);
            sizes.extend([1.0; 60]);
        }
        let calm = with_ranges(&sizes, 0.3);
        let wild = with_ranges(&sizes[..1040], 0.3);
        let last = |candles: &[Candle]| from_ranges(candles, 1).unwrap().sqrt();
        assert!(last(&wild) > 1.8 * last(&calm));

        // The screen shows the average of the two variances.
        let garch = Garch::fit(&returns(&wild)).unwrap();
        let both = (garch.next_variance + last(&wild).powi(2)) / 2.0;
        assert!((usual_move(&wild).unwrap() - both.sqrt()).abs() < 1e-12);
        // A short history has GARCH alone, and an impossible high is survived.
        let short = &quiet[..300];
        let alone = Garch::fit(&returns(short)).unwrap().next_variance.sqrt();
        assert_eq!(usual_move(short), Some(alone));
        let mut broken = quiet.clone();
        broken[400].high = broken[400].low * 0.9;
        let broken = from_ranges(&broken, 1).unwrap().sqrt();
        assert!((broken / one - 1.0).abs() < 0.05);
        assert_eq!(from_ranges(&quiet[..50], 1), None);
        assert_eq!(from_ranges(&daily(&[100.0; 400]), 1), None);
    }

    #[test]
    fn too_little_or_flat_history_gives_nothing() {
        assert!(Outlook::new(&walk(&[1.0; 50])).is_none());
        assert!(Outlook::new(&daily(&[100.0; 400])).is_none());
        assert!(Outlook::new(&[]).is_none());
    }

    #[test]
    fn regimes_are_told_apart_only_when_they_differ() {
        let mut sizes = vec![0.8; 300];
        sizes.extend([3.5; 100]);
        let volatile = Regime::detect(&returns(&walk(&sizes))).unwrap();
        assert_eq!(volatile.name(), "VOLATILE");
        assert!(volatile.sure() > 0.8 && volatile.switch < 0.1);
        sizes.extend([0.8; 60]);
        let calm = Regime::detect(&returns(&walk(&sizes))).unwrap();
        assert_eq!(calm.name(), "CALM");
        assert!(calm.sure() > 0.8);
        // One crash must not break the arithmetic.
        let mut changes = returns(&walk(&sizes));
        changes[200] = -60.0;
        assert!(Regime::detect(&changes).is_none_or(|regime| regime.volatile.is_finite()));
    }

    #[test]
    fn the_simulated_range_fits_the_size_of_the_moves() {
        let candles = walk(&[2.0; 600]);
        let garch = Garch::fit(&returns(&candles)).unwrap();
        let (low, high) = garch.range(100.0);
        // Five days of 2% are 4.5%, and 90% of cases lie within 1.64 of that.
        assert!((90.5..95.0).contains(&low), "{low}");
        assert!((105.0..110.5).contains(&high), "{high}");
        assert_eq!(garch.range(100.0), (low, high));
    }

    #[test]
    fn odds_start_at_the_usual_rate_and_move_with_the_evidence() {
        let odds = |rises, days| Odds::update(Verdict::Good, 0.5, rises, days);
        assert_eq!(odds(0.0, 0.0).up, 0.5);
        assert!(!odds(0.0, 0.0).clear);
        // Three rises in a row prove little; 300 of 400 days do.
        assert!(odds(3.0, 3.0).up < 0.55 && !odds(3.0, 3.0).clear);
        assert!(odds(300.0, 400.0).up > 0.7 && odds(300.0, 400.0).clear);
    }

    /// Replays the last 250 days with only what was known before each:
    /// `cargo test --release quant_backtest -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs the network"]
    fn quant_backtest() {
        use crate::api::funds::Fund;
        use crate::api::yahoo::fetch_daily_candles;
        const DAYS: usize = 250;
        let mut tickers = crate::watch::load_list();
        tickers.extend(["AAPL", "MSFT", "KO", "JNJ", "TSLA", "SPY"].map(str::to_string));
        println!(
            "ticker  usual | alert days: fixed 3x | error: garch ewma flat | in range | calm/volatile next move | verdict odds"
        );
        let mut errors = [0.0; 3];
        let (mut inside_all, mut ranges_all) = (0, 0);
        let (mut calm_all, mut volatile_all) = (Vec::new(), Vec::new());
        for ticker in &tickers {
            let candles = fetch_daily_candles(ticker).unwrap();
            if candles.len() < DAYS + MIN_RETURNS + 1 {
                println!("{ticker:<7} only {} days", candles.len());
                continue;
            }
            let leverage = Fund::find(ticker).map_or(1.0, |fund| fund.leverage);
            let (mut fixed, mut scaled) = (0, 0);
            let mut error = [0.0; 3];
            let (mut inside, mut ranges) = (0, 0);
            let (mut calm, mut volatile) = (Vec::new(), Vec::new());
            for day in candles.len() - DAYS..candles.len() {
                let past = returns(&candles[..day]);
                let garch = Garch::fit(&past).unwrap();
                let before = candles[day - 1].close;
                let reach = [candles[day].high, candles[day].low]
                    .map(|price| (price / before - 1.0).abs() * 100.0);
                let reach = reach[0].max(reach[1]);
                let usual = next_move(&garch, &candles[..day]);
                fixed += usize::from(reach >= 5.0 * leverage);
                scaled += usize::from(reach >= (3.0 * usual).clamp(2.0, 20.0));

                let average = mean(&past);
                let flat = mean(
                    &past
                        .iter()
                        .map(|r| (r - average).powi(2))
                        .collect::<Vec<_>>(),
                );
                let ewma = past
                    .iter()
                    .fold(flat, |v, r| 0.94 * v + 0.06 * (r - average).powi(2));
                let change = (candles[day].close / before).ln() * 100.0;
                for (sum, variance) in error.iter_mut().zip([garch.next_variance, ewma, flat]) {
                    *sum += (variance.ln() + change * change / variance) / DAYS as f64;
                }
                if day % RANGE_DAYS == 0 && day + RANGE_DAYS <= candles.len() {
                    let (low, high) = garch.range(before);
                    let end = candles[day + RANGE_DAYS - 1].close;
                    inside += usize::from((low..=high).contains(&end));
                    ranges += 1;
                }
                if let Some(regime) = Regime::detect(&past) {
                    let list = if regime.volatile >= 0.5 {
                        &mut volatile
                    } else {
                        &mut calm
                    };
                    list.push(change.abs());
                }
            }
            let size = |list: &[f64]| {
                if list.is_empty() {
                    f64::NAN
                } else {
                    mean(list)
                }
            };
            let outlook = Outlook::new(&candles).unwrap();
            println!(
                "{ticker:<7} {:>4.1}% | {fixed:>4} {scaled:>4} | {:.2} {:.2} {:.2} | {inside}/{ranges} | {:.2} ({}) / {:.2} ({}) | {:?} {:?}",
                outlook.usual_move,
                error[0],
                error[1],
                error[2],
                size(&calm),
                calm.len(),
                size(&volatile),
                volatile.len(),
                outlook.regime,
                outlook.odds,
            );
            for (sum, value) in errors.iter_mut().zip(error) {
                *sum += value;
            }
            inside_all += inside;
            ranges_all += ranges;
            calm_all.extend(calm);
            volatile_all.extend(volatile);
        }
        println!(
            "all: errors {errors:.2?}, in range {inside_all}/{ranges_all}, next move calm {:.2} volatile {:.2}",
            mean(&calm_all),
            mean(&volatile_all)
        );
    }
}
