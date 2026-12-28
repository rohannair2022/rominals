//! Compares the models in `quant`, and the Kalman line, with others on daily
//! prices saved from Yahoo. Run like `evalstats::measure`:
//! `EVAL_DATA=... cargo test --release eval_ -- --ignored --nocapture`.

use super::*;
use crate::api::yahoo::Candle;
use crate::evalstats::measure::{Stock, in_parallel, load_all};
use crate::evalstats::newey_west_error;
use crate::tui::indicators::{KALMAN_NOISE, kalman_steps};
use std::collections::BTreeMap;

/// Five years of days, as the app has.
const HISTORY: usize = 1_256;

fn candles(stock: &Stock) -> Vec<Candle> {
    stock.bars.iter().map(|bar| bar.candle).collect()
}

/// The day's place in the benchmark's days.
fn place(spy: &Stock, stock: &Stock, index: usize) -> Option<usize> {
    let date = stock.bars[index].date;
    spy.bars.binary_search_by_key(&date, |bar| bar.date).ok()
}

/// Lowest `cost` near `start`: Nelder and Mead's moving triangle.
fn descend(start: [f64; 2], tries: usize, cost: impl Fn([f64; 2]) -> f64) -> ([f64; 2], f64) {
    let near = |step: [f64; 2]| {
        let point = [start[0] + step[0], start[1] + step[1]];
        (point, cost(point))
    };
    let mut corners = [near([0.0, 0.0]), near([0.4, 0.0]), near([0.0, 0.4])];
    for _ in 0..tries {
        corners.sort_by(|a, b| a.1.total_cmp(&b.1));
        let [best, middle, worst] = corners;
        if worst.1 - best.1 < 1e-9 {
            break;
        }
        let centre = [0, 1].map(|i| (best.0[i] + middle.0[i]) / 2.0);
        let along = |far: f64| {
            let point = [0, 1].map(|i| centre[i] + far * (worst.0[i] - centre[i]));
            (point, cost(point))
        };
        let mirrored = along(-1.0);
        corners[2] = if mirrored.1 < best.1 {
            let further = along(-2.0);
            if further.1 < mirrored.1 {
                further
            } else {
                mirrored
            }
        } else if mirrored.1 < middle.1 {
            mirrored
        } else {
            let inside = along(if mirrored.1 < worst.1 { -0.5 } else { 0.5 });
            if inside.1 < worst.1.min(mirrored.1) {
                inside
            } else {
                corners[1] = {
                    let point = [0, 1].map(|i| (best.0[i] + middle.0[i]) / 2.0);
                    (point, cost(point))
                };
                let point = [0, 1].map(|i| (best.0[i] + worst.0[i]) / 2.0);
                (point, cost(point))
            }
        };
    }
    corners.sort_by(|a, b| a.1.total_cmp(&b.1));
    corners[0]
}

/// Any two numbers as a valid alpha and beta.
fn squash([together, part]: [f64; 2]) -> (f64, f64) {
    let share = |x: f64| 1.0 / (1.0 + (-x).exp());
    let persistence = 0.9999 * share(together);
    let alpha = persistence * share(part);
    (alpha, persistence - alpha)
}

fn unsquash(alpha: f64, beta: f64) -> [f64; 2] {
    let back = |p: f64| {
        let p = p.clamp(1e-4, 1.0 - 1e-4);
        (p / (1.0 - p)).ln()
    };
    [back((alpha + beta) / 0.9999), back(alpha / (alpha + beta))]
}

/// The app's fit, then the best point near it.
fn finer(returns: &[f64], grid: &Garch) -> Garch {
    let (changes, long_run) = centred(returns);
    let start = unsquash(grid.alpha, grid.beta);
    let (point, cost) = descend(start, 60, |point| {
        let (alpha, beta) = squash(point);
        Garch::cost(&changes, long_run, alpha, beta)
    });
    let (alpha, beta) = squash(point);
    if cost < Garch::cost(&changes, long_run, grid.alpha, grid.beta) {
        Garch::with(&changes, long_run, alpha, beta)
    } else {
        Garch::with(&changes, long_run, grid.alpha, grid.beta)
    }
}

