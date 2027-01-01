//! Statistics for grading a signal: does what is on screen say anything about
//! what comes next, and how sure is that? Pure arithmetic, no network.
//!
//! The measurements themselves are ignored tests in `evalstats::measure`.

// Most of this is used by the measurements only, until the UI shows grades.
#![cfg_attr(not(test), allow(dead_code))]

#[cfg(test)]
pub(crate) mod measure;

use std::f64::consts::{E, EULER_GAMMA, PI};

/// Chance that a standard normal value is at most `x`.
pub(crate) fn normal_cdf(x: f64) -> f64 {
    if x.is_nan() {
        return f64::NAN;
    }
    let tail = upper_tail(x.abs());
    if x > 0.0 { 1.0 - tail } else { tail }
}

/// Chance of more than `x`, for `x >= 0`, accurate far into the tail.
fn upper_tail(x: f64) -> f64 {
    let density = (-0.5 * x * x).exp() / (2.0 * PI).sqrt();
    if density == 0.0 {
        return 0.0;
    }
    if x < 3.0 {
        // x + x^3/3 + x^5/(3*5) + ...
        let (mut term, mut sum, mut odd) = (x, x, 1.0);
        while term > sum * 1e-17 {
            odd += 2.0;
            term *= x * x / odd;
            sum += term;
        }
        return 0.5 - density * sum;
    }
    // Laplace's continued fraction, from the inside out.
    let fraction = (1..=200).rev().fold(x, |below, k| x + f64::from(k) / below);
    density / fraction
}

