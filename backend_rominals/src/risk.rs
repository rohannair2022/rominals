//! How risky a stock or a portfolio is, from daily prices. Pure arithmetic:
//! no network, no clock.
//!
//! Returns are simple daily changes as fractions: 0.01 is 1%. Everything is
//! history. A portfolio is measured as if today's weights had been held all
//! along and restored every day, which is not what the owner earned.

// The range volatilities and sizes are not on screen yet.
#![allow(dead_code)]

use crate::api::yahoo::Candle;
use chrono::NaiveDate;
use std::f64::consts::LN_2;

pub(crate) const YEAR_DAYS: f64 = 252.0;
/// Fewer shared days than this say too little about how things move together.
pub(crate) const MIN_DAYS: usize = 60;
/// The worst share of days that value at risk and expected shortfall look at.
pub(crate) const TAIL: f64 = 0.05;

fn mean(values: &[f64]) -> f64 {
    values.iter().sum::<f64>() / values.len() as f64
}

/// Whether the values differ by more than rounding does.
fn varies(values: &[f64]) -> bool {
    let largest = values
        .iter()
        .fold(0.0_f64, |top, value| top.max(value.abs()));
    values
        .iter()
        .any(|value| (value - values[0]).abs() > largest * 1e-12)
}

/// A year's volatility from the variance of one day.
pub(crate) fn annual(variance: f64) -> f64 {
    (variance * YEAR_DAYS).sqrt()
}

/// Whether every price is above zero and inside its day's range.
fn sound(candles: &[Candle]) -> bool {
    !candles.is_empty()
        && candles.iter().all(|c| {
            c.low > 0.0
                && c.high.is_finite()
                && [c.open, c.close]
                    .iter()
                    .all(|p| (c.low..=c.high).contains(p))
        })
}

fn per_bar(candles: &[Candle], variance: impl Fn(&Candle) -> f64) -> Option<f64> {
    sound(candles).then(|| candles.iter().map(variance).sum::<f64>() / candles.len() as f64)
}

/// Variance of a day from highs and lows. Leaves out overnight moves and
/// assumes no trend, as does `garman_klass`.
pub(crate) fn parkinson(candles: &[Candle]) -> Option<f64> {
    per_bar(candles, |c| (c.high / c.low).ln().powi(2) / (4.0 * LN_2))
}

pub(crate) fn garman_klass(candles: &[Candle]) -> Option<f64> {
    per_bar(candles, |c| {
        0.5 * (c.high / c.low).ln().powi(2) - (2.0 * LN_2 - 1.0) * (c.close / c.open).ln().powi(2)
    })
}

/// Allows for a trend, but still leaves out overnight moves.
pub(crate) fn rogers_satchell(candles: &[Candle]) -> Option<f64> {
    per_bar(candles, |c| {
        (c.high / c.close).ln() * (c.high / c.open).ln()
            + (c.low / c.close).ln() * (c.low / c.open).ln()
    })
}

/// Overnight, open-to-close and Rogers-Satchell variance together. The first
/// candle only gives the close before the second.
pub(crate) fn yang_zhang(candles: &[Candle]) -> Option<f64> {
    if candles.len() < 3 || !sound(candles) {
        return None;
    }
    let days = &candles[1..];
    let count = days.len() as f64;
    let spread = |values: Vec<f64>| {
        let average = mean(&values);
        values.iter().map(|v| (v - average).powi(2)).sum::<f64>() / (count - 1.0)
    };
    let overnight = candles.windows(2).map(|p| (p[1].open / p[0].close).ln());
    let session = days.iter().map(|c| (c.close / c.open).ln());
    let share = 0.34 / (1.34 + (count + 1.0) / (count - 1.0));
    Some(
        spread(overnight.collect())
            + share * spread(session.collect())
            + (1.0 - share) * rogers_satchell(days)?,
    )
}

/// How much something moves with the market.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Beta {
    pub(crate) beta: f64,
    /// Newey-West, so calm and wild spells do not make it look too certain.
    pub(crate) error: f64,
    /// Share of the variance that the market explains.
    pub(crate) r_squared: f64,
}

/// Lags for a Newey-West error: 4 * (n / 100)^(2/9), rounded down.
fn lags(count: usize) -> usize {
    (4.0 * (count as f64 / 100.0).powf(2.0 / 9.0)) as usize
}

pub(crate) fn beta(returns: &[f64], market: &[f64]) -> Result<Beta, String> {
    aligned("the returns", returns, market.len())?;
    aligned("the market", market, returns.len())?;
    if !varies(market) {
        return Err("The market never moved".to_string());
    }
    Ok(slope(returns, market, lags(returns.len())))
}

