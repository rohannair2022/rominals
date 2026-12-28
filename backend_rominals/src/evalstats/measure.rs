//! Measures what is on screen against what came next, on daily prices saved
//! from Yahoo. `EVAL_DATA` names the folder of `<TICKER>.json` files:
//! `EVAL_DATA=... cargo test --release eval_ -- --ignored --nocapture`.
//!
//! A signal known at a day's close is traded at the next day's open. Returns
//! include dividends. Trades cost 5 basis points a side.

use super::*;
use crate::api::yahoo::{Candle, DailyBar, DailyHistory};
use crate::quant::{RANGE_DAYS, price_range};
use crate::technical::{BENCHMARK, Direction, Earnings, HOLD_DAYS, Setup, analyze, setup_on_last};
use crate::tui::indicators::{Verdict, entry_setup, verdict};
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The symbol belongs to another company now, or is weeks old.
const REUSED: [&str; 2] = ["PARA", "BBBY"];
const HORIZONS: [usize; 4] = [1, 5, 20, 60];
const PRIMARY: usize = 1;
const WARM_UP: usize = 800;
/// Candles the chart verdict and the entry setup are given.
const CHART: usize = 120;
/// Finished days the app has for the price range: five years.
const RANGE_HISTORY: usize = 1_256;
const SIDE_COST: f64 = 0.05;
const THREADS: usize = 4;

const NAMES: [&str; 15] = [
    "bias",
    "bias score",
    "trend",
    "structure",
    "vs SPY",
    "week-low reclaim",
    "MACD",
    "RSI 30/70",
    "volume day",
    "near resistance",
    "near support",
    "chart verdict",
    "entry, new",
    "entry, on screen",
    "bias with RSI",
];

pub(crate) struct Stock {
    pub(crate) name: String,
    pub(crate) bars: Vec<DailyBar>,
    /// Opening prices with dividends put back in.
    opens: Vec<f64>,
}

fn load(name: &str) -> Option<Stock> {
    let folder = std::env::var("EVAL_DATA").expect("set EVAL_DATA");
    let text = std::fs::read_to_string(format!("{folder}/{name}.json")).unwrap();
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();
    let result = json["chart"]["result"].get(0)?;
    let quote = &result["indicators"]["quote"][0];
    let adjusted = &result["indicators"]["adjclose"][0]["adjclose"];
    let offset = result["meta"]["gmtoffset"].as_i64().unwrap();
    let (mut bars, mut opens) = (Vec::new(), Vec::new());
    for (index, stamp) in result["timestamp"].as_array()?.iter().enumerate() {
        let timestamp = stamp.as_i64()?;
        let at = |key: &str| quote[key][index].as_f64();
        let (Some(open), Some(high), Some(low), Some(close), Some(total)) = (
            at("open"),
            at("high"),
            at("low"),
            at("close"),
            adjusted[index].as_f64(),
        ) else {
            continue;
        };
        bars.push(DailyBar {
            date: chrono::DateTime::from_timestamp(timestamp + offset, 0)?.date_naive(),
            candle: Candle {
                timestamp,
                open,
                high,
                low,
                close,
                volume: at("volume"),
            },
        });
        opens.push(open * total / close);
    }
    Some(Stock {
        name: name.to_string(),
        bars,
        opens,
    })
}

/// The benchmark, then every usable stock.
pub(crate) fn load_all() -> (Stock, Vec<Stock>) {
    let folder = std::env::var("EVAL_DATA").expect("set EVAL_DATA");
    let mut names: Vec<String> = std::fs::read_dir(folder)
        .unwrap()
        .filter_map(|file| {
            let name = file.unwrap().file_name().into_string().unwrap();
            Some(name.strip_suffix(".json")?.to_string())
        })
        .filter(|name| name != BENCHMARK && !REUSED.contains(&name.as_str()))
        .collect();
    names.sort();
    let stocks = names.iter().filter_map(|name| load(name)).collect();
    (load(BENCHMARK).unwrap(), stocks)
}

/// Runs `work` on every stock on a few threads and joins what it returns.
pub(crate) fn in_parallel<T: Send>(
    stocks: &[Stock],
    work: impl Fn(usize, &Stock) -> Vec<T> + Sync,
) -> Vec<T> {
    let (next, found) = (AtomicUsize::new(0), Mutex::new(Vec::new()));
    std::thread::scope(|scope| {
        for _ in 0..THREADS {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(stock) = stocks.get(index) else {
                        break;
                    };
                    let rows = work(index, stock);
                    found.lock().unwrap().push((index, rows));
                }
            });
        }
    });
    let mut found = found.into_inner().unwrap();
    found.sort_by_key(|(index, _)| *index);
    found.into_iter().flat_map(|(_, rows)| rows).collect()
}