#[test]
fn the_finer_search_finds_known_lows() {
    let bowl = |[x, y]: [f64; 2]| (x - 3.0).powi(2) + 5.0 * (y + 1.0).powi(2) + x * y;
    // By hand: 2(x - 3) + y = 0 and 10(y + 1) + x = 0, so x = 70/19.
    let (point, _) = descend([0.0, 0.0], 400, bowl);
    assert!((point[0] - 70.0 / 19.0).abs() < 1e-3, "{point:?}");
    assert!((point[1] + 26.0 / 19.0).abs() < 1e-3, "{point:?}");
    let (alpha, beta) = squash(unsquash(0.08, 0.9));
    assert!((alpha - 0.08).abs() < 1e-12 && (beta - 0.9).abs() < 1e-12);
}

#[test]
#[ignore = "needs EVAL_DATA"]
fn eval_garch_search() {
    let (_, stocks) = load_all();
    let found = in_parallel(&stocks, |_, stock| {
        let candles = candles(stock);
        let mut rows = Vec::new();
        for end in (HISTORY..=candles.len()).step_by(252) {
            let returns = returns(&candles[end - HISTORY..end]);
            let grid = Garch::fit(&returns).unwrap();
            let (changes, long_run) = centred(&returns);
            let mut best = f64::INFINITY;
            let mut at = (0.0, 0.0);
            let (alpha, beta) = (grid.alpha, grid.beta);
            for (alpha, beta) in [
                (alpha.max(0.001), beta),
                (0.05, 0.9),
                (0.1, 0.5),
                (0.3, 0.3),
                (0.02, 0.97),
                (0.02, 0.2),
            ] {
                let (point, cost) = descend(unsquash(alpha, beta), 400, |point| {
                    let (alpha, beta) = squash(point);
                    Garch::cost(&changes, long_run, alpha, beta)
                });
                if cost < best {
                    (best, at) = (cost, squash(point));
                }
            }
            let gap = Garch::cost(&changes, long_run, alpha, beta) - best;
            let fine = Garch::with(&changes, long_run, at.0, at.1);
            let near = finer(&returns, &grid);
            let missed = Garch::cost(&changes, long_run, near.alpha, near.beta) - best;
            let ratio = (grid.next_variance / fine.next_variance).sqrt();
            rows.push([gap, ratio, alpha + beta, at.0 + at.1, alpha, at.0, missed]);
        }
        rows
    });
    let part = |of: fn(&[f64; 7]) -> f64| {
        let mut list: Vec<f64> = found.iter().map(of).collect();
        list.sort_by(f64::total_cmp);
        [0.0, 0.05, 0.5, 0.95, 1.0].map(|p| list[(p * (list.len() - 1) as f64) as usize])
    };
    println!("{} fits; least, 5%, middle, 95%, most", found.len());
    println!(
        "-2 log likelihood above the best found {:.3?}",
        part(|r| r[0])
    );
    println!("next move, grid / best {:.4?}", part(|r| r[1]));
    println!(
        "persistence grid {:.4?} best {:.4?}",
        part(|r| r[2]),
        part(|r| r[3])
    );
    println!(
        "alpha grid {:.4?} best {:.4?}",
        part(|r| r[4]),
        part(|r| r[5])
    );
    println!(
        "the quick search above the best found {:.3?}",
        part(|r| r[6])
    );
}

const MODELS: [&str; 7] = [
    "GARCH, grid",
    "GARCH, finer",
    "EWMA 0.94",
    "HAR on ranges",
    "last 20 days",
    "GARCH and HAR",
    "flat 5 years",
];

#[test]
fn least_squares_finds_the_line() {
    let rows: Vec<_> = (0..20)
        .map(|i| {
            let x = f64::from(i);
            let row = [1.0, x, x * x, (x * 0.7).sin()];
            (row, 2.0 - 3.0 * row[1] + 0.5 * row[2] + 4.0 * row[3])
        })
        .collect();
    let found = least_squares(&rows).unwrap();
    for (a, b) in found.iter().zip([2.0, -3.0, 0.5, 4.0]) {
        assert!((a - b).abs() < 1e-8);
    }
    assert_eq!(least_squares(&vec![([1.0, 2.0, 4.0, 8.0], 1.0); 9]), None);
}