/// The value a standard normal stays under with chance `p`.
pub(crate) fn normal_inverse(p: f64) -> f64 {
    if !(0.0..=1.0).contains(&p) {
        return f64::NAN;
    }
    if p == 0.0 || p == 1.0 {
        return if p == 0.0 {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    if p > 0.5 {
        return -normal_inverse(1.0 - p);
    }
    // Newton on the logarithm, which is concave, so it cannot overshoot far.
    let mut x = if p < 0.02 {
        -(-2.0 * p.ln()).sqrt()
    } else {
        0.0
    };
    for _ in 0..100 {
        let chance = normal_cdf(x);
        let density = (-0.5 * x * x).exp() / (2.0 * PI).sqrt();
        let step = (chance / p).ln() * chance / density;
        x -= step;
        if step.abs() <= 1e-15 * x.abs().max(1.0) {
            break;
        }
    }
    x
}

/// Chance of a value at least this large when the null is true.
pub(crate) fn chi_square_p(statistic: f64, degrees: u8) -> f64 {
    if statistic.is_nan() {
        return f64::NAN;
    }
    let statistic = statistic.max(0.0);
    match degrees {
        1 => 2.0 * upper_tail(statistic.sqrt()),
        2 => (-statistic / 2.0).exp(),
        _ => f64::NAN,
    }
}

pub(crate) fn mean(values: &[f64]) -> f64 {
    values.iter().sum::<f64>() / values.len() as f64
}

/// Ranks from 1; equal values share the average of their ranks.
fn ranks(values: &[f64]) -> Vec<f64> {
    let mut order: Vec<usize> = (0..values.len()).collect();
    order.sort_by(|&a, &b| values[a].total_cmp(&values[b]));
    let mut ranks = vec![0.0; values.len()];
    let mut start = 0;
    while start < order.len() {
        let mut end = start + 1;
        while end < order.len() && values[order[end]] == values[order[start]] {
            end += 1;
        }
        for &index in &order[start..end] {
            ranks[index] = (start + 1 + end) as f64 / 2.0;
        }
        start = end;
    }
    ranks
}

/// Pearson correlation; `None` when either side never changes.
pub(crate) fn correlation(a: &[f64], b: &[f64]) -> Option<f64> {
    if a.len() != b.len() || a.len() < 2 {
        return None;
    }
    let (ma, mb) = (mean(a), mean(b));
    let (mut ab, mut aa, mut bb) = (0.0, 0.0, 0.0);
    for (x, y) in a.iter().zip(b) {
        ab += (x - ma) * (y - mb);
        aa += (x - ma).powi(2);
        bb += (y - mb).powi(2);
    }
    (aa > 0.0 && bb > 0.0).then(|| (ab / (aa.sqrt() * bb.sqrt())).clamp(-1.0, 1.0))
}

/// Spearman rank correlation of a signal with what came after: the rank IC.
pub(crate) fn rank_ic(signal: &[f64], outcome: &[f64]) -> Option<f64> {
    correlation(&ranks(signal), &ranks(outcome))
}

/// Newey-West standard error of a mean, for values that overlap in time.
/// Bartlett weights, no small-sample correction.
pub(crate) fn newey_west_error(values: &[f64], lag: usize) -> f64 {
    let average = mean(values);
    let centred: Vec<f64> = values.iter().map(|value| value - average).collect();
    let count = values.len() as f64;
    let covariance = |lag: usize| {
        centred[lag..]
            .iter()
            .zip(&centred)
            .map(|(a, b)| a * b)
            .sum::<f64>()
            / count
    };
    let lag = lag.min(values.len().saturating_sub(1));
    let long_run = covariance(0)
        + 2.0
            * (1..=lag)
                .map(|step| (1.0 - step as f64 / (lag + 1) as f64) * covariance(step))
                .sum::<f64>();
    // `max` would turn a missing number into no error at all.
    if long_run.is_nan() {
        return f64::NAN;
    }
    (long_run.max(0.0) / count).sqrt()
}

/// Standard error of a mean when values in one cluster move together. Scaled
/// by G/(G-1) for G clusters; `None` with fewer than two.
pub(crate) fn clustered_error(values: &[f64], clusters: &[u64]) -> Option<f64> {
    if values.len() != clusters.len() {
        return None;
    }
    let average = mean(values);
    let mut sums = std::collections::BTreeMap::new();
    for (value, cluster) in values.iter().zip(clusters) {
        *sums.entry(cluster).or_insert(0.0) += value - average;
    }
    let groups = sums.len() as f64;
    let squares: f64 = sums.values().map(|sum| sum * sum).sum();
    (sums.len() > 1).then(|| (squares * groups / (groups - 1.0)).sqrt() / values.len() as f64)
}

/// A likelihood-ratio statistic and its p-value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Test {
    pub(crate) statistic: f64,
    pub(crate) p: f64,
}

impl Test {
    fn new(statistic: f64, degrees: u8) -> Self {
        // Rounding can leave a hair under zero.
        let statistic = statistic.max(0.0);
        Self {
            statistic,
            p: chi_square_p(statistic, degrees),
        }
    }
}

/// `count * ln(chance)`, where nothing happening costs nothing.
fn log_likelihood(count: f64, chance: f64) -> f64 {
    if count == 0.0 {
        0.0
    } else {
        count * chance.ln()
    }
}

/// Kupiec: is the share of breaches the promised one? `None` without data.
pub(crate) fn kupiec(breaches: usize, total: usize, promised: f64) -> Option<Test> {
    if total == 0 || breaches > total || !(promised > 0.0 && promised < 1.0) {
        return None;
    }
    let (hit, miss) = (breaches as f64, (total - breaches) as f64);
    let seen = hit / total as f64;
    let null = log_likelihood(hit, promised) + log_likelihood(miss, 1.0 - promised);
    let fitted = log_likelihood(hit, seen) + log_likelihood(miss, 1.0 - seen);
    Some(Test::new(2.0 * (fitted - null), 1))
}

/// Christoffersen: does a breach make the next one likelier?
pub(crate) fn independence(breaches: &[bool]) -> Option<Test> {
    let mut counts = [[0.0; 2]; 2];
    for pair in breaches.windows(2) {
        counts[usize::from(pair[0])][usize::from(pair[1])] += 1.0;
    }
    if breaches.len() < 2 {
        return None;
    }
    let share = |[no, yes]: [f64; 2]| {
        if no + yes > 0.0 {
            yes / (no + yes)
        } else {
            0.0
        }
    };
    let fit = |[no, yes]: [f64; 2], p: f64| log_likelihood(no, 1.0 - p) + log_likelihood(yes, p);
    let together = [counts[0][0] + counts[1][0], counts[0][1] + counts[1][1]];
    let apart = fit(counts[0], share(counts[0])) + fit(counts[1], share(counts[1]));
    Some(Test::new(2.0 * (apart - fit(together, share(together))), 1))
}

/// Christoffersen's joint test of the right share and no clustering. The first
/// value only sets the starting state, so it is not counted.
pub(crate) fn conditional_coverage(breaches: &[bool], promised: f64) -> Option<Test> {
    let later = breaches.get(1..)?;
    let hits = later.iter().filter(|breach| **breach).count();
    let coverage = kupiec(hits, later.len(), promised)?;
    let apart = independence(breaches)?;
    Some(Test::new(coverage.statistic + apart.statistic, 2))
}

/// Mean over standard deviation of the values, their skew and raw kurtosis
/// (3 for a normal), all with population moments.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Moments {
    pub(crate) sharpe: f64,
    pub(crate) skew: f64,
    pub(crate) kurtosis: f64,
}