fn slope(returns: &[f64], market: &[f64], lag: usize) -> Beta {
    let (average, usual) = (mean(returns), mean(market));
    let spread: f64 = market.iter().map(|m| (m - usual).powi(2)).sum();
    let shared: f64 = returns
        .iter()
        .zip(market)
        .map(|(r, m)| (r - average) * (m - usual))
        .sum();
    let beta = shared / spread;
    // Each day's push on the slope.
    let pushes: Vec<f64> = returns
        .iter()
        .zip(market)
        .map(|(r, m)| (m - usual) * (r - average - beta * (m - usual)))
        .collect();
    let product =
        |step: usize| -> f64 { pushes[step..].iter().zip(&pushes).map(|(a, b)| a * b).sum() };
    let total = product(0)
        + 2.0
            * (1..=lag.min(pushes.len() - 1))
                .map(|step| (1.0 - step as f64 / (lag + 1) as f64) * product(step))
                .sum::<f64>();
    let own: f64 = returns.iter().map(|r| (r - average).powi(2)).sum();
    Beta {
        beta,
        error: total.max(0.0).sqrt() / spread,
        r_squared: if own > 0.0 {
            (shared * shared / (own * spread)).min(1.0)
        } else {
            0.0
        },
    }
}

/// The deepest fall from a high.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Drawdown {
    /// 0.25 is a fall of 25%.
    pub(crate) depth: f64,
    /// The last day at the high; `None` when it fell from the very start.
    pub(crate) peak: Option<NaiveDate>,
    pub(crate) bottom: NaiveDate,
    /// The first day back at the high, if it got there.
    pub(crate) recovered: Option<NaiveDate>,
}

/// `None` when it never fell, or the lists do not match.
pub(crate) fn max_drawdown(returns: &[f64], dates: &[NaiveDate]) -> Option<Drawdown> {
    if returns.len() != dates.len() {
        return None;
    }
    let (mut value, mut high, mut peak) = (1.0, 1.0, None);
    let mut worst: Option<(Drawdown, f64)> = None;
    for (change, date) in returns.iter().zip(dates) {
        value *= 1.0 + change;
        if value >= high {
            if let Some((found, level)) = &mut worst
                && found.recovered.is_none()
                && value >= *level
            {
                found.recovered = Some(*date);
            }
            (high, peak) = (value, Some(*date));
        }
        let depth = 1.0 - value / high;
        if depth > worst.map_or(0.0, |(found, _)| found.depth) {
            let found = Drawdown {
                depth,
                peak,
                bottom: *date,
                recovered: None,
            };
            worst = Some((found, high));
        }
    }
    worst.map(|(found, _)| found)
}

/// Losses on the worst days, as fractions above zero.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Tail {
    /// The mildest of the worst days.
    pub(crate) value_at_risk: f64,
    /// The average of the worst days.
    pub(crate) expected_shortfall: f64,
}

/// From the worst `share` of past days. `None` when that is under one day.
pub(crate) fn tail(returns: &[f64], share: f64) -> Option<Tail> {
    if !(share > 0.0 && share < 1.0) || returns.iter().any(|r| !r.is_finite()) {
        return None;
    }
    let mut sorted = returns.to_vec();
    sorted.sort_by(f64::total_cmp);
    let mut days = share * returns.len() as f64;
    // 140 * 0.05 is a hair over 7.
    if (days - days.round()).abs() < 1e-9 {
        days = days.round();
    }
    if days < 1.0 {
        return None;
    }
    let whole = days as usize;
    // The last day counts in part when the share is not a whole number.
    let rest = days - whole as f64;
    let mut sum: f64 = sorted[..whole].iter().sum();
    if rest > 0.0 {
        sum += rest * sorted[whole];
    }
    Some(Tail {
        value_at_risk: -sorted[days.ceil() as usize - 1],
        expected_shortfall: -sum / days,
    })
}

/// Daily covariances, pulled towards one shared correlation because many
/// pairs measured over few days look more extreme than they are (Ledoit and
/// Wolf 2004). Each holding keeps its own variance.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Covariance {
    pub(crate) matrix: Vec<Vec<f64>>,
    /// How far it was pulled, from 0 to 1.
    pub(crate) shrinkage: f64,
    /// The shared correlation.
    pub(crate) usual: f64,
}

fn sample_covariance(centred: &[Vec<f64>]) -> Vec<Vec<f64>> {
    let product =
        |a: &[f64], b: &[f64]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f64>() / a.len() as f64;
    centred
        .iter()
        .map(|a| centred.iter().map(|b| product(a, b)).collect())
        .collect()
}