struct Day {
    day: usize,
    /// QLIKE of each model for the next day, and for the next five.
    one: [f64; MODELS.len()],
    five: Option<[f64; MODELS.len()]>,
    /// Next squared move over GARCH's variance, and over the one on screen.
    ratio: f64,
    shown: f64,
    /// Next move over the five-year deviation.
    size: f64,
    volatile: Option<bool>,
}

fn days(spy: &Stock, stocks: &[Stock]) -> Vec<Day> {
    in_parallel(stocks, |_, stock| {
        let candles = candles(stock);
        let mut rows = Vec::new();
        for end in HISTORY..candles.len() {
            let Some(day) = place(spy, stock, end - 1) else {
                continue;
            };
            let known = &candles[end - HISTORY..end];
            let past = returns(known);
            let average = mean(&past);
            let (changes, long_run) = centred(&past);
            let grid = Garch::fit(&past).unwrap();
            let fine = finer(&past, &grid);
            let ewma = changes
                .iter()
                .fold(long_run, |v, c| 0.94 * v + 0.06 * c * c);
            let recent = changes[changes.len() - 20..]
                .iter()
                .map(|c| c * c)
                .sum::<f64>()
                / 20.0;
            let models = |ahead: usize| {
                let sum = |garch: &Garch| garch.total(ahead);
                let times = ahead as f64;
                let ranges = from_ranges(known, ahead).unwrap();
                let shown = sum(&grid);
                [
                    shown,
                    sum(&fine),
                    ewma * times,
                    ranges,
                    recent * times,
                    (shown + ranges) / 2.0,
                    long_run * times,
                ]
            };
            let next = |step: usize| {
                let change = (candles[end + step].close / candles[end + step - 1].close).ln();
                (change * 100.0 - average).powi(2)
            };
            let loss = |ahead: usize| {
                let square: f64 = (0..ahead).map(next).sum();
                models(ahead).map(|variance| variance.ln() + square / variance)
            };
            let fifth = day % RANGE_DAYS == 0;
            rows.push(Day {
                day,
                one: loss(1),
                five: (fifth && end + RANGE_DAYS <= candles.len()).then(|| loss(RANGE_DAYS)),
                ratio: next(0) / grid.next_variance,
                shown: next(0) / usual_move(known).unwrap().powi(2),
                size: (next(0) / long_run).sqrt(),
                volatile: fifth
                    .then(|| Regime::detect(&past))
                    .flatten()
                    .map(|regime| regime.volatile >= 0.5),
            });
        }
        rows
    })
}

/// Mean and t of a daily series of (day, value) averaged over the stocks:
/// overall, then in the first and second half.
fn by_day(list: &[(usize, f64)], lag: usize) -> [(f64, f64, usize); 3] {
    let mut days: BTreeMap<usize, (f64, f64)> = BTreeMap::new();
    for (day, value) in list {
        let sum = days.entry(*day).or_default();
        sum.0 += value;
        sum.1 += 1.0;
    }
    let series: Vec<f64> = days.values().map(|(sum, count)| sum / count).collect();
    let middle = series.len() / 2;
    [&series[..], &series[..middle], &series[middle..]].map(|part| {
        let average = mean(part);
        (average, average / newey_west_error(part, lag), part.len())
    })
}