/// One stock on one day: every signal, and the returns after it in percent.
struct Row {
    stock: usize,
    /// Position of the day in the benchmark's days.
    day: usize,
    signals: [f64; NAMES.len()],
    ahead: [Option<f64>; HORIZONS.len()],
}

fn rows(spy: &Stock, stocks: &[Stock]) -> Vec<Row> {
    let market = DailyHistory {
        splits: None,
        bars: spy.bars.clone(),
        today: spy.bars.last().unwrap().date,
    };
    in_parallel(stocks, |index, stock| {
        let sign = |direction| match direction {
            Direction::Up => 1.0,
            Direction::Down => -1.0,
            Direction::Mixed => 0.0,
        };
        let either = |up: bool| if up { 1.0 } else { -1.0 };
        let candles: Vec<Candle> = stock.bars.iter().map(|bar| bar.candle).collect();
        let mut rows = Vec::new();
        for last in WARM_UP..stock.bars.len() - 2 {
            let known = &stock.bars[last - WARM_UP..=last];
            let bar = known[WARM_UP];
            let Ok(day) = spy.bars.binary_search_by_key(&bar.date, |bar| bar.date) else {
                continue;
            };
            let history = DailyHistory {
                splits: None,
                bars: known.to_vec(),
                today: bar.date,
            };
            // `relative` looks days up by date, so it can't see past `bar`.
            let facts = analyze(&stock.name, &history, Some(&market), Earnings::Unverified);
            let Ok(facts) = facts else { continue };

            let trend = match (facts.trend, facts.averages[2].1) {
                (Direction::Mixed, Some(slow)) => either(facts.close > slow),
                (trend, _) => 3.0 * sign(trend),
            };
            let strength = match (facts.month, facts.quarter) {
                (Some(m), Some(q)) => {
                    let ahead = [m, q].map(|change| change.stock > change.benchmark);
                    if ahead[0] == ahead[1] {
                        2.0 * either(ahead[0])
                    } else {
                        0.0
                    }
                }
                _ => 0.0,
            };
            let reclaim = if facts.setup.is_ok() { 2.0 } else { 0.0 };
            let macd = facts.macd.map_or(0.0, |macd| {
                f64::from(u8::from(macd.line > macd.signal))
                    - f64::from(u8::from(macd.line < macd.signal))
            });
            let rsi = match facts.rsi {
                Some(rsi) if rsi >= 70.0 => -1.0,
                Some(rsi) if rsi <= 30.0 => 1.0,
                _ => 0.0,
            };
            let rose = bar.candle.close >= known[WARM_UP - 1].candle.close;
            let volume = if facts.volume.is_some_and(|volume| volume >= 1.5) {
                either(rose)
            } else {
                0.0
            };
            let near = |gap: Option<f64>| gap.is_some_and(|gap| gap <= facts.atr);
            let resistance = facts.resistances.first().map(|zone| zone.low - facts.close);
            let support = facts.supports.first().map(|zone| facts.close - zone.high);
            let resistance = if near(resistance) { -1.0 } else { 0.0 };
            let support = if near(support) { 1.0 } else { 0.0 };
            let parts = [
                trend,
                2.0 * sign(facts.structure()),
                strength,
                reclaim,
                macd,
                rsi,
                volume,
                resistance,
                support,
            ];
            // The RSI is measured but is not part of the bias.
            let score = parts.iter().sum::<f64>() - rsi;
            let chart = &candles[last + 1 - CHART..=last];
            let says = match verdict(chart) {
                Some((Verdict::Good, _)) => 1.0,
                Some((Verdict::Bad, _)) => -1.0,
                _ => 0.0,
            };
            let entry = entry_setup(chart);
            let new = entry.is_some_and(|entry| entry.timestamp == bar.candle.timestamp);

            let mut signals = [0.0; NAMES.len()];
            signals[0] = sign(facts.bias);
            signals[1] = score;
            signals[2..11].copy_from_slice(&parts);
            signals[11] = says;
            signals[12] = f64::from(u8::from(new));
            signals[13] = f64::from(u8::from(entry.is_some()));
            signals[14] =
                f64::from(u8::from(score + rsi >= 3.0)) - f64::from(u8::from(score + rsi <= -3.0));
            let buy = stock.opens[last + 1];
            rows.push(Row {
                stock: index,
                day,
                signals,
                ahead: HORIZONS.map(|days| {
                    let sell = stock.opens.get(last + 1 + days)?;
                    Some((sell / buy - 1.0) * 100.0)
                }),
            });
        }
        rows
    })
}