/// `returns` has one list a holding, all over the same days.
pub(crate) fn covariance(returns: &[Vec<f64>]) -> Result<Covariance, String> {
    check_all(returns)?;
    let centred: Vec<Vec<f64>> = returns
        .iter()
        .map(|list| {
            let average = mean(list);
            list.iter().map(|r| r - average).collect()
        })
        .collect();
    let mut matrix = sample_covariance(&centred);
    let count = matrix.len();
    let days = returns[0].len() as f64;
    if count < 2 {
        return Ok(Covariance {
            matrix,
            shrinkage: 0.0,
            usual: 1.0,
        });
    }
    let size: Vec<f64> = (0..count).map(|i| matrix[i][i].sqrt()).collect();
    let pairs = || (0..count).flat_map(|i| (0..count).map(move |j| (i, j)));
    let usual = pairs()
        .filter(|(i, j)| i != j)
        .map(|(i, j)| matrix[i][j] / (size[i] * size[j]))
        .sum::<f64>()
        / (count * (count - 1)) as f64;
    let target = |i: usize, j: usize| {
        if i == j {
            matrix[i][i]
        } else {
            usual * size[i] * size[j]
        }
    };
    // How uncertain the sample is, how much of that the target shares, and how
    // far apart the two are.
    let (mut noise, mut common, mut gap) = (0.0, 0.0, 0.0);
    for (i, j) in pairs() {
        let (a, b) = (&centred[i], &centred[j]);
        let off = |day: usize| a[day] * b[day] - matrix[i][j];
        let own = (0..a.len()).map(|day| off(day).powi(2)).sum::<f64>() / days;
        noise += own;
        if i == j {
            common += own;
            continue;
        }
        let with = |list: &[f64], variance: f64| {
            (0..a.len())
                .map(|day| (list[day].powi(2) - variance) * off(day))
                .sum::<f64>()
                / days
        };
        common += usual / 2.0
            * (size[j] / size[i] * with(a, matrix[i][i])
                + size[i] / size[j] * with(b, matrix[j][j]));
        gap += (target(i, j) - matrix[i][j]).powi(2);
    }
    // Two holdings have one correlation, so there is nothing to pull.
    let scale: f64 = size.iter().map(|s| s.powi(4)).sum();
    let shrinkage = if gap > scale * 1e-24 {
        ((noise - common) / gap / days).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let pulled: Vec<Vec<f64>> = (0..count)
        .map(|i| {
            (0..count)
                .map(|j| shrinkage * target(i, j) + (1.0 - shrinkage) * matrix[i][j])
                .collect()
        })
        .collect();
    matrix = pulled;
    Ok(Covariance {
        matrix,
        shrinkage,
        usual,
    })
}

/// Variance of the whole, and each holding's share of it. The shares add up
/// to 1; one that softens the others' moves has a share below zero.
pub(crate) fn risk_shares(weights: &[f64], covariance: &[Vec<f64>]) -> Option<(f64, Vec<f64>)> {
    if weights.len() != covariance.len() || covariance.iter().any(|r| r.len() != weights.len()) {
        return None;
    }
    let parts: Vec<f64> = covariance
        .iter()
        .zip(weights)
        .map(|(row, own)| own * row.iter().zip(weights).map(|(c, w)| c * w).sum::<f64>())
        .collect();
    let variance: f64 = parts.iter().sum();
    (variance > 0.0).then(|| (variance, parts.iter().map(|part| part / variance).collect()))
}

/// The share of the portfolio at which a holding moving `volatility` a year
/// moves the whole by `target` a year, if nothing else moved.
pub(crate) fn volatility_target(target: f64, volatility: f64, most: f64) -> Option<f64> {
    let valid = |value: f64| value.is_finite() && value > 0.0;
    (valid(target) && valid(volatility) && valid(most)).then(|| (target / volatility).min(most))
}

/// A bet size from past returns. It is very uncertain; show the range.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Kelly {
    /// Average excess return over its variance: right only if both were known.
    pub(crate) full: f64,
    /// Two standard errors either side of `full`, from the average alone.
    pub(crate) range: (f64, f64),
    /// The chosen fraction of `full`, never below zero.
    pub(crate) size: f64,
    pub(crate) warning: String,
}

/// `excess` is daily returns less cash; `fraction` is how much of the full
/// size to use, at most 1.
pub(crate) fn kelly(excess: &[f64], fraction: f64) -> Result<Kelly, String> {
    aligned("the returns", excess, excess.len())?;
    if !(fraction > 0.0 && fraction <= 1.0) {
        return Err("The fraction must be above 0 and at most 1".to_string());
    }
    if !varies(excess) {
        return Err("The returns never change".to_string());
    }
    let (count, average) = (excess.len() as f64, mean(excess));
    let variance = excess.iter().map(|r| (r - average).powi(2)).sum::<f64>() / (count - 1.0);
    let full = average / variance;
    let error = 1.0 / (variance * count).sqrt();
    let range = (full - 2.0 * error, full + 2.0 * error);
    let warning = if range.0 <= 0.0 && range.1 >= 0.0 {
        "The past average return can't be told from zero, so neither can this size"
    } else {
        "This assumes the past average return goes on, which it rarely does"
    };
    Ok(Kelly {
        full,
        range,
        size: (fraction * full).max(0.0),
        warning: warning.to_string(),
    })
}

/// What the Portfolio tab shows. Fractions, not percent.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Portfolio {
    /// Trading days it was measured over.
    pub(crate) days: usize,
    /// One standard deviation of a year's change, from the pulled covariances.
    pub(crate) volatility: f64,
    pub(crate) beta: Beta,
    /// One-day losses on the worst 5% of days.
    pub(crate) tail: Tail,
    pub(crate) drawdown: Option<Drawdown>,
    /// Between each pair of holdings, as measured.
    pub(crate) correlations: Vec<Vec<f64>>,
    /// Each holding's share of the variance, in the order given.
    pub(crate) risk_shares: Vec<f64>,
    pub(crate) shrinkage: f64,
}