#[test]
#[ignore = "needs EVAL_DATA"]
fn eval_volatility() {
    let (spy, stocks) = load_all();
    let rows = days(&spy, &stocks);
    let dates = |of: fn(std::vec::IntoIter<usize>) -> Option<usize>| {
        let days: Vec<usize> = rows.iter().map(|r| r.day).collect();
        spy.bars[of(days.into_iter()).unwrap()].date
    };
    println!(
        "{} stock-days, {} to {}",
        rows.len(),
        dates(|d| d.min()),
        dates(|d| d.max())
    );
    for (label, lag) in [("one day", 5), ("five days", 8)] {
        let losses: Vec<(usize, [f64; MODELS.len()])> = rows
            .iter()
            .filter_map(|row| {
                let loss = if lag == 5 { Some(row.one) } else { row.five };
                Some((row.day, loss?))
            })
            .collect();
        println!(
            "\n{label}: {} forecasts. QLIKE | less the other, t | halves",
            losses.len()
        );
        for (model, name) in MODELS.iter().enumerate() {
            let own = mean(&losses.iter().map(|l| l.1[model]).collect::<Vec<_>>());
            for (against, base) in [(0, "GARCH"), (6, "flat")] {
                if model == against {
                    continue;
                }
                let gaps: Vec<_> = losses
                    .iter()
                    .map(|(day, l)| (*day, l[model] - l[against]))
                    .collect();
                let [all, first, second] = by_day(&gaps, lag);
                println!(
                    "{name:<18}{own:.4} vs {base:<7} {:+.4} t {:+.2} | {:+.4} t {:+.2} | {:+.4} t {:+.2} | {} days",
                    all.0, all.1, first.0, first.1, second.0, second.1, all.2
                );
            }
        }
    }
    for (label, of) in [
        ("GARCH", (|row| row.ratio) as fn(&Day) -> f64),
        ("on screen", |row| row.shown),
    ] {
        let ratios: Vec<_> = rows.iter().map(|row| (row.day, of(row))).collect();
        let [all, first, second] = by_day(&ratios, 5);
        let within = |limit: f64| {
            let count = rows.iter().filter(|row| of(row) <= limit * limit).count();
            100.0 * count as f64 / rows.len() as f64
        };
        println!(
            "squared move over {label} {:.3} (error {:.3}) | {:.3} | {:.3}; within one usual move {:.1}%, two {:.1}%, three {:.2}%",
            all.0,
            all.0 / all.1,
            first.0,
            second.0,
            within(1.0),
            within(2.0),
            within(3.0)
        );
    }

    println!("\nREGIME: days VOLATILE less days CALM");
    for (label, of) in [
        (
            "move over 5-year deviation",
            (|row| row.size) as fn(&Day) -> f64,
        ),
        ("move over GARCH forecast", |row| row.ratio.sqrt()),
    ] {
        let list: Vec<(usize, f64, bool)> = rows
            .iter()
            .filter_map(|row| Some((row.day, of(row), row.volatile?)))
            .collect();
        let mut days: Vec<usize> = list.iter().map(|row| row.0).collect();
        days.sort_unstable();
        days.dedup();
        let split = days[days.len() / 2];
        for (part, test) in [
            ("all", (|_, _| true) as fn(usize, usize) -> bool),
            ("first half", |day, split| day < split),
            ("second half", |day, split| day >= split),
        ] {
            let list: Vec<_> = list.iter().filter(|row| test(row.0, split)).collect();
            let group = |wanted: bool| {
                let list: Vec<f64> = list
                    .iter()
                    .filter(|row| row.2 == wanted)
                    .map(|row| row.1)
                    .collect();
                (mean(&list), list.len() as f64)
            };
            let (wild, calm) = (group(true), group(false));
            // Each day's push on the difference between the two means.
            let mut pushes: BTreeMap<usize, f64> = BTreeMap::new();
            for (day, value, volatile) in list {
                *pushes.entry(*day).or_default() += if *volatile {
                    (value - wild.0) / wild.1
                } else {
                    -(value - calm.0) / calm.1
                };
            }
            let pushes: Vec<f64> = pushes.into_values().collect();
            let error = newey_west_error(&pushes, 8) * pushes.len() as f64;
            println!(
                "{label}, {part}: {:.3} ({}) - {:.3} ({}) = {:+.3}, error {error:.3}, t {:+.2}",
                wild.0,
                wild.1,
                calm.0,
                calm.1,
                wild.0 - calm.0,
                (wild.0 - calm.0) / error
            );
        }
    }
    let missing = rows
        .iter()
        .filter(|r| r.day % RANGE_DAYS == 0 && r.volatile.is_none());
    println!("no regime shown on {} of the days asked", missing.count());
}