/// The difference between a group's mean and everyone's, with a standard
/// error that allows for names moving together and trades overlapping.
struct Effect {
    count: usize,
    group: f64,
    all: f64,
    error: f64,
}

impl Effect {
    /// From (day, value, in the group).
    fn new(list: &[(usize, f64, bool)], days_ahead: usize) -> Option<Self> {
        let count = list.iter().filter(|row| row.2).count();
        if count < 2 {
            return None;
        }
        let total = list.len() as f64;
        let all = list.iter().map(|row| row.1).sum::<f64>() / total;
        let inside = count as f64;
        let group = list.iter().filter(|r| r.2).map(|r| r.1).sum::<f64>() / inside;
        let (first, last) = (
            list.iter().map(|r| r.0).min()?,
            list.iter().map(|r| r.0).max()?,
        );
        // How much each day pushes the difference one way.
        let mut pushes = vec![0.0; last - first + 1];
        for &(day, value, chosen) in list {
            let push = &mut pushes[day - first];
            *push -= (value - all) / total;
            if chosen {
                *push += (value - group) / inside;
            }
        }
        let error = newey_west_error(&pushes, days_ahead.max(5)) * pushes.len() as f64;
        Some(Self {
            count,
            group,
            all,
            error,
        })
    }

    fn gap(&self) -> f64 {
        self.group - self.all
    }

    fn t(&self) -> f64 {
        self.gap() / self.error
    }
}

/// Every day's rank IC, by day.
fn daily_ics(rows: &[Row], signal: usize, horizon: usize) -> Vec<(usize, f64)> {
    let mut days: BTreeMap<usize, (Vec<f64>, Vec<f64>)> = BTreeMap::new();
    for row in rows {
        if let Some(ahead) = row.ahead[horizon] {
            let day = days.entry(row.day).or_default();
            day.0.push(row.signals[signal]);
            day.1.push(ahead);
        }
    }
    days.into_iter()
        .filter(|(_, (signals, _))| signals.len() >= 20)
        .filter_map(|(day, (signals, ahead))| Some((day, rank_ic(&signals, &ahead)?)))
        .collect()
}