/// Measures a portfolio. `weights` are shares of the whole; what they leave
/// under 1 is cash, which does not move. `returns` has one list a holding,
/// `market` one value a day, all on the same `dates`, oldest first and in one
/// currency.
pub(crate) fn portfolio(
    weights: &[f64],
    returns: &[Vec<f64>],
    market: &[f64],
    dates: &[NaiveDate],
) -> Result<Portfolio, String> {
    if weights.is_empty() {
        return Err("There are no holdings".to_string());
    }
    if weights.len() != returns.len() {
        return Err(format!(
            "{} weights for {} holdings",
            weights.len(),
            returns.len()
        ));
    }
    if weights.iter().any(|w| !w.is_finite()) || weights.iter().all(|w| *w == 0.0) {
        return Err("The weights are not usable".to_string());
    }
    check_all(returns)?;
    aligned("the market", market, returns[0].len())?;
    if dates.len() != market.len() {
        return Err(format!("{} dates for {} days", dates.len(), market.len()));
    }
    if dates.windows(2).any(|pair| pair[1] <= pair[0]) {
        return Err("The days are out of order".to_string());
    }
    let whole: Vec<f64> = (0..dates.len())
        .map(|day| {
            weights
                .iter()
                .zip(returns)
                .map(|(w, list)| w * list[day])
                .sum()
        })
        .collect();
    let pulled = covariance(returns)?;
    let (variance, risk_shares) =
        risk_shares(weights, &pulled.matrix).ok_or("The holdings cancel out exactly")?;
    let count = returns.len();
    let correlations = (0..count)
        .map(|i| {
            (0..count)
                .map(|j| correlation(&returns[i], &returns[j]))
                .collect()
        })
        .collect();
    Ok(Portfolio {
        days: dates.len(),
        volatility: annual(variance),
        beta: beta(&whole, market)?,
        tail: tail(&whole, TAIL).ok_or("Too few days for the worst 5%")?,
        drawdown: max_drawdown(&whole, dates),
        correlations,
        risk_shares,
        shrinkage: pulled.shrinkage,
    })
}

fn correlation(a: &[f64], b: &[f64]) -> f64 {
    crate::evalstats::correlation(a, b).unwrap_or(f64::NAN)
}

/// Refuses a list that is short, of another length or not made of returns.
fn aligned(what: &str, list: &[f64], days: usize) -> Result<(), String> {
    if list.len() != days {
        return Err(format!(
            "{} days for {what}, but {days} for the rest",
            list.len()
        ));
    }
    if days < MIN_DAYS {
        return Err(format!("Only {days} shared days; {MIN_DAYS} are needed"));
    }
    if list.iter().any(|r| !r.is_finite() || *r <= -1.0) {
        return Err(format!("Impossible values in {what}"));
    }
    Ok(())
}