/// Starting points: calm and volatile variance against the overall one, and
/// the chance of staying.
const STARTS: [(f64, f64, f64); 6] = [
    Regime::START,
    (0.7, 1.5, 0.98),
    (0.2, 6.0, 0.98),
    (0.8, 10.0, 0.9),
    (0.5, 3.0, 0.7),
    // Turned round, to see that the volatile state is found by its size.
    (2.5, 0.4, 0.95),
];

#[test]
fn a_regime_is_named_by_its_size_from_any_start() {
    let mut sizes = vec![0.8; 300];
    sizes.extend([3.5; 100]);
    sizes.extend([0.8; 60]);
    let all = returns(&tests::walk(&sizes));
    for end in [390, 460] {
        let (squares, overall) = {
            let (changes, overall) = centred(&all[..end]);
            (changes.iter().map(|c| c * c).collect::<Vec<_>>(), overall)
        };
        let fits = STARTS.map(|start| Regime::fit(&squares, overall, start, 300).0.unwrap());
        for fit in fits {
            assert!((fit.volatile - fits[0].volatile).abs() < 1e-3, "{fits:?}");
            assert_eq!(fit.name(), if end == 390 { "VOLATILE" } else { "CALM" });
        }
    }
}

#[test]
#[ignore = "needs EVAL_DATA"]
fn eval_regime_starts() {
    let (_, stocks) = load_all();
    let found = in_parallel(&stocks, |_, stock| {
        let candles = candles(stock);
        let mut rows = Vec::new();
        for end in (HISTORY..=candles.len()).step_by(60) {
            let (changes, overall) = centred(&returns(&candles[end - HISTORY..end]));
            let squares: Vec<f64> = changes.iter().map(|c| c * c).collect();
            let quick = Regime::fit(&squares, overall, Regime::START, Regime::ROUNDS);
            let long = STARTS.map(|start| Regime::fit(&squares, overall, start, 500));
            let best = long.iter().max_by(|a, b| a.1.total_cmp(&b.1)).unwrap();
            // Three starts with the app's rounds: the cheap repair.
            let three = STARTS[..3]
                .iter()
                .map(|start| Regime::fit(&squares, overall, *start, Regime::ROUNDS))
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .unwrap();
            rows.push([quick, long[0], three, *best]);
        }
        rows
    });
    fn same(a: Option<Regime>, b: Option<Regime>) -> bool {
        a.map(Regime::name) == b.map(Regime::name)
    }
    let share = |of: fn(&[Fit; 4]) -> bool| {
        100.0 * found.iter().filter(|row| of(row)).count() as f64 / found.len() as f64
    };
    println!(
        "{} fits; share that differ from the best of six starts",
        found.len()
    );
    println!("app: {:.2}% another name", share(|r| !same(r[0].0, r[3].0)));
    println!(
        "app's start, 500 rounds: {:.2}%",
        share(|r| !same(r[1].0, r[3].0))
    );
    println!(
        "three starts, 60 rounds: {:.2}%",
        share(|r| !same(r[2].0, r[3].0))
    );
    println!(
        "app over 1 log likelihood short: {:.2}%",
        share(|r| r[3].1 - r[0].1 > 1.0)
    );
    println!(
        "app's start with 500 rounds: {:.2}%",
        share(|r| r[3].1 - r[1].1 > 1.0)
    );
    println!(
        "app: chance off by over 0.1: {:.2}%",
        share(|r| match (r[0].0, r[3].0) {
            (Some(a), Some(b)) => (a.volatile - b.volatile).abs() > 0.1,
            (a, b) => a.is_some() != b.is_some(),
        })
    );
    println!(
        "no regime: app {:.2}%, best {:.2}%",
        share(|r| r[0].0.is_none()),
        share(|r| r[3].0.is_none())
    );
}

type Fit = (Option<Regime>, f64);