pub(crate) fn moments(returns: &[f64]) -> Option<Moments> {
    let average = mean(returns);
    let power =
        |n: i32| returns.iter().map(|r| (r - average).powi(n)).sum::<f64>() / returns.len() as f64;
    let variance = power(2);
    // Rounding gives equal returns a tiny spread, and so an enormous ratio.
    (variance > (average.abs() * 1e-12).powi(2)).then(|| Moments {
        sharpe: average / variance.sqrt(),
        skew: power(3) / variance.powf(1.5),
        kurtosis: power(4) / (variance * variance),
    })
}

/// Chance that the true Sharpe ratio is above `target` (Bailey and Lopez de
/// Prado). Both ratios are per period, over `periods` returns.
pub(crate) fn probabilistic_sharpe(found: Moments, target: f64, periods: usize) -> Option<f64> {
    let Moments {
        sharpe,
        skew,
        kurtosis,
    } = found;
    let spread = 1.0 - skew * sharpe + (kurtosis - 1.0) / 4.0 * sharpe * sharpe;
    (periods > 1 && spread > 0.0)
        .then(|| normal_cdf((sharpe - target) * (periods as f64 - 1.0).sqrt() / spread.sqrt()))
}

/// The best Sharpe ratio to expect from `trials` tries that have no edge.
pub(crate) fn lucky_sharpe(trial_variance: f64, trials: usize) -> f64 {
    if trials < 2 {
        return 0.0;
    }
    let count = trials as f64;
    trial_variance.sqrt()
        * ((1.0 - EULER_GAMMA) * normal_inverse(1.0 - 1.0 / count)
            + EULER_GAMMA * normal_inverse(1.0 - 1.0 / (count * E)))
}

/// The probabilistic Sharpe ratio against the luckiest of `trials` tries.
pub(crate) fn deflated_sharpe(
    found: Moments,
    periods: usize,
    trial_variance: f64,
    trials: usize,
) -> Option<f64> {
    probabilistic_sharpe(found, lucky_sharpe(trial_variance, trials), periods)
}

/// How far to trust a signal. The rule was written down before measuring:
/// supported needs t of 3 in the promised direction, in both halves of the
/// sample and after costs; weak needs t of 2. A range is weak when its average
/// is within two points of the promise and supported only if it also holds
/// from year to year.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Grade {
    /// No signal has earned it yet.
    #[allow(dead_code)]
    Supported,
    Weak,
    NoEdge,
    Untested,
}

impl Grade {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Supported => "SUPPORTED",
            Self::Weak => "WEAK",
            Self::NoEdge => "NO EDGE",
            Self::Untested => "UNTESTED",
        }
    }
}

/// What a measurement found, for the screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Evidence {
    pub(crate) grade: Grade,
    /// Stock-days, trades or windows. They overlap and move together, which
    /// `error` allows for.
    pub(crate) sample: usize,
    pub(crate) effect: f64,
    pub(crate) error: f64,
    /// What `effect` and `error` are counted in.
    pub(crate) unit: &'static str,
    /// Trading days ahead.
    pub(crate) horizon: usize,
    pub(crate) note: &'static str,
}

impl Evidence {
    /// The unit, set apart from the number unless it is a percent sign.
    pub(crate) fn unit_text(&self) -> String {
        match self.unit.strip_prefix('%') {
            Some(rest) => format!("%{rest}"),
            None => format!(" {}", self.unit),
        }
    }
}

/// Something on screen that has been measured, or should be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Signal {
    BiasStrong,
    BiasWeak,
    /// The chart verdict on daily candles.
    VerdictGood,
    VerdictBad,
    /// The entry badge on daily candles, on any day it is on screen.
    Entry,
    Oversold,
    Overbought,
    /// The prior week's low reclaimed, traded with its stop and target.
    WeekLow,
    /// The five-day price range.
    Range,
    /// The usual size of a day's move.
    UsualMove,
    /// VOLATILE or CALM.
    Regime,
    /// The verdict or the entry badge on candles shorter than a day.
    Intraday,
}