#[test]
#[ignore = "needs EVAL_DATA"]
fn eval_signals() {
    let (spy, stocks) = load_all();
    let rows = rows(&spy, &stocks);
    let (first, last) = (
        rows.iter().map(|row| row.day).min().unwrap(),
        rows.iter().map(|row| row.day).max().unwrap(),
    );
    let half = (first + last) / 2;
    println!(
        "{} stocks, {} stock-days, {} to {}, halves split at {}",
        stocks.len(),
        rows.len(),
        spy.bars[first].date,
        spy.bars[last].date,
        spy.bars[half].date
    );
    // The parts must add up to the bias that is on screen.
    for row in &rows {
        let expected = match row.signals[1] {
            3.0.. => 1.0,
            ..=-3.0 => -1.0,
            _ => 0.0,
        };
        assert_eq!(row.signals[0], expected);
    }

    println!("\nRANK IC: signal, days ahead, mean IC, NW error, t, days, first half, second half");
    for (signal, name) in NAMES.iter().enumerate() {
        for (horizon, days) in HORIZONS.iter().enumerate() {
            let ics = daily_ics(&rows, signal, horizon);
            let values: Vec<f64> = ics.iter().map(|ic| ic.1).collect();
            let part = |late: bool| -> f64 {
                let part: Vec<f64> = ics
                    .iter()
                    .filter(|(day, _)| (*day > half) == late)
                    .map(|ic| ic.1)
                    .collect();
                mean(&part)
            };
            let error = newey_west_error(&values, (*days).max(5));
            let average = mean(&values);
            println!(
                "{name:<17}{days:>3} {average:+.4} {error:.4} t {:+.2} n {} {:+.4} {:+.4}",
                average / error,
                values.len(),
                part(false),
                part(true)
            );
        }
    }

    println!("\nCORRELATION of the parts over all stock-days");
    for (a, name) in NAMES.iter().enumerate().take(11).skip(2) {
        let column =
            |signal: usize| -> Vec<f64> { rows.iter().map(|r| r.signals[signal]).collect() };
        let line: Vec<String> = (2..11)
            .map(|b| format!("{:+.2}", correlation(&column(a), &column(b)).unwrap_or(0.0)))
            .collect();
        println!("{name:<17}{}", line.join(" "));
    }

    println!(
        "\nEVENTS: signal, days ahead, n | mean, any day, gap, error, t | gap in each half | gap to the same day's average, t | rose, any day, gap error"
    );
    for (signal, name) in NAMES.iter().enumerate().filter(|(signal, _)| *signal != 1) {
        for side in [1.0, -1.0] {
            for (horizon, days) in HORIZONS.iter().enumerate() {
                let known = || {
                    rows.iter().filter_map(move |row| {
                        let ahead = row.ahead[horizon]?;
                        Some((row.day, ahead, row.signals[signal] * side > 0.0))
                    })
                };
                let list: Vec<_> = known().collect();
                let Some(effect) = Effect::new(&list, *days) else {
                    continue;
                };
                let part = |late: bool| {
                    let part: Vec<_> = known().filter(|row| (row.0 > half) == late).collect();
                    Effect::new(&part, *days).map_or(f64::NAN, |effect| effect.gap())
                };
                let mut averages: BTreeMap<usize, (f64, f64)> = BTreeMap::new();
                for row in &list {
                    let day = averages.entry(row.0).or_default();
                    day.0 += row.1;
                    day.1 += 1.0;
                }
                let against: Vec<_> = list
                    .iter()
                    .map(|&(day, value, chosen)| {
                        let (sum, count) = averages[&day];
                        (day, value - sum / count, chosen)
                    })
                    .collect();
                let against = Effect::new(&against, *days).unwrap();
                let rose: Vec<_> = list
                    .iter()
                    .map(|&(day, value, chosen)| {
                        (day, f64::from(u8::from(value > 0.0)) * 100.0, chosen)
                    })
                    .collect();
                let rose = Effect::new(&rose, *days).unwrap();
                println!(
                    "{name:<17}{} {days:>3} {:>6} | {:+.3} {:+.3} {:+.3} {:.3} t {:+.2} | {:+.3} {:+.3} | {:+.3} t {:+.2} | {:.1} {:.1} {:.1}",
                    if side > 0.0 { "up  " } else { "down" },
                    effect.count,
                    effect.group,
                    effect.all,
                    effect.gap(),
                    effect.error,
                    effect.t(),
                    part(false),
                    part(true),
                    against.gap(),
                    against.t(),
                    rose.group,
                    rose.all,
                    rose.error
                );
            }
        }
    }

    // Holding the names with a signal each day against holding all of them.
    println!("\nPORTFOLIO: daily excess over equal weight, after costs");
    let mut found = Vec::new();
    for (signal, name) in NAMES.iter().enumerate().filter(|(signal, _)| *signal != 1) {
        for side in [1.0, -1.0] {
            let mut days: BTreeMap<usize, Vec<(usize, f64, bool)>> = BTreeMap::new();
            for row in &rows {
                if let Some(ahead) = row.ahead[0] {
                    let chosen = row.signals[signal] * side > 0.0;
                    days.entry(row.day)
                        .or_default()
                        .push((row.stock, ahead, chosen));
                }
            }
            if !days.values().flatten().any(|row| row.2) {
                continue;
            }
            let mut before = vec![0.0; stocks.len()];
            let excess: Vec<f64> = days
                .values()
                .map(|day| {
                    let all = 1.0 / day.len() as f64;
                    let chosen = day.iter().filter(|row| row.2).count() as f64;
                    let mut now = vec![0.0; stocks.len()];
                    let mut gain = 0.0;
                    for &(stock, ahead, held) in day {
                        // With no signal anywhere, hold everything.
                        let weight = match chosen {
                            0.0 => all,
                            _ => f64::from(u8::from(held)) / chosen,
                        };
                        now[stock] = weight;
                        gain += side * (weight - all) * ahead;
                    }
                    let moved: f64 = now.iter().zip(&before).map(|(a, b)| (a - b).abs()).sum();
                    before = now;
                    gain - moved * SIDE_COST
                })
                .collect();
            let label = format!("{name} {}", if side > 0.0 { "up" } else { "down" });
            found.push((
                label,
                moments(&excess).unwrap(),
                excess.len(),
                mean(&excess),
            ));
        }
    }
    let ratios: Vec<f64> = found.iter().map(|row| row.1.sharpe).collect();
    let middle = mean(&ratios);
    let variance = mean(
        &ratios
            .iter()
            .map(|r| (r - middle).powi(2))
            .collect::<Vec<_>>(),
    );
    // Every signal and side at every horizon was looked at.
    let trials = found.len() * HORIZONS.len();
    println!(
        "{trials} trials, lucky Sharpe {:.4} a day",
        lucky_sharpe(variance, trials)
    );
    for (label, moments, days, average) in &found {
        println!(
            "{label:<22} {average:+.4}% a day, Sharpe {:+.3} a day ({:+.2} a year), skew {:+.2}, kurtosis {:.1}, PSR {:.3}, DSR {:.3}, {days} days",
            moments.sharpe,
            moments.sharpe * 252.0_f64.sqrt(),
            moments.skew,
            moments.kurtosis,
            probabilistic_sharpe(*moments, 0.0, *days).unwrap(),
            deflated_sharpe(*moments, *days, variance, trials).unwrap()
        );
    }
    assert_eq!(HORIZONS[PRIMARY], HOLD_DAYS);
}