/// Candles on the app's year chart, and the ones left out while lines settle.
const CHART: usize = 250;
const SETTLE: usize = 60;

/// A line that believes a fixed share of each surprise.
fn average_line(closes: &[f64], gain: f64) -> Vec<f64> {
    let mut average = closes[0];
    closes
        .iter()
        .map(|close| {
            average += gain * (close - average);
            average
        })
        .collect()
}

#[test]
#[ignore = "needs EVAL_DATA"]
fn eval_kalman() {
    const NAMES: [&str; 5] = [
        "hand-set",
        "fitted noise",
        "EMA, same gain",
        "EMA, same age",
        "last close",
    ];
    let (spy, stocks) = load_all();
    let results = in_parallel(&stocks, |_, stock| {
        let all = candles(stock);
        let charts: Vec<(usize, &[Candle])> = (0..)
            .map(|i| i * CHART)
            .zip(all.chunks(CHART))
            .filter(|(_, chart)| chart.len() == CHART)
            .collect();
        // The likelihood with the drift's size worked out, over the first half.
        let cost = |noise: f64| {
            let (mut logs, mut squares, mut count) = (0.0, 0.0, 0.0);
            for (_, chart) in &charts[..charts.len() / 2] {
                let steps: Vec<_> = kalman_steps(chart, noise).collect();
                for index in SETTLE..CHART {
                    let miss = chart[index].close / steps[index - 1].estimate - 1.0;
                    logs += steps[index].expected.ln();
                    squares += miss * miss / steps[index].expected;
                    count += 1.0;
                }
            }
            logs + count * (squares / count).ln()
        };
        let (_, fitted) = (0..=60)
            .map(|i| 10.0_f64.powf(f64::from(i) * 0.1 - 3.0))
            .map(|noise| (cost(noise), noise))
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .unwrap();
        let (mut gains, mut ages) = (Vec::new(), Vec::new());
        for (_, chart) in &charts {
            let mut age = 0.0;
            for (index, step) in kalman_steps(chart, KALMAN_NOISE).enumerate() {
                // The average age of the closes in the line.
                age = (1.0 - step.gain) * (age + 1.0);
                if index >= SETTLE {
                    gains.push(step.gain);
                    ages.push(age);
                }
            }
        }
        let (gain, age) = (mean(&gains), mean(&ages));
        let half = charts.len() / 2;
        let mut errors = Vec::new();
        let mut bends = [const { Vec::new() }; NAMES.len()];
        for (number, (start, chart)) in charts.iter().enumerate() {
            let closes: Vec<f64> = chart.iter().map(|candle| candle.close).collect();
            let line = |noise| kalman_steps(chart, noise).map(|s| s.estimate).collect();
            let lines: [Vec<f64>; NAMES.len()] = [
                line(KALMAN_NOISE),
                line(fitted),
                average_line(&closes, gain),
                average_line(&closes, 1.0 / (1.0 + age)),
                closes.clone(),
            ];
            let (_, variance) = centred(&returns(chart));
            for next in SETTLE..CHART {
                let Some(day) = place(&spy, stock, start + next) else {
                    continue;
                };
                let miss = [0, 1, 2, 3, 4].map(|i| {
                    ((closes[next] / lines[i][next - 1] - 1.0) * 100.0).powi(2) / variance
                });
                errors.push((day, number >= half, miss));
            }
            for (line, bends) in lines.iter().zip(&mut bends) {
                bends.extend(
                    line[SETTLE..]
                        .windows(3)
                        .map(|w| ((w[2] - 2.0 * w[1] + w[0]) / w[1] * 100.0).powi(2)),
                );
            }
        }
        vec![(
            fitted,
            gain,
            age,
            bends.map(|list| mean(&list).sqrt()),
            errors,
        )]
    });
    let spread = |mut list: Vec<f64>| {
        list.sort_by(f64::total_cmp);
        [0.0, 0.25, 0.5, 0.75, 1.0].map(|p| list[(p * (list.len() - 1) as f64) as usize])
    };
    println!(
        "fitted noise (hand-set {KALMAN_NOISE}) {:.3?}",
        spread(results.iter().map(|r| r.0).collect())
    );
    println!(
        "hand-set: gain {:.3?}",
        spread(results.iter().map(|r| r.1).collect())
    );
    println!(
        "hand-set: age in days {:.2?}",
        spread(results.iter().map(|r| r.2).collect())
    );
    for (line, name) in NAMES.iter().enumerate() {
        let wobble = mean(&results.iter().map(|r| r.3[line]).collect::<Vec<_>>());
        let gaps = |late: Option<bool>| -> Vec<(usize, f64)> {
            results
                .iter()
                .flat_map(|r| &r.4)
                .filter(|row| late.is_none_or(|late| row.1 == late))
                .map(|(day, _, miss)| (*day, miss[line] - miss[0]))
                .collect()
        };
        let own: Vec<f64> = results
            .iter()
            .flat_map(|r| &r.4)
            .map(|row| row.2[line])
            .collect();
        let [all, first, second] =
            [None, Some(false), Some(true)].map(|late| by_day(&gaps(late), 5)[0]);
        println!(
            "{name:<16}squared error {:.4}, wobble {wobble:.4} | less hand-set {:+.4} t {:+.2} | {:+.4} t {:+.2} | {:+.4} t {:+.2} | {}",
            mean(&own),
            all.0,
            all.1,
            first.0,
            first.1,
            second.0,
            second.1,
            own.len()
        );
    }
}