/// Signals, sides and horizons looked at to get these figures. With this many
/// tries the best of them reaches t of about 2.5 by luck alone.
pub(crate) const TRIALS: usize = 95;

/// The measured figures. All but `Intraday` are copied from the output of
/// `EVAL_DATA=<folder> cargo test --release eval_ -- --ignored --nocapture`
/// on Yahoo's daily prices for March 2015 to December 2026. Effects are the
/// mean return after the signal less that of any day, before costs of 0.1%.
pub(crate) fn evidence_for(signal: Signal) -> Evidence {
    const STOCKS: &str = "63 large US stocks that still trade today, so failed companies are \
missing; 95 trials";
    let gap = |sample, effect, error| Evidence {
        grade: Grade::NoEdge,
        sample,
        effect,
        error,
        unit: "% over any 5 days",
        horizon: 5,
        note: STOCKS,
    };
    match signal {
        Signal::BiasStrong => gap(68_381, -0.018, 0.058),
        Signal::BiasWeak => gap(54_184, 0.063, 0.083),
        Signal::VerdictGood => gap(53_314, -0.026, 0.067),
        Signal::VerdictBad => gap(47_670, 0.018, 0.068),
        Signal::Entry => gap(10_945, -0.166, 0.093),
        Signal::Oversold => gap(7_140, -0.028, 0.506),
        Signal::Overbought => gap(12_575, -0.021, 0.128),
        Signal::WeekLow => Evidence {
            unit: "R over random entries",
            note: "43% won; 63 large US stocks that still trade today, so failed companies are \
missing; 95 trials",
            ..gap(958, 0.045, 0.055)
        },
        Signal::Range => Evidence {
            // Right on average, but not steadily: see the note.
            grade: Grade::Weak,
            sample: 30_487,
            effect: 89.11,
            error: 0.62,
            unit: "% of prices ended inside, 90% promised",
            horizon: 5,
            note: "right on average but not in bad years: about 85% in 2018, 2020 and 2022, and \
84% to 93% for single stocks; in the crash of February 2020, 53 of 58 fell out below; only \
stocks that still trade today",
        },
        // Both from `eval_volatility`, for December 2016 to December 2026.
        Signal::UsualMove => Evidence {
            grade: Grade::Weak,
            sample: 152_446,
            effect: 1.077,
            error: 0.026,
            unit: "times the expected squared move, 1 is right",
            horizon: 1,
            note: "a little too small on average; 75% of days stayed within one usual move and 95% \
within two; better than a fixed five-year figure (t 2.8, and 3 was asked); only stocks that still \
trade today",
        },
        Signal::Regime => Evidence {
            grade: Grade::Weak,
            sample: 30_487,
            effect: 0.477,
            error: 0.163,
            unit: "of a five-year standard move, VOLATILE days over CALM ones",
            horizon: 1,
            note: "the next day's move was larger after VOLATILE (t 2.9, and 3 was asked), but no \
larger than the usual move already said (t 0.8); it says nothing about direction; only stocks that \
still trade today",
        },
        Signal::Intraday => Evidence {
            grade: Grade::Untested,
            sample: 0,
            effect: 0.0,
            error: 0.0,
            unit: "",
            horizon: 0,
            note: "measured on daily candles only",
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_that_mean_nothing_give_no_confident_answer() {
        assert_eq!(moments(&[0.1; 20]), None);
        assert_eq!(moments(&[-0.3; 7]), None);
        assert!(moments(&[0.1, 0.1 + 1e-9, 0.1]).is_some());
        assert!(newey_west_error(&[1.0, f64::NAN, 2.0], 1).is_nan());
        assert!(chi_square_p(f64::NAN, 1).is_nan());
    }

    #[test]
    fn grades_follow_from_their_figures() {
        use Signal::*;
        for signal in [
            BiasStrong,
            BiasWeak,
            VerdictGood,
            VerdictBad,
            Entry,
            Oversold,
            Overbought,
            WeekLow,
        ] {
            let found = evidence_for(signal);
            // Bearish signs promise a fall.
            let promised = match signal {
                BiasWeak | VerdictBad | Overbought => -1.0,
                _ => 1.0,
            };
            assert_eq!(found.grade, Grade::NoEdge);
            assert!(promised * found.effect / found.error < 2.0, "{signal:?}");
            assert!(found.sample > 0 && found.note.contains("still trade today"));
            assert!(found.note.contains(&format!("{TRIALS} trials")));
        }
        let range = evidence_for(Range);
        assert_eq!(range.grade.label(), "WEAK");
        // A less certain figure must not pass more easily.
        assert!((range.effect - 90.0).abs() + 1.645 * range.error < 2.0);
        assert_eq!(evidence_for(Intraday).grade.label(), "UNTESTED");
        let regime = evidence_for(Regime);
        let t = regime.effect / regime.error;
        assert!(regime.grade == Grade::Weak && (2.0..3.0).contains(&t));
        // t against the fixed figure is 2.81, under the 3 that was asked.
        let usual = evidence_for(UsualMove);
        assert!(usual.grade == Grade::Weak && (0.9..1.1).contains(&usual.effect));
    }

    /// SplitMix64, so every run sees the same cases.
    pub(super) struct Draws(pub(super) u64);

    impl Draws {
        pub(super) fn uniform(&mut self) -> f64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut value = self.0;
            value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            ((value ^ (value >> 31)) >> 11) as f64 / (1u64 << 53) as f64
        }

        fn list(&mut self, count: usize) -> Vec<f64> {
            (0..count).map(|_| self.uniform() - 0.4).collect()
        }
    }

    #[track_caller]
    fn close(a: f64, b: f64) {
        let gap = (a - b).abs();
        assert!(gap <= 1e-8 * a.abs().max(b.abs()) || gap < 1e-13, "{a} {b}");
    }

    /// The chance above `x` by Simpson's rule on the bell curve.
    fn tail_by_area(x: f64) -> f64 {
        const STEPS: usize = 40_000;
        let width = 12.0 / STEPS as f64;
        let bell = |x: f64| (-0.5 * x * x).exp() / (2.0 * PI).sqrt();
        let inner: f64 = (1..STEPS)
            .map(|i| bell(x + i as f64 * width) * if i % 2 == 1 { 4.0 } else { 2.0 })
            .sum();
        (bell(x) + inner + bell(x + 12.0)) * width / 3.0
    }

    #[test]
    fn normal_cdf_matches_tables_and_the_area() {
        // Printed tables: 1.96 leaves 2.5%, one deviation 84.13%.
        assert!((normal_cdf(1.959_963_984_540_054) - 0.975).abs() < 1e-12);
        assert!((normal_cdf(1.0) - 0.841_344_746_068_543).abs() < 1e-12);
        assert_eq!(normal_cdf(0.0), 0.5);
        for i in 0..=80 {
            let x = f64::from(i) * 0.1;
            close(normal_cdf(-x), tail_by_area(x));
        }
        let mut last = 0.0;
        for i in -400..=400 {
            let x = f64::from(i) * 0.02;
            let chance = normal_cdf(x);
            assert!(chance > last || chance == 1.0);
            assert!((chance + normal_cdf(-x) - 1.0).abs() < 1e-14);
            last = chance;
        }
    }

    #[test]
    fn normal_inverse_undoes_the_cdf() {
        assert!((normal_inverse(0.975) - 1.959_963_984_540_054).abs() < 1e-10);
        assert!(normal_inverse(0.5).abs() < 1e-12);
        assert!(normal_inverse(1.5).is_nan() && normal_inverse(0.0) == f64::NEG_INFINITY);
        let mut draws = Draws(1);
        for _ in 0..40 {
            let p = draws.uniform() * 0.499 + 1e-6;
            let x = normal_inverse(p);
            close(normal_cdf(x), p);
            assert!((normal_inverse(1.0 - p) + x).abs() < 1e-8);
            // Bisection on the area instead.
            let (mut low, mut high) = (-6.0, 0.0);
            for _ in 0..45 {
                let middle = (low + high) / 2.0;
                if tail_by_area(-middle) < p {
                    low = middle;
                } else {
                    high = middle;
                }
            }
            assert!((x - low).abs() < 1e-8 * x.abs().max(1.0), "{x} {low}");
        }
        close(normal_cdf(normal_inverse(1e-12)), 1e-12);
    }

    #[test]
    fn chi_square_matches_tables() {
        // The 5% points in every table: 3.841 and 5.991.
        assert!((chi_square_p(3.841_458_820_694_124, 1) - 0.05).abs() < 1e-10);
        assert!((chi_square_p(5.991_464_547_107_979, 2) - 0.05).abs() < 1e-10);
        assert_eq!(chi_square_p(0.0, 1), 1.0);
        for i in 1..60 {
            let x = f64::from(i) * 0.25;
            close(chi_square_p(x, 1), 2.0 * tail_by_area(x.sqrt()));
            // Two degrees are two squares: integrate one out.
            const STEPS: usize = 4_000;
            let top = x.sqrt();
            let width = PI / 2.0 / STEPS as f64;
            let part = |a: f64| {
                let z = top * a.sin();
                let rest = (x - z * z).max(0.0).sqrt();
                (-0.5 * z * z).exp() / (2.0 * PI).sqrt()
                    * (1.0 - 2.0 * upper_tail(rest))
                    * top
                    * a.cos()
            };
            let inner: f64 = (1..STEPS)
                .map(|i| part(i as f64 * width) * if i % 2 == 1 { 4.0 } else { 2.0 })
                .sum();
            let inside = 2.0 * (part(0.0) + inner + part(PI / 2.0)) * width / 3.0;
            close(1.0 - chi_square_p(x, 2), inside);
        }
    }

    #[test]
    fn rank_ic_by_hand_and_by_counting() {
        // Rank gaps 0, 1, 1, 0: 1 - 6 * 2 / (4 * 15) = 0.8.
        close(
            rank_ic(&[1.0, 2.0, 3.0, 4.0], &[10.0, 30.0, 20.0, 99.0]).unwrap(),
            0.8,
        );
        assert_eq!(ranks(&[5.0, 1.0, 5.0]), [2.5, 1.0, 2.5]);
        assert_eq!(rank_ic(&[1.0, 1.0], &[1.0, 2.0]), None);
        // Counting pairs: a rank is 1 + how many are smaller + half the ties.
        let count = |list: &[f64]| -> Vec<f64> {
            let half = |x: f64, y: f64| match y.total_cmp(&x) {
                std::cmp::Ordering::Less => 2.0,
                std::cmp::Ordering::Equal => 1.0,
                std::cmp::Ordering::Greater => 0.0,
            };
            list.iter()
                .map(|x| list.iter().map(|y| half(*x, *y)).sum::<f64>() / 2.0 + 0.5)
                .collect()
        };
        let mut draws = Draws(2);
        for round in 0..200 {
            let size = 3 + round % 40;
            // Coarse steps make ties.
            let a: Vec<f64> = draws
                .list(size)
                .iter()
                .map(|x| (x * 8.0).round() + 0.0)
                .collect();
            let b = draws.list(size);
            let Some(ic) = rank_ic(&a, &b) else { continue };
            let (ra, rb) = (count(&a), count(&b));
            // Covariance as half the mean product of gaps between pairs.
            let gaps = |x: &[f64], y: &[f64]| -> f64 {
                (0..size)
                    .flat_map(|i| (0..size).map(move |j| (i, j)))
                    .map(|(i, j)| (x[i] - x[j]) * (y[i] - y[j]))
                    .sum()
            };
            close(
                ic,
                gaps(&ra, &rb) / (gaps(&ra, &ra) * gaps(&rb, &rb)).sqrt(),
            );
            assert!((-1.0..=1.0).contains(&ic));
            // Only the order matters, and turning it round flips the sign.
            let bent: Vec<f64> = b.iter().map(|x| x.exp() * 3.0).collect();
            close(rank_ic(&a, &bent).unwrap(), ic);
            let turned: Vec<f64> = b.iter().map(|x| -x).collect();
            close(rank_ic(&a, &turned).unwrap(), -ic);
        }
    }

    #[test]
    fn newey_west_by_hand_and_pair_by_pair() {
        // 1, 2, 3, 6 less 3: variance 14/4, lag one (2 + 0 + 0)/4, weight a half.
        close(
            newey_west_error(&[1.0, 2.0, 3.0, 6.0], 1),
            ((3.5 + 2.0 * 0.5 * 0.5) / 4.0_f64).sqrt(),
        );
        let mut draws = Draws(3);
        for round in 0..100 {
            let list = draws.list(5 + round);
            let lag = round % 9;
            let average = mean(&list);
            let mut sum = 0.0;
            for (i, a) in list.iter().enumerate() {
                for (j, b) in list.iter().enumerate() {
                    let weight = 1.0 - i.abs_diff(j) as f64 / (lag + 1) as f64;
                    sum += weight.max(0.0) * (a - average) * (b - average);
                }
            }
            let error = newey_west_error(&list, lag);
            close(error, sum.max(0.0).sqrt() / list.len() as f64);
            // Shifting changes nothing and scaling scales.
            let moved: Vec<f64> = list.iter().map(|x| 5.0 - 2.0 * x).collect();
            close(newey_west_error(&moved, lag), 2.0 * error);
        }
    }

    #[test]
    fn clustered_error_by_hand_and_pair_by_pair() {
        // Gaps from the mean of 3 are -2, -1 | 0, 3: sums -3 and 3, so
        // sqrt(18 * 2 / 1) / 4 = 1.5.
        close(
            clustered_error(&[1.0, 2.0, 3.0, 6.0], &[7, 7, 8, 8]).unwrap(),
            1.5,
        );
        assert_eq!(clustered_error(&[1.0, 2.0], &[1, 1]), None);
        let mut draws = Draws(4);
        for round in 0..100_usize {
            let list = draws.list(20 + round);
            let groups = 2 + (round as u64) % 7;
            let clusters: Vec<u64> = (0..list.len() as u64).map(|i| i % groups).collect();
            let average = mean(&list);
            let mut sum = 0.0;
            for (i, a) in list.iter().enumerate() {
                for (j, b) in list.iter().enumerate() {
                    if clusters[i] == clusters[j] {
                        sum += (a - average) * (b - average);
                    }
                }
            }
            let g = groups as f64;
            let expected = (sum * g / (g - 1.0)).sqrt() / list.len() as f64;
            close(clustered_error(&list, &clusters).unwrap(), expected);
            // Alone in its cluster each value is independent.
            let alone: Vec<u64> = (0..list.len() as u64).collect();
            let n = list.len() as f64;
            let plain =
                (list.iter().map(|x| (x - average).powi(2)).sum::<f64>() / (n * (n - 1.0))).sqrt();
            close(clustered_error(&list, &alone).unwrap(), plain);
        }
    }

    /// Relative entropy form: 2n * KL(seen, expected).
    fn divergence(count: f64, seen: f64, expected: f64) -> f64 {
        let part = |a: f64, b: f64| if a > 0.0 { a * (a / b).ln() } else { 0.0 };
        2.0 * count * (part(seen, expected) + part(1.0 - seen, 1.0 - expected))
    }

    #[test]
    fn kupiec_by_hand_and_as_a_divergence() {
        // 10 breaches in 100 where 5 were promised:
        // 2 * (10 ln 2 + 90 ln(0.90 / 0.95)) = 13.86294 - 9.73210 = 4.13084.
        let test = kupiec(10, 100, 0.05).unwrap();
        assert!((test.statistic - 4.130_84).abs() < 1e-4, "{test:?}");
        assert!((0.04..0.05).contains(&test.p));
        assert!(kupiec(0, 0, 0.05).is_none());
        for total in [1, 20, 250, 5000] {
            let mut lowest = (f64::INFINITY, 0);
            for hits in 0..=total.min(600) {
                let test = kupiec(hits, total, 0.1).unwrap();
                let seen = hits as f64 / total as f64;
                close(test.statistic, divergence(total as f64, seen, 0.1).max(0.0));
                assert!((0.0..=1.0).contains(&test.p));
                if test.statistic < lowest.0 {
                    lowest = (test.statistic, hits);
                }
            }
            assert_eq!(lowest.1, total / 10, "best at the promised share");
        }
    }

    #[test]
    fn christoffersen_by_hand_and_as_a_divergence() {
        // N N N Y Y Y N: moves NN 2, NY 1, YY 2, YN 1. Half of the six end in
        // a breach. 2 * (4 ln(2/3) + 2 ln(1/3) - 6 ln(1/2)) = 0.67959.
        let days = [false, false, false, true, true, true, false];
        let test = independence(&days).unwrap();
        let by_hand =
            2.0 * (4.0 * (2.0_f64 / 3.0).ln() + 2.0 * (1.0_f64 / 3.0).ln() - 6.0 * 0.5_f64.ln());
        close(test.statistic, by_hand);
        assert!((by_hand - 0.679_59).abs() < 1e-4);
        let mut draws = Draws(5);
        for round in 0..200 {
            let days: Vec<bool> = (0..30 + round).map(|_| draws.uniform() < 0.2).collect();
            let later = |state: bool| -> Vec<bool> {
                days.windows(2)
                    .filter(|pair| pair[0] == state)
                    .map(|pair| pair[1])
                    .collect()
            };
            let share = |list: &[bool]| {
                list.iter().filter(|x| **x).count() as f64 / list.len().max(1) as f64
            };
            let all = share(&days[1..]);
            let expected: f64 = [later(false), later(true)]
                .iter()
                .map(|list| divergence(list.len() as f64, share(list), all))
                .sum();
            let apart = independence(&days).unwrap();
            assert!((apart.statistic - expected).abs() <= 1e-8 * expected.max(1e-3));
            let both = conditional_coverage(&days, 0.1).unwrap();
            let joint: f64 = [later(false), later(true)]
                .iter()
                .map(|list| divergence(list.len() as f64, share(list), 0.1))
                .sum();
            assert!((both.statistic - joint).abs() <= 1e-8 * joint.max(1e-3));
            assert!(both.statistic >= apart.statistic);
        }
    }

    #[test]
    fn sharpe_by_hand_and_with_central_moments() {
        // -1, 0, 1, 4: mean 1, squares 4 1 0 9, cubes -8 -1 0 27.
        let found = moments(&[-1.0, 0.0, 1.0, 4.0]).unwrap();
        close(found.sharpe, 1.0 / 3.5_f64.sqrt());
        close(found.skew, 4.5 / 3.5_f64.powf(1.5));
        close(found.kurtosis, 24.5 / 12.25);
        assert_eq!(moments(&[2.0; 5]), None);

        // Normal returns, ratio 0.1 a day over 101 days: 1 / sqrt(1.005).
        let normal = Moments {
            sharpe: 0.1,
            skew: 0.0,
            kurtosis: 3.0,
        };
        let chance = probabilistic_sharpe(normal, 0.0, 101).unwrap();
        close(chance, 1.0 - tail_by_area(1.0 / 1.005_f64.sqrt()));
        close(probabilistic_sharpe(normal, 0.1, 500).unwrap(), 0.5);

        // Ten tries: PhiInv(0.9) = 1.2815516 and PhiInv(1 - 1/(10e)) = 1.7892.
        let lucky = lucky_sharpe(0.04, 10);
        assert!((lucky - 0.2 * (0.422_784 * 1.281_552 + (1.0 - 0.422_784) * 1.789_2)).abs() < 1e-4);
        assert_eq!(lucky_sharpe(0.04, 1), 0.0);

        // The worked example in Bailey and Lopez de Prado: a yearly ratio of
        // 2.5 over 1250 days, 46 tries, gives 0.9505. The skew, kurtosis and
        // variance here were not read from the paper: they are from memory,
        // and reproduce the result it prints.
        let example = Moments {
            sharpe: 2.5 / 250.0_f64.sqrt(),
            skew: -3.0,
            kurtosis: 10.0,
        };
        let printed = deflated_sharpe(example, 1250, 0.5 / 250.0, 46).unwrap();
        assert!((printed - 0.9505).abs() < 1e-4, "{printed}");

        let mut draws = Draws(6);
        for round in 0..50 {
            let list = draws.list(30 + round);
            let found = moments(&list).unwrap();
            // Raw moments instead of centred ones.
            let n = list.len() as f64;
            let raw = |k: i32| list.iter().map(|x| x.powi(k)).sum::<f64>() / n;
            let (m, s) = (raw(1), (raw(2) - raw(1).powi(2)).sqrt());
            let third = raw(3) - 3.0 * m * raw(2) + 2.0 * m.powi(3);
            let fourth = raw(4) - 4.0 * m * raw(3) + 6.0 * m * m * raw(2) - 3.0 * m.powi(4);
            close(found.sharpe, m / s);
            assert!((found.skew - third / s.powi(3)).abs() < 1e-8);
            close(found.kurtosis, fourth / s.powi(4));
            let sr = m / s;
            let z = sr * (n - 1.0).sqrt()
                / (1.0 - third / s.powi(3) * sr + (fourth / s.powi(4) - 1.0) / 4.0 * sr * sr)
                    .sqrt();
            let plain = probabilistic_sharpe(found, 0.0, list.len()).unwrap();
            close(1.0 - plain, tail_by_area(z));
            // More tries can only make a result less convincing.
            let mut last = plain;
            for trials in [2, 5, 50, 500] {
                let deflated = deflated_sharpe(found, list.len(), 0.01, trials).unwrap();
                assert!(deflated <= last);
                last = deflated;
            }
        }
    }
}