/// One five-day window: the promised range and what happened, all as
/// logarithms in percent.
struct Window {
    stock: usize,
    day: usize,
    low: f64,
    high: f64,
    end: f64,
}

fn report(label: &str, windows: &[Window], stocks: usize, stretch: (f64, f64)) {
    let below = |w: &Window| w.end < w.low * stretch.0;
    let above = |w: &Window| w.end > w.high * stretch.1;
    let share = |test: &dyn Fn(&Window) -> bool| {
        let hits: Vec<f64> = windows
            .iter()
            .map(|w| f64::from(u8::from(test(w))) * 100.0)
            .collect();
        // Names fall together, so a day's windows are one cluster.
        let days: Vec<u64> = windows.iter().map(|w| w.day as u64).collect();
        (mean(&hits), clustered_error(&hits, &days).unwrap())
    };
    let inside = share(&|w| !below(w) && !above(w));
    let (low, high) = (share(&below), share(&above));
    // The same as a daily series, which also allows for bad weeks in a row.
    let mut days: BTreeMap<usize, (f64, f64)> = BTreeMap::new();
    for window in windows {
        let day = days.entry(window.day).or_default();
        day.0 += f64::from(u8::from(!below(window) && !above(window))) * 100.0;
        day.1 += 1.0;
    }
    let daily: Vec<f64> = days.values().map(|(sum, count)| sum / count).collect();
    let (mut tested, mut rejected) = (0, [0; 3]);
    for stock in 0..stocks {
        let breaches: Vec<bool> = windows
            .iter()
            .filter(|w| w.stock == stock)
            .map(|w| below(w) || above(w))
            .collect();
        if breaches.len() < 100 {
            continue;
        }
        tested += 1;
        let count = breaches.iter().filter(|breach| **breach).count();
        let tests = [
            kupiec(count, breaches.len(), 0.1),
            independence(&breaches),
            conditional_coverage(&breaches, 0.1),
        ];
        for (total, test) in rejected.iter_mut().zip(tests) {
            *total += usize::from(test.unwrap().p < 0.05);
        }
    }
    let count = windows.iter().filter(|w| below(w) || above(w)).count();
    let pooled = kupiec(count, windows.len(), 0.1).unwrap();
    println!(
        "{label}: {} windows on {} days | inside {:.2}% (error {:.2} by day, {:.2} by day and time) | below {:.2}% ({:.2}) | above {:.2}% ({:.2}) | pooled Kupiec LR {:.1} p {:.2e} | rejected at 5% of {tested} stocks: Kupiec {}, independence {}, joint {}",
        windows.len(),
        daily.len(),
        inside.0,
        inside.1,
        newey_west_error(&daily, 8),
        low.0,
        low.1,
        high.0,
        high.1,
        pooled.statistic,
        pooled.p,
        rejected[0],
        rejected[1],
        rejected[2]
    );
}