#[test]
#[ignore = "needs EVAL_DATA"]
fn eval_range_width() {
    let (spy, stocks) = load_all();
    // (day, year, inside as now, inside when scaled)
    let found = in_parallel(&stocks, |_, stock| {
        use chrono::Datelike;
        let candles = candles(stock);
        let mut rows = Vec::new();
        for end in HISTORY..=candles.len() - RANGE_DAYS {
            let Some(day) = place(&spy, stock, end - 1).filter(|day| day % RANGE_DAYS == 0) else {
                continue;
            };
            let known = &candles[end - HISTORY..end];
            let garch = Garch::fit(&returns(known)).unwrap();
            let (low, high) = garch.range(1.0);
            let ranges = from_ranges(known, RANGE_DAYS).unwrap();
            let own = garch.total(RANGE_DAYS);
            let stretch = ((own + ranges) / 2.0 / own).sqrt();
            let change = candles[end + RANGE_DAYS - 1].close / candles[end - 1].close;
            let inside = |stretch: f64| (low.powf(stretch)..=high.powf(stretch)).contains(&change);
            let year = stock.bars[end - 1].date.year();
            rows.push((day, year, inside(1.0), inside(stretch)));
        }
        rows
    });
    let mut days: Vec<usize> = found.iter().map(|row| row.0).collect();
    days.sort_unstable();
    let split = days[days.len() / 2];
    for (label, late) in [
        ("all", None),
        ("first half", Some(false)),
        ("second half", Some(true)),
    ] {
        let mut years: BTreeMap<i32, [f64; 3]> = BTreeMap::new();
        for (day, year, now, scaled) in &found {
            if late.is_none_or(|late| (*day >= split) == late) {
                for year in [*year, 0] {
                    let sum = years.entry(year).or_default();
                    sum[0] += 1.0;
                    sum[1] += f64::from(u8::from(*now)) * 100.0;
                    sum[2] += f64::from(u8::from(*scaled)) * 100.0;
                }
            }
        }
        let whole = years.remove(&0).unwrap();
        let miss = |i: usize| {
            mean(
                &years
                    .values()
                    .map(|y| (y[i] / y[0] - 90.0).abs())
                    .collect::<Vec<_>>(),
            )
        };
        println!(
            "{label}: {} windows, inside now {:.2}% scaled {:.2}%; average miss by year now {:.2} scaled {:.2}",
            whole[0],
            whole[1] / whole[0],
            whole[2] / whole[0],
            miss(1),
            miss(2)
        );
        for (year, sum) in &years {
            println!("  {year}: {:.1}% {:.1}%", sum[1] / sum[0], sum[2] / sum[0]);
        }
    }
}