fn check_all(returns: &[Vec<f64>]) -> Result<(), String> {
    let days = returns.first().ok_or("There are no holdings")?.len();
    for (index, list) in returns.iter().enumerate() {
        let what = format!("holding {}", index + 1);
        aligned(&what, list, days)?;
        if !varies(list) {
            return Err(format!("The price of {what} never moved"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    /// SplitMix64, so every run sees the same cases.
    struct Draws(u64);

    impl Draws {
        fn uniform(&mut self) -> f64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut value = self.0;
            value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            ((value ^ (value >> 31)) >> 11) as f64 / (1u64 << 53) as f64
        }

        fn returns(&mut self, count: usize) -> Vec<f64> {
            (0..count).map(|_| (self.uniform() - 0.48) * 0.06).collect()
        }

        /// Lists that share part of their moves.
        fn related(&mut self, lists: usize, days: usize) -> Vec<Vec<f64>> {
            let common = self.returns(days);
            (0..lists)
                .map(|i| {
                    let own = self.returns(days);
                    let size = 0.5 + i as f64 * 0.3;
                    own.iter().zip(&common).map(|(a, b)| size * a + b).collect()
                })
                .collect()
        }

        fn candles(&mut self, count: usize) -> Vec<Candle> {
            let mut price = 50.0;
            (0..count)
                .map(|_| {
                    let mut step = |size: f64| 1.0 + (self.uniform() - 0.5) * size;
                    let open = price * step(0.02);
                    let close = open * step(0.04);
                    let high = open.max(close) * (1.0 + (step(0.02) - 0.99));
                    let low = open.min(close) * (1.0 - (step(0.02) - 0.99));
                    price = close;
                    candle(open, high, low, close)
                })
                .collect()
        }
    }

    fn candle(open: f64, high: f64, low: f64, close: f64) -> Candle {
        Candle {
            timestamp: 0,
            open,
            high,
            low,
            close,
            volume: None,
        }
    }

    fn dates(count: usize) -> Vec<NaiveDate> {
        let first: NaiveDate = "2026-01-05".parse().unwrap();
        (0..count)
            .map(|i| first + Duration::days(i as i64))
            .collect()
    }

    #[track_caller]
    fn close(a: f64, b: f64) {
        let gap = (a - b).abs();
        assert!(gap <= 1e-8 * a.abs().max(b.abs()) || gap < 1e-15, "{a} {b}");
    }

    #[test]
    fn range_variances_by_hand() {
        // In logarithms: open 0, high 2, low -1, close 1.
        let e = |x: f64| x.exp();
        let day = [candle(1.0, e(2.0), e(-1.0), e(1.0))];
        close(parkinson(&day).unwrap(), 9.0 / (4.0 * LN_2));
        close(garman_klass(&day).unwrap(), 4.5 - (2.0 * LN_2 - 1.0));
        // (2-1)(2-0) + (-1-1)(-1-0) = 4.
        close(rogers_satchell(&day).unwrap(), 4.0);
        // Overnight moves 1 and 3, session moves 1 and 1, Rogers-Satchell 4.
        // Two days: k = 0.34 / 4.34, and the overnight variance is 2.
        let day = |open: f64| candle(e(open), e(open + 2.0), e(open - 1.0), e(open + 1.0));
        let days = [day(0.0), day(2.0), day(6.0)];
        close(yang_zhang(&days).unwrap(), 2.0 + (1.0 - 0.34 / 4.34) * 4.0);
        assert_eq!(yang_zhang(&days[..2]), None);
        assert_eq!(parkinson(&[]), None);
        assert_eq!(parkinson(&[candle(5.0, 4.0, 3.0, 3.5)]), None);
        close(annual(0.0001), 0.1587450786638754);
    }

    #[test]
    fn range_variances_agree_with_expanded_logarithms() {
        let mut draws = Draws(1);
        for round in 0..100 {
            let days = draws.candles(3 + round);
            let n = days.len() as f64;
            let logs: Vec<[f64; 4]> = days
                .iter()
                .map(|c| [c.open, c.high, c.low, c.close].map(f64::ln))
                .collect();
            let average = |f: &dyn Fn(&[f64; 4]) -> f64| logs.iter().map(f).sum::<f64>() / n;
            let square = average(&|[_, h, l, _]| h * h - 2.0 * h * l + l * l);
            close(parkinson(&days).unwrap(), square / (4.0 * 2.0_f64.ln()));
            let body = average(&|[o, _, _, c]| (c - o) * (c - o));
            let gk = 0.5 * square - (4.0_f64.ln() - 1.0) * body;
            close(garman_klass(&days).unwrap(), gk);
            let rs = |[o, h, l, c]: &[f64; 4]| h * h + l * l - (h + l) * (c + o) + 2.0 * c * o;
            assert!((rogers_satchell(&days).unwrap() - average(&rs)).abs() < 1e-12);

            // Variances from the gaps between every pair of days.
            let m = n - 1.0;
            let pairs = |list: &[f64]| {
                let sum: f64 = list
                    .iter()
                    .flat_map(|a| list.iter().map(move |b| (a - b).powi(2)))
                    .sum();
                sum / (2.0 * m * (m - 1.0))
            };
            let night: Vec<f64> = (1..logs.len())
                .map(|i| logs[i][0] - logs[i - 1][3])
                .collect();
            let session: Vec<f64> = logs[1..].iter().map(|l| l[3] - l[0]).collect();
            let k = 0.34 * (m - 1.0) / (1.34 * (m - 1.0) + m + 1.0);
            let inner = logs[1..].iter().map(rs).sum::<f64>() / m;
            let expected = pairs(&night) + k * pairs(&session) + (1.0 - k) * inner;
            assert!((yang_zhang(&days).unwrap() / expected - 1.0).abs() < 1e-8);

            // The currency does not matter.
            let scaled: Vec<Candle> = days
                .iter()
                .map(|c| candle(c.open * 7.0, c.high * 7.0, c.low * 7.0, c.close * 7.0))
                .collect();
            close(yang_zhang(&scaled).unwrap(), yang_zhang(&days).unwrap());
            assert!(rogers_satchell(&days).unwrap() >= 0.0);
        }
    }

    #[test]
    fn beta_by_hand_and_as_a_matrix_sandwich() {
        // Market -1, 0, 1, 0 and stock -2, 1, 2, -1: slope 4 / 2 = 2, misses
        // 0, 1, 0, -1. Those fall on days the market stood still: error 0.
        let found = slope(&[-2.0, 1.0, 2.0, -1.0], &[-1.0, 0.0, 1.0, 0.0], 0);
        assert_eq!((found.beta, found.error), (2.0, 0.0));
        close(found.r_squared, 0.8);
        // Market -1, 1, -1, 1 and stock -1, 0, 0, 1: slope 1/2, misses
        // -1/2, -1/2, 1/2, 1/2, error sqrt(4 * 1/4) / 4.
        let found = slope(&[-1.0, 0.0, 0.0, 1.0], &[-1.0, 1.0, -1.0, 1.0], 0);
        assert_eq!((found.beta, found.error), (0.5, 0.25));

        let mut draws = Draws(2);
        for round in 0..100 {
            let days = MIN_DAYS + round * 3;
            let lists = draws.related(2, days);
            let (y, x) = (&lists[0], &lists[1]);
            let lag = round % 7;
            let n = days as f64;
            let (sx, sxx) = (x.iter().sum::<f64>(), x.iter().map(|v| v * v).sum::<f64>());
            let (sy, sxy) = (
                y.iter().sum::<f64>(),
                x.iter().zip(y).map(|(a, b)| a * b).sum::<f64>(),
            );
            let size = n * sxx - sx * sx;
            let inverse = [[sxx / size, -sx / size], [-sx / size, n / size]];
            let line = [
                inverse[0][0] * sy + inverse[0][1] * sxy,
                inverse[1][0] * sy + inverse[1][1] * sxy,
            ];
            let miss: Vec<f64> = (0..days).map(|t| y[t] - line[0] - line[1] * x[t]).collect();
            let mut middle = [[0.0; 2]; 2];
            for s in 0..days {
                for t in 0..days {
                    let weight = (1.0 - s.abs_diff(t) as f64 / (lag + 1) as f64).max(0.0);
                    for (a, row) in middle.iter_mut().enumerate() {
                        for (b, cell) in row.iter_mut().enumerate() {
                            let left = [1.0, x[s]][a] * miss[s];
                            *cell += weight * left * [1.0, x[t]][b] * miss[t];
                        }
                    }
                }
            }
            let mut variance = 0.0;
            for a in 0..2 {
                for b in 0..2 {
                    variance += inverse[1][a] * middle[a][b] * inverse[b][1];
                }
            }
            let found = slope(y, x, lag);
            close(found.beta, line[1]);
            assert!((found.error / variance.sqrt() - 1.0).abs() < 1e-8);
            // Twice the holding is twice the beta; the market's own is 1.
            let twice: Vec<f64> = y.iter().map(|r| 2.0 * r).collect();
            close(slope(&twice, x, lag).beta, 2.0 * found.beta);
            let own = slope(x, x, lag);
            assert!((own.beta - 1.0).abs() < 1e-12 && own.error < 1e-10);
        }
        assert!(beta(&[0.01; 80], &[0.0; 80]).is_err());
        assert_eq!(lags(100), 4);
    }

    #[test]
    fn drawdown_by_hand_and_from_every_pair_of_days() {
        // 1.10, 0.88, 0.968, 1.21: down 20% from the first day, back on the
        // fourth.
        let days = dates(4);
        let found = max_drawdown(&[0.1, -0.2, 0.1, 0.25], &days).unwrap();
        close(found.depth, 0.2);
        assert_eq!((found.peak, found.bottom), (Some(days[0]), days[1]));
        assert_eq!(found.recovered, Some(days[3]));
        let fell = max_drawdown(&[-0.5, 0.2], &days[..2]).unwrap();
        assert_eq!((fell.depth, fell.peak, fell.recovered), (0.5, None, None));
        assert_eq!(max_drawdown(&[0.1, 0.0], &days[..2]), None);
        assert_eq!(max_drawdown(&[0.1], &days), None);

        let mut draws = Draws(3);
        for round in 0..100 {
            let list = draws.returns(10 + round);
            let days = dates(list.len());
            let mut path = vec![1.0];
            for r in &list {
                path.push(path[path.len() - 1] * (1.0 + r));
            }
            let mut deepest = (0.0, 0, 0);
            for from in 0..path.len() {
                for to in from + 1..path.len() {
                    let fall = 1.0 - path[to] / path[from];
                    if fall > deepest.0 + 1e-14 {
                        deepest = (fall, from, to);
                    }
                }
            }
            let found = max_drawdown(&list, &days).unwrap();
            close(found.depth, deepest.0);
            assert_eq!(found.peak, deepest.1.checked_sub(1).map(|i| days[i]));
            assert_eq!(found.bottom, days[deepest.2 - 1]);
            let back = (deepest.2..path.len()).find(|&i| path[i] >= path[deepest.1]);
            assert_eq!(found.recovered, back.map(|i| days[i - 1]));
        }
    }

    #[test]
    fn tail_by_hand_and_by_minimising() {
        // The worst 3 of 60 days: -5%, -4% and -3%.
        let mut list = vec![0.01; 57];
        list.extend([-0.03, -0.05, -0.04]);
        let found = tail(&list, 0.05).unwrap();
        close(found.value_at_risk, 0.03);
        close(found.expected_shortfall, 0.04);
        // Of 50 days, two and a half: (5 + 4 + 3 / 2) / 2.5 = 4.2.
        let part = tail(&list[10..], 0.05).unwrap();
        close(part.expected_shortfall, 0.042);
        assert_eq!(tail(&list, 0.01), None);
        assert_eq!(tail(&[f64::NAN; 80], 0.05), None);

        let mut draws = Draws(4);
        for round in 0..100 {
            let list = draws.returns(60 + round);
            let found = tail(&list, 0.05).unwrap();
            // Rockafellar and Uryasev: the least of v + mean(loss over v) / 5%.
            let least = list
                .iter()
                .map(|v| {
                    let over = list.iter().map(|r| (v - r).max(0.0)).sum::<f64>();
                    -v + over / (0.05 * list.len() as f64)
                })
                .fold(f64::INFINITY, f64::min);
            close(found.expected_shortfall, least);
            assert!(found.expected_shortfall >= found.value_at_risk);
            let lost = list.iter().filter(|r| -**r > found.value_at_risk).count();
            assert!(lost as f64 <= 0.05 * list.len() as f64);
            let twice: Vec<f64> = list.iter().map(|r| 2.0 * r).collect();
            let twice = tail(&twice, 0.05).unwrap();
            close(twice.expected_shortfall, 2.0 * found.expected_shortfall);
        }
    }

    /// Ledoit and Wolf's intensity from raw moments, as in their own program.
    fn intensity(returns: &[Vec<f64>]) -> f64 {
        let (n, t) = (returns.len(), returns[0].len());
        let y: Vec<Vec<f64>> = returns
            .iter()
            .map(|list| list.iter().map(|r| r - mean(list)).collect())
            .collect();
        let moment = |i: usize, p: i32, j: usize, q: i32| {
            (0..t)
                .map(|d| y[i][d].powi(p) * y[j][d].powi(q))
                .sum::<f64>()
                / t as f64
        };
        let s = |i: usize, j: usize| moment(i, 1, j, 1);
        let mut usual = 0.0;
        for i in 0..n {
            for j in 0..i {
                usual += s(i, j) / (s(i, i) * s(j, j)).sqrt() / (n * (n - 1) / 2) as f64;
            }
        }
        let (mut phi, mut rho, mut gamma) = (0.0, 0.0, 0.0);
        for i in 0..n {
            for j in 0..n {
                let own = moment(i, 2, j, 2) - s(i, j).powi(2);
                phi += own;
                if i == j {
                    rho += own;
                } else {
                    let theta = moment(i, 3, j, 1) - s(i, i) * s(i, j);
                    rho += usual * (s(j, j) / s(i, i)).sqrt() * theta;
                    gamma += (usual * (s(i, i) * s(j, j)).sqrt() - s(i, j)).powi(2);
                }
            }
        }
        ((phi - rho) / gamma / t as f64).clamp(0.0, 1.0)
    }

    #[test]
    fn covariances_are_pulled_like_ledoit_and_wolf() {
        let mut draws = Draws(5);
        // Two holdings have one correlation: nothing to pull, and by hand the
        // covariance of 1, -1 with 2, -2 is 2.
        let wave = |size: f64| -> Vec<f64> {
            (0..60)
                .map(|i| if i % 2 == 0 { size } else { -size })
                .collect()
        };
        let pair = covariance(&[wave(0.01), wave(0.02)]).unwrap();
        assert_eq!(pair.shrinkage, 0.0);
        close(pair.matrix[0][1], 0.0002);
        close(pair.matrix[1][1], 0.0004);
        let mut seen = (1.0_f64, 0.0_f64);
        for round in 0..60 {
            let lists = draws.related(3 + round % 6, 60 + round * 5);
            let found = covariance(&lists).unwrap();
            close(found.shrinkage, intensity(&lists));
            seen = (seen.0.min(found.shrinkage), seen.1.max(found.shrinkage));
            for (i, row) in found.matrix.iter().enumerate() {
                let own = lists[i]
                    .iter()
                    .map(|r| (r - mean(&lists[i])).powi(2))
                    .sum::<f64>();
                close(row[i], own / lists[i].len() as f64);
                for (j, value) in row.iter().enumerate() {
                    close(*value, found.matrix[j][i]);
                }
            }
            for _ in 0..20 {
                let weights: Vec<f64> = (0..lists.len()).map(|_| draws.uniform() - 0.5).collect();
                assert!(
                    risk_shares(&weights, &found.matrix).is_some(),
                    "never negative"
                );
            }
        }
        assert!(seen.0 < 1.0 && seen.1 > 0.0, "{seen:?}");
    }

    #[test]
    fn risk_shares_by_hand_and_by_nudging_a_weight() {
        // Half each, variances 4 and 1, not related: 1 and 1/4 of 5/4.
        let (variance, shares) =
            risk_shares(&[0.5, 0.5], &[vec![4.0, 0.0], vec![0.0, 1.0]]).unwrap();
        close(variance, 1.25);
        close(shares[0], 0.8);
        assert_eq!(risk_shares(&[1.0], &[vec![1.0, 2.0]]), None);
        let mut draws = Draws(6);
        for round in 0..60 {
            let lists = draws.related(2 + round % 6, 100);
            let matrix = covariance(&lists).unwrap().matrix;
            let weights: Vec<f64> = lists.iter().map(|_| draws.uniform()).collect();
            let (variance, shares) = risk_shares(&weights, &matrix).unwrap();
            close(shares.iter().sum(), 1.0);
            for (i, share) in shares.iter().enumerate() {
                // Variance is a square, so a central difference is exact.
                let moved = |step: f64| {
                    let mut weights = weights.clone();
                    weights[i] += step;
                    let mut total = 0.0;
                    for a in 0..weights.len() {
                        for b in 0..weights.len() {
                            total += weights[a] * matrix[a][b] * weights[b];
                        }
                    }
                    total
                };
                let slope = (moved(0.25) - moved(-0.25)) / 0.5;
                close(*share, weights[i] * slope / (2.0 * variance));
            }
        }
    }

    #[test]
    fn sizes_come_with_their_doubt() {
        assert_eq!(volatility_target(0.1, 0.4, 1.0), Some(0.25));
        assert_eq!(volatility_target(0.1, 0.05, 1.0), Some(1.0));
        assert_eq!(volatility_target(0.1, 0.0, 1.0), None);
        // 100 days of +3% and -1%: average 1%, variance 0.0004 * 100 / 99.
        let list: Vec<f64> = (0..100)
            .map(|i| if i % 2 == 0 { 0.03 } else { -0.01 })
            .collect();
        let found = kelly(&list, 0.25).unwrap();
        close(found.full, 24.75);
        close(found.size, 24.75 / 4.0);
        close(
            found.range.0,
            24.75 - 2.0 / (0.04_f64 * 100.0 / 99.0).sqrt(),
        );
        assert!(found.warning.contains("goes on"));
        let mut draws = Draws(7);
        for _ in 0..50 {
            let list = draws.returns(200);
            let found = kelly(&list, 0.5).unwrap();
            // t of the average is the size over its error.
            let t = found.full / ((found.range.1 - found.range.0) / 4.0);
            let average = mean(&list);
            let raw = list.iter().map(|r| r * r).sum::<f64>() - 200.0 * average * average;
            close(t, average / (raw / 199.0 / 200.0).sqrt());
            assert_eq!(found.warning.contains("can't be told"), t.abs() <= 2.0);
            assert!(found.size >= 0.0);
            // Losing on average means no bet at all.
            let lost: Vec<f64> = list.iter().map(|r| r - average - 0.001).collect();
            assert_eq!(kelly(&lost, 0.5).unwrap().size, 0.0);
        }
        assert!(kelly(&[0.01; 100], 0.5).is_err() && kelly(&list, 1.5).is_err());
    }

    #[test]
    fn a_portfolio_is_measured_whole() {
        let mut draws = Draws(8);
        let market = draws.returns(300);
        let mut lists = draws.related(3, 300);
        let days = dates(300);
        let weights = [0.5, 0.3, 0.1];
        let found = portfolio(&weights, &lists, &market, &days).unwrap();
        assert_eq!((found.days, found.risk_shares.len()), (300, 3));
        close(found.risk_shares.iter().sum(), 1.0);
        close(found.correlations[1][1], 1.0);
        let whole: Vec<f64> = (0..300)
            .map(|d| 0.5 * lists[0][d] + 0.3 * lists[1][d] + 0.1 * lists[2][d])
            .collect();
        assert_eq!(found.beta, beta(&whole, &market).unwrap());
        assert_eq!(found.drawdown, max_drawdown(&whole, &days));

        // Holding only the market is the market, and half cash is half of it.
        let own =
            |weight| portfolio(&[weight], std::slice::from_ref(&market), &market, &days).unwrap();
        let (all, half) = (own(1.0), own(0.5));
        assert!((all.beta.beta - 1.0).abs() < 1e-12 && all.risk_shares == [1.0]);
        close(half.volatility, all.volatility / 2.0);
        close(half.tail.value_at_risk, all.tail.value_at_risk / 2.0);
        assert!(half.drawdown.unwrap().depth < all.drawdown.unwrap().depth);

        let refused = |weights: &[f64], lists: &[Vec<f64>], days: &[NaiveDate]| {
            portfolio(weights, lists, &market, days).unwrap_err()
        };
        assert!(refused(&[], &[], &days).contains("no holdings"));
        assert!(refused(&[1.0], &lists, &days).contains("1 weights for 3"));
        assert!(refused(&[f64::NAN, 1.0, 1.0], &lists, &days).contains("weights"));
        assert!(refused(&weights, &lists, &days[..299]).contains("299 dates"));
        let mut backwards = days.clone();
        backwards.swap(3, 4);
        assert!(refused(&weights, &lists, &backwards).contains("out of order"));
        let short: Vec<Vec<f64>> = lists.iter().map(|l| l[..30].to_vec()).collect();
        assert!(refused(&weights, &short, &days).contains("Only 30"));
        lists[1].pop();
        assert!(refused(&weights, &lists, &days).contains("holding 2"));
        lists[1].push(f64::NAN);
        assert!(refused(&weights, &lists, &days).contains("Impossible"));
        lists[1] = vec![0.001; 300];
        assert!(refused(&weights, &lists, &days).contains("never moved"));
    }
}