#[test]
#[ignore = "needs EVAL_DATA"]
fn eval_range() {
    let (spy, stocks) = load_all();
    let windows = in_parallel(&stocks, |index, stock| {
        let candles: Vec<Candle> = stock.bars.iter().map(|bar| bar.candle).collect();
        let mut windows = Vec::new();
        for last in RANGE_HISTORY - 1..candles.len() - RANGE_DAYS {
            let date = stock.bars[last].date;
            let Ok(day) = spy.bars.binary_search_by_key(&date, |bar| bar.date) else {
                continue;
            };
            // Every stock's windows start on the same days and never overlap.
            if day % RANGE_DAYS != 0 {
                continue;
            }
            let known = &candles[last + 1 - RANGE_HISTORY..=last];
            let Some((low, high)) = price_range(known) else {
                continue;
            };
            let from = candles[last].close;
            let log = |price: f64| (price / from).ln() * 100.0;
            windows.push(Window {
                stock: index,
                day,
                low: log(low),
                high: log(high),
                end: log(candles[last + RANGE_DAYS].close),
            });
        }
        windows
    });
    report("all", &windows, stocks.len(), (1.0, 1.0));
    let mut each: Vec<(f64, usize, &str)> = Vec::new();
    for (index, stock) in stocks.iter().enumerate() {
        let own: Vec<&Window> = windows.iter().filter(|w| w.stock == index).collect();
        let inside = own
            .iter()
            .filter(|w| (w.low..=w.high).contains(&w.end))
            .count();
        each.push((
            100.0 * inside as f64 / own.len() as f64,
            own.len(),
            &stock.name,
        ));
    }
    each.sort_by(|a, b| a.0.total_cmp(&b.0));
    println!("inside, stock by stock: {each:.1?}");
    let mut weeks: BTreeMap<usize, (usize, usize)> = BTreeMap::new();
    for window in &windows {
        let week = weeks.entry(window.day).or_default();
        week.0 += usize::from(window.end < window.low);
        week.1 += 1;
    }
    let mut weeks: Vec<_> = weeks.into_iter().collect();
    weeks.sort_by_key(|(_, (below, _))| std::cmp::Reverse(*below));
    for (day, (below, all)) in &weeks[..6] {
        println!(
            "from {}: {below} of {all} fell out below",
            spy.bars[*day].date
        );
    }
    let mut days: Vec<usize> = windows.iter().map(|w| w.day).collect();
    days.sort_unstable();
    days.dedup();
    let split = days[days.len() / 2];
    println!("split at {}", spy.bars[split].date);
    let (early, late): (Vec<_>, Vec<_>) = windows.into_iter().partition(|w| w.day < split);
    report("earlier half", &early, stocks.len(), (1.0, 1.0));
    report("later half", &late, stocks.len(), (1.0, 1.0));
    // Stretch each side so that 5% fell outside it in the earlier half.
    let stretch = |ratios: Vec<f64>| {
        let mut ratios = ratios;
        ratios.sort_by(f64::total_cmp);
        ratios[(ratios.len() as f64 * 0.95) as usize]
    };
    let fitted = (
        stretch(early.iter().map(|w| w.end / w.low).collect()),
        stretch(early.iter().map(|w| w.end / w.high).collect()),
    );
    println!(
        "fitted on the earlier half: low side x{:.3}, high side x{:.3}",
        fitted.0, fitted.1
    );
    report("later half, stretched", &late, stocks.len(), fitted);
}

/// Plays a trade bought at the open of `ahead[0]`: the stop, the target, or the
/// last close. When both were hit on one day the stop came first.
fn play(ahead: &[DailyBar], stop: f64, target: f64) -> f64 {
    for bar in ahead {
        if bar.candle.low <= stop {
            return stop.min(bar.candle.open);
        }
        if bar.candle.high >= target {
            return target.max(bar.candle.open);
        }
    }
    ahead[ahead.len() - 1].candle.close
}

#[test]
fn a_trade_ends_at_its_stop_first_and_gaps_fill_at_the_open() {
    let bar = |open, high, low, close| DailyBar {
        date: chrono::NaiveDate::default(),
        candle: Candle {
            timestamp: 0,
            open,
            high,
            low,
            close,
            volume: None,
        },
    };
    let quiet = bar(10.0, 10.5, 9.5, 10.2);
    assert_eq!(play(&[quiet, quiet], 9.0, 12.0), 10.2);
    assert_eq!(play(&[quiet, bar(10.0, 13.0, 8.0, 9.0)], 9.0, 12.0), 9.0);
    assert_eq!(play(&[quiet, bar(8.0, 8.5, 7.0, 8.0)], 9.0, 12.0), 8.0);
    assert_eq!(play(&[quiet, bar(12.5, 13.0, 12.0, 12.1)], 9.0, 12.0), 12.5);
}

/// One reclaim trade next to random entries of the same shape, in R after
/// costs and in percent.
struct Trade {
    day: usize,
    result: f64,
    random: f64,
    percent: f64,
}

#[test]
#[ignore = "needs EVAL_DATA"]
fn eval_week_low() {
    const DRAWS: usize = 20;
    let (spy, stocks) = load_all();
    let trades = in_parallel(&stocks, |index, stock| {
        let bars = &stock.bars;
        let mut draws = super::tests::Draws(index as u64 + 1);
        let end = bars.len() - HOLD_DAYS;
        // Result in R after costs, of a trade opened at `first`'s open.
        let run = |first: usize, stop: f64, target: f64| {
            let buy = bars[first].candle.open;
            let sell = play(&bars[first..first + HOLD_DAYS], stop, target);
            let gain = sell - buy - (sell + buy) * SIDE_COST / 100.0;
            (gain / (buy - stop), gain / buy * 100.0)
        };
        let (mut trades, mut free_from) = (Vec::new(), 0);
        for last in WARM_UP..end {
            let first = last + 1;
            if first < free_from {
                continue;
            }
            // The app keeps three years of days.
            let known = &bars[last + 1 - 756..=last];
            let Some(Ok(Setup { stop, target, .. })) = setup_on_last(known) else {
                continue;
            };
            let buy = bars[first].candle.open;
            if buy <= stop || buy >= target {
                continue;
            }
            let Ok(day) = spy
                .bars
                .binary_search_by_key(&bars[first].date, |bar| bar.date)
            else {
                continue;
            };
            free_from = first + HOLD_DAYS;
            let (result, percent) = run(first, stop, target);
            let random = (0..DRAWS).map(|_| {
                let at = WARM_UP + 1 + (draws.uniform() * (end - WARM_UP) as f64) as usize;
                let open = bars[at].candle.open;
                run(at, open * stop / buy, open * target / buy).0
            });
            trades.push(Trade {
                day,
                result,
                random: random.sum::<f64>() / DRAWS as f64,
                percent,
            });
        }
        trades
    });
    let half = trades.iter().map(|t| t.day).min().unwrap() / 2
        + trades.iter().map(|t| t.day).max().unwrap() / 2;
    let show = |label: &str, trades: &[&Trade]| {
        let list = |of: fn(&Trade) -> f64| trades.iter().map(|t| of(t)).collect::<Vec<f64>>();
        // Trades opened within the same five days share a cluster.
        let weeks: Vec<u64> = trades.iter().map(|t| (t.day / HOLD_DAYS) as u64).collect();
        let line = |values: &[f64]| {
            let error = clustered_error(values, &weeks).unwrap();
            format!(
                "{:+.3} ({error:.3}, t {:+.2})",
                mean(values),
                mean(values) / error
            )
        };
        let won = trades.iter().filter(|t| t.result > 0.0).count() as f64 / trades.len() as f64;
        println!(
            "{label}: {} trades, {:.1}% won | {} R each | random entries {} R | difference {} | {} % each",
            trades.len(),
            won * 100.0,
            line(&list(|t| t.result)),
            line(&list(|t| t.random)),
            line(&list(|t| t.result - t.random)),
            line(&list(|t| t.percent))
        );
    };
    show("week low, all", &trades.iter().collect::<Vec<_>>());
    show(
        "first half",
        &trades.iter().filter(|t| t.day <= half).collect::<Vec<_>>(),
    );
    show(
        "second half",
        &trades.iter().filter(|t| t.day > half).collect::<Vec<_>>(),
    );
}

/// 12-1 momentum and the sign of the past year, 20 days ahead first.
#[test]
#[ignore = "needs EVAL_DATA"]
fn eval_momentum() {
    const YEAR: usize = 252;
    const MONTH: usize = 21;
    let (spy, stocks) = load_all();
    // Signals: 12-1 return, top third, bottom third, sign of the year.
    let mut rows = in_parallel(&stocks, |index, stock| {
        // Closes with dividends put back in.
        let totals: Vec<f64> = (stock.bars.iter().zip(&stock.opens))
            .map(|(bar, open)| open * bar.candle.close / bar.candle.open)
            .collect();
        let mut rows = Vec::new();
        for last in WARM_UP..totals.len() - 2 {
            let date = stock.bars[last].date;
            let Ok(day) = spy.bars.binary_search_by_key(&date, |bar| bar.date) else {
                continue;
            };
            let mut signals = [0.0; NAMES.len()];
            signals[0] = totals[last - MONTH] / totals[last - YEAR] - 1.0;
            signals[3] = (totals[last] / totals[last - YEAR] - 1.0).signum();
            let recent: Vec<f64> = totals[last - 60..=last]
                .windows(2)
                .map(|pair| (pair[1] / pair[0]).ln())
                .collect();
            let usual = mean(&recent);
            let variance = mean(
                &recent
                    .iter()
                    .map(|r| (r - usual).powi(2))
                    .collect::<Vec<_>>(),
            );
            signals[4] = 1.0 / variance.sqrt().max(1e-3);
            let buy = stock.opens[last + 1];
            rows.push(Row {
                stock: index,
                day,
                signals,
                ahead: HORIZONS
                    .map(|days| Some((stock.opens.get(last + 1 + days)? / buy - 1.0) * 100.0)),
            });
        }
        rows
    });
    let mut days: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (index, row) in rows.iter().enumerate() {
        days.entry(row.day).or_default().push(index);
    }
    for mut list in days.values().cloned() {
        list.sort_by(|a, b| rows[*a].signals[0].total_cmp(&rows[*b].signals[0]));
        let third = list.len() / 3;
        for index in &list[..third] {
            rows[*index].signals[2] = 1.0;
        }
        for index in &list[list.len() - third..] {
            rows[*index].signals[1] = 1.0;
        }
    }
    let half = (days.keys().next().unwrap() + days.keys().last().unwrap()) / 2;
    println!(
        "{} stock-days; 12-1 rank IC: days ahead, IC, error, t, halves",
        rows.len()
    );
    for (horizon, ahead) in HORIZONS.iter().enumerate() {
        let ics = daily_ics(&rows, 0, horizon);
        let part = |test: &dyn Fn(usize) -> bool| -> Vec<f64> {
            ics.iter()
                .filter(|(day, _)| test(*day))
                .map(|ic| ic.1)
                .collect()
        };
        let all = part(&|_| true);
        let error = newey_west_error(&all, (*ahead).max(5));
        println!(
            "{ahead:>3} {:+.4} {error:.4} t {:+.2} | {:+.4} {:+.4}",
            mean(&all),
            mean(&all) / error,
            mean(&part(&|day| day <= half)),
            mean(&part(&|day| day > half))
        );
    }
    for (label, signal, side) in [
        ("12-1 top third", 1, 1.0),
        ("12-1 bottom third", 2, 1.0),
        ("past year up", 3, 1.0),
        ("past year down", 3, -1.0),
    ] {
        for (horizon, ahead) in HORIZONS.iter().enumerate() {
            let list = |test: &dyn Fn(usize) -> bool| -> Vec<(usize, f64, bool)> {
                rows.iter()
                    .filter(|row| test(row.day))
                    .filter_map(|row| {
                        Some((
                            row.day,
                            row.ahead[horizon]?,
                            row.signals[signal] * side > 0.0,
                        ))
                    })
                    .collect()
            };
            let all = Effect::new(&list(&|_| true), *ahead).unwrap();
            let part =
                |test: &dyn Fn(usize) -> bool| Effect::new(&list(test), *ahead).unwrap().gap();
            println!(
                "{label:<18}{ahead:>3} {:>6} gap {:+.3} {:.3} t {:+.2} | {:+.3} {:+.3}",
                all.count,
                all.gap(),
                all.error,
                all.t(),
                part(&|day| day <= half),
                part(&|day| day > half)
            );
        }
    }
    // Each stock held in proportion to 1 / volatility, short after a bad
    // year, against holding the same sizes always long. After costs.
    let mut before = [vec![0.0; stocks.len()], vec![0.0; stocks.len()]];
    let excess: Vec<f64> = days
        .values()
        .filter(|list| rows[list[0]].ahead[0].is_some())
        .map(|list| {
            let total: f64 = list.iter().map(|i| rows[*i].signals[4]).sum();
            let mut gains = [0.0; 2];
            for (way, gain) in gains.iter_mut().enumerate() {
                let mut now = vec![0.0; stocks.len()];
                for row in list.iter().map(|i| &rows[*i]) {
                    let sign = if way == 0 { row.signals[3] } else { 1.0 };
                    now[row.stock] = sign * row.signals[4] / total;
                    *gain += now[row.stock] * row.ahead[0].unwrap_or(0.0);
                }
                let moved: f64 = now
                    .iter()
                    .zip(&before[way])
                    .map(|(a, b)| (a - b).abs())
                    .sum();
                *gain -= moved * SIDE_COST;
                before[way] = now;
            }
            gains[0] - gains[1]
        })
        .collect();
    let found = moments(&excess).unwrap();
    println!(
        "volatility-scaled time-series momentum less always long: {:+.4}% a day, Sharpe {:+.2} a year, t {:+.2}, {} days",
        mean(&excess),
        found.sharpe * 252.0_f64.sqrt(),
        mean(&excess) / newey_west_error(&excess, 5),
        excess.len()
    );
}
