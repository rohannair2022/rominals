//! Technical analysis for long swing trades of about five trading days, for
//! the Technical tab. Every number is worked out here from finished daily
//! candles. The local model only puts them into words, and `unknown_numbers`
//! catches any number it makes up.

use crate::api::mlx::{ChatMessage, chat_stream};
use crate::api::net::Purpose;
use crate::api::yahoo::{Candle, DailyBar, DailyHistory, is_weekend};
use crate::facts::{technical_plain, technical_sheet};
use crate::guard::ProseCheck;
use crate::tui::indicators::{Macd, latest_macd, latest_rsi};
use chrono::{Datelike, Duration, NaiveDate};

pub(crate) const BENCHMARK: &str = "SPY";
/// How long a trade is held, and how long a setup stays on screen.
pub(crate) const HOLD_DAYS: usize = 5;
const MIN_REWARD: f64 = 2.0;
const HISTORY_DAYS: i64 = 3 * 365;
pub(crate) const MIN_BARS: usize = 60;
/// Finished candles needed on each side of a swing high or low.
const PIVOT_SIDE: usize = 3;
/// Swing points from the last year make the support and resistance zones.
const ZONE_BARS: usize = 252;
/// Widest a zone can be, in average true ranges.
const ZONE_WIDTH: f64 = 0.5;
const MAX_ZONES: usize = 2;
const ATR_PERIOD: usize = 14;
pub(crate) const VOLUME_DAYS: usize = 20;
const EARNINGS_SOON_DAYS: i64 = 7;
/// Longer than any usual run of holidays.
const STALE_DAYS: i64 = 7;
const CHART_BARS: usize = 60;
const SUMMARY_TOKENS: u32 = 400;

const SYSTEM_PROMPT: &str = "You write short technical analysis summaries. Use only the facts \
provided. Never calculate, add or change a number. If something is missing, write 'not \
available'. Describe the chart as it is; never predict where the price will go. Under 150 \
words. Cover: what the chart looks like with the 3 strongest reasons, key support and \
resistance, the price that would change that picture, and the best counterargument.";

/// A price area that turned the price at least twice.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Zone {
    pub(crate) low: f64,
    pub(crate) high: f64,
    pub(crate) touches: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Direction {
    Up,
    Down,
    Mixed,
}

impl Direction {
    pub(crate) fn trend(self) -> &'static str {
        match self {
            Self::Up => "UP",
            Self::Down => "DOWN",
            Self::Mixed => "MIXED",
        }
    }

    /// Words for the bias. They describe the chart: on 63 stocks the bias did
    /// not tell the next 5 days from any others (`evalstats::evidence_for`).
    pub(crate) fn bias(self) -> &'static str {
        match self {
            Self::Up => "CHART STRONG",
            Self::Down => "CHART WEAK",
            Self::Mixed => "CHART MIXED",
        }
    }
}

/// What the RSI says about the days behind it. This is the one reading of it
/// everywhere: neither end leans up or down, because on 63 stocks the 5 days
/// after either were like any other 5 (`evalstats::evidence_for`).
pub(crate) fn rsi_meaning(rsi: f64) -> &'static str {
    match rsi {
        rsi if rsi >= 70.0 => "overbought: it has risen very fast",
        rsi if rsi <= 30.0 => "oversold: it has fallen very fast",
        _ => "neither overbought nor oversold",
    }
}

/// Percent changes over the same days.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Relative {
    pub(crate) stock: f64,
    pub(crate) benchmark: f64,
}

/// The price fell below the prior week's low, then closed back above it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Setup {
    pub(crate) date: NaiveDate,
    /// The prior week's low.
    pub(crate) level: f64,
    pub(crate) entry: f64,
    pub(crate) stop: f64,
    pub(crate) target: f64,
    pub(crate) target_name: &'static str,
    pub(crate) reward: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Earnings {
    Checking,
    /// None listed, or Finnhub could not be asked.
    Unverified,
    On(NaiveDate),
}

impl From<Option<NaiveDate>> for Earnings {
    fn from(date: Option<NaiveDate>) -> Self {
        date.map_or(Self::Unverified, Self::On)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Facts {
    pub(crate) ticker: String,
    pub(crate) last_bar: NaiveDate,
    pub(crate) close: f64,
    pub(crate) trend: Direction,
    /// The last two confirmed swing highs, older first.
    pub(crate) swing_highs: Option<[f64; 2]>,
    pub(crate) swing_lows: Option<[f64; 2]>,
    /// Averages of the last 20, 50 and 200 closes.
    pub(crate) averages: [(usize, Option<f64>); 3],
    pub(crate) rsi: Option<f64>,
    pub(crate) macd: Option<Macd>,
    pub(crate) atr: f64,
    /// The last day's volume, against the average of the 20 days before it.
    pub(crate) volume: Option<f64>,
    pub(crate) month: Option<Relative>,
    pub(crate) quarter: Option<Relative>,
    /// Low and high of the last finished week.
    pub(crate) week: Option<(f64, f64)>,
    pub(crate) year: (f64, f64),
    /// Nearest first.
    pub(crate) supports: Vec<Zone>,
    pub(crate) resistances: Vec<Zone>,
    /// A zone the price is inside.
    pub(crate) inside: Option<Zone>,
    /// The setup, or why there is none.
    pub(crate) setup: Result<Setup, String>,
    pub(crate) earnings: String,
    pub(crate) bias: Direction,
    pub(crate) reasons: Vec<String>,
    /// The strongest argument against the bias.
    pub(crate) counter: String,
    /// The strongest argument against taking the setup.
    pub(crate) risk: Option<String>,
    /// The price that proves the bias or the setup wrong.
    pub(crate) wrong: Option<f64>,
    /// Problems with the data.
    pub(crate) notes: Vec<String>,
    /// The last candles, for the chart.
    pub(crate) candles: Vec<Candle>,
}

/// The model's summary, and the numbers in it that are not in the facts.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Summary {
    pub(crate) text: String,
    pub(crate) unknown: Vec<String>,
}

/// One observation, for or against a rise.
struct Signal {
    up: bool,
    weight: i32,
    text: String,
}

/// Removes repeated days and refuses data that can't be trusted.
fn check(history: &DailyHistory) -> Result<(Vec<DailyBar>, Vec<String>), String> {
    let mut notes = Vec::new();
    let mut bars: Vec<DailyBar> = Vec::with_capacity(history.bars.len());
    let mut repeated = 0;
    for bar in &history.bars {
        if bars.last().is_some_and(|last| last.date == bar.date) {
            repeated += 1;
            bars.pop();
        }
        bars.push(*bar);
    }
    if repeated > 0 {
        notes.push(format!("{repeated} repeated days were dropped"));
    }
    let last = bars.last().ok_or("Yahoo has no finished daily candles")?;
    let age = (history.today - last.date).num_days();
    if age > STALE_DAYS {
        return Err(format!(
            "The data is stale: the last finished day is {}",
            last.date
        ));
    }
    let start = last.date - Duration::days(HISTORY_DAYS);
    bars.retain(|bar| bar.date >= start);
    if bars.len() < MIN_BARS {
        return Err(format!(
            "Only {} finished days of prices; {MIN_BARS} are needed",
            bars.len()
        ));
    }
    let bad = bars.iter().filter(|bar| {
        let candle = bar.candle;
        candle.low <= 0.0
            || candle.high < candle.open.max(candle.close) * 0.995
            || candle.low > candle.open.min(candle.close) * 1.005
    });
    let bad = bad.count();
    if bad > 0 {
        return Err(format!("Yahoo sent impossible prices on {bad} days"));
    }
    if bars.windows(2).any(|pair| pair[1].date <= pair[0].date) {
        return Err("Yahoo sent the days out of order".to_string());
    }
    let gaps = bars
        .windows(2)
        .filter(|pair| (pair[1].date - pair[0].date).num_days() > STALE_DAYS)
        .count();
    if gaps > 0 {
        notes.push(format!("{gaps} gaps of over a week in the prices"));
    }
    if bars.len() < ZONE_BARS - 5 {
        notes.push("Under a year of prices, so the 52-week range is shorter".to_string());
    }
    Ok((bars, notes))
}

fn mean(values: impl ExactSizeIterator<Item = f64>) -> f64 {
    let count = values.len() as f64;
    values.sum::<f64>() / count
}

pub(crate) fn simple_average(bars: &[DailyBar], days: usize) -> Option<f64> {
    let start = bars.len().checked_sub(days)?;
    Some(mean(bars[start..].iter().map(|bar| bar.candle.close)))
}

/// Average true range with Wilder's smoothing.
fn average_true_range(bars: &[DailyBar]) -> Option<f64> {
    let ranges: Vec<f64> = bars
        .windows(2)
        .map(|pair| {
            let (before, candle) = (pair[0].candle.close, pair[1].candle);
            candle.high.max(before) - candle.low.min(before)
        })
        .collect();
    let (first, rest) = ranges.split_at_checked(ATR_PERIOD)?;
    let period = ATR_PERIOD as f64;
    let start = mean(first.iter().copied());
    let atr = rest
        .iter()
        .fold(start, |atr, range| (atr * (period - 1.0) + range) / period);
    (atr > 0.0).then_some(atr)
}

pub(crate) fn volume_ratio(bars: &[DailyBar]) -> Option<f64> {
    let (last, before) = bars.split_last()?;
    let start = before.len().checked_sub(VOLUME_DAYS)?;
    let volumes: Vec<f64> = before[start..]
        .iter()
        .map(|bar| bar.candle.volume)
        .collect::<Option<_>>()?;
    let usual = mean(volumes.into_iter());
    (usual > 0.0).then_some(last.candle.volume? / usual)
}

/// Swing highs, then swing lows, oldest first. Each counts only once the
/// candles after it have closed, so later ones never change it.
fn pivots(bars: &[DailyBar]) -> (Vec<f64>, Vec<f64>) {
    let turns = |price: &dyn Fn(&DailyBar) -> f64| -> Vec<f64> {
        (PIVOT_SIDE..bars.len().saturating_sub(PIVOT_SIDE))
            .filter(|&index| {
                let here = price(&bars[index]);
                bars[index - PIVOT_SIDE..index]
                    .iter()
                    .all(|bar| here > price(bar))
                    && bars[index + 1..=index + PIVOT_SIDE]
                        .iter()
                        .all(|bar| here >= price(bar))
            })
            .map(|index| price(&bars[index]))
            .collect()
    };
    let highs = turns(&|bar| bar.candle.high);
    let lows = turns(&|bar| -bar.candle.low);
    (highs, lows.into_iter().map(|low| -low).collect())
}

/// Groups swing points of the last year that are close in price, lowest first.
fn zones(bars: &[DailyBar], atr: f64) -> Vec<Zone> {
    let (highs, lows) = pivots(&bars[bars.len().saturating_sub(ZONE_BARS)..]);
    let mut prices: Vec<f64> = highs.into_iter().chain(lows).collect();
    prices.sort_by(f64::total_cmp);
    let mut found: Vec<Zone> = Vec::new();
    for price in prices {
        match found.last_mut() {
            Some(zone) if price - zone.low <= atr * ZONE_WIDTH => {
                zone.high = price;
                zone.touches += 1;
            }
            _ => found.push(Zone {
                low: price,
                high: price,
                touches: 1,
            }),
        }
    }
    found.retain(|zone| zone.touches >= 2);
    found
}

fn monday(date: NaiveDate) -> NaiveDate {
    date - Duration::days(date.weekday().num_days_from_monday().into())
}

pub(crate) fn low_and_high(bars: &[DailyBar]) -> (f64, f64) {
    bars.iter()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), bar| {
            (low.min(bar.candle.low), high.max(bar.candle.high))
        })
}

pub(crate) fn last_year(bars: &[DailyBar]) -> &[DailyBar] {
    let start = bars[bars.len() - 1].date - Duration::days(365);
    &bars[bars.partition_point(|bar| bar.date <= start)..]
}

/// The days of the week that `bars` ends in, and of the week before it.
fn last_weeks(bars: &[DailyBar]) -> Option<(&[DailyBar], &[DailyBar])> {
    let this = monday(bars.last()?.date);
    let start = bars.partition_point(|bar| bar.date < this);
    let before = monday(bars[..start].last()?.date);
    let from = bars[..start].partition_point(|bar| bar.date < before);
    Some((&bars[from..start], &bars[start..]))
}

/// Low and high of the last week that is over.
fn finished_week(bars: &[DailyBar], today: NaiveDate) -> Option<(f64, f64)> {
    let (before, this) = last_weeks(bars)?;
    let last = this.last()?.date;
    let days = if bars.iter().any(|bar| is_weekend(bar.date)) {
        6
    } else {
        4
    };
    let end = monday(last) + Duration::days(days);
    let over = last >= end || today > end;
    Some(low_and_high(if over { this } else { before }))
}

/// The setup completed by the last of `bars`, or why it is no good. `None`
/// when that day did not complete one. It sees nothing after that day.
pub(crate) fn setup_on_last(bars: &[DailyBar]) -> Option<Result<Setup, String>> {
    let (before, this) = last_weeks(bars)?;
    let (level, week_high) = low_and_high(before);
    let mut swept: Option<f64> = None;
    let mut completed = None;
    for bar in this {
        completed = None;
        if bar.candle.low < level {
            swept = Some(swept.unwrap_or(f64::INFINITY).min(bar.candle.low));
        }
        if bar.candle.close > level {
            completed = swept.take();
        }
    }
    let sweep_low = completed?;
    let last = this.last()?;
    let (date, entry) = (last.date, last.candle.close);
    let atr = average_true_range(bars)?;
    let stop = sweep_low - atr / 2.0;

    let mut above: Vec<(f64, &'static str)> = zones(bars, atr)
        .iter()
        .map(|zone| (zone.low, "resistance zone"))
        .collect();
    above.push((week_high, "prior week's high"));
    above.push((low_and_high(last_year(bars)).1, "52-week high"));
    let nearest = above
        .into_iter()
        .filter(|(price, _)| *price > entry)
        .min_by(|a, b| a.0.total_cmp(&b.0));
    let Some((target, target_name)) = nearest else {
        return Some(Err(format!(
            "Reclaimed {level:.2} on {date}, but there is no resistance above to aim for"
        )));
    };
    let reward = (target - entry) / (entry - stop);
    if reward < MIN_REWARD {
        return Some(Err(format!(
            "Reclaimed {level:.2} on {date}, but reward:risk is {reward:.2}, under 2 \
(entry {entry:.2}, stop {stop:.2}, target {target:.2})"
        )));
    }
    Some(Ok(Setup {
        date,
        level,
        entry,
        stop,
        target,
        target_name,
        reward,
    }))
}

/// The newest setup of the last few days, if it is still open.
fn current_setup(bars: &[DailyBar]) -> Result<Setup, String> {
    let oldest = bars.len().saturating_sub(HOLD_DAYS) + 1;
    let (count, setup) = (oldest..=bars.len())
        .rev()
        .find_map(|count| Some((count, setup_on_last(&bars[..count])?)))
        .ok_or_else(|| {
            format!("No close back above a broken prior week's low in the last {HOLD_DAYS} days")
        })?;
    let setup = setup?;
    for bar in &bars[count..] {
        // When both were hit on one day, assume the worse came first.
        if bar.candle.low <= setup.stop {
            return Err(format!(
                "The setup of {} hit its stop at {:.2} on {}",
                setup.date, setup.stop, bar.date
            ));
        }
        if bar.candle.high >= setup.target {
            return Err(format!(
                "The setup of {} already reached its target of {:.2} on {}",
                setup.date, setup.target, bar.date
            ));
        }
    }
    Ok(setup)
}

/// Change over the last `days` trading days, next to the benchmark's change
/// between the same dates.
fn relative(bars: &[DailyBar], benchmark: &[DailyBar], days: usize) -> Option<Relative> {
    let last = bars.last()?;
    let first = bars.get(bars.len().checked_sub(days + 1)?)?;
    let on = |date: NaiveDate| {
        let bar = benchmark[..benchmark.partition_point(|bar| bar.date <= date)].last()?;
        ((date - bar.date).num_days() <= 4).then_some(bar.candle.close)
    };
    let change = |from: f64, to: f64| (to / from - 1.0) * 100.0;
    Some(Relative {
        stock: change(first.candle.close, last.candle.close),
        benchmark: change(on(first.date)?, on(last.date)?),
    })
}

fn last_two(prices: &[f64]) -> Option<[f64; 2]> {
    prices.last_chunk().copied()
}

/// Works out everything from finished daily candles. `benchmark` is `None`
/// when its prices could not be fetched or the ticker is the benchmark.
pub(crate) fn analyze(
    ticker: &str,
    history: &DailyHistory,
    benchmark: Option<&DailyHistory>,
    earnings: Earnings,
) -> Result<Facts, String> {
    let (bars, mut notes) = check(history)?;
    let candles: Vec<Candle> = bars.iter().map(|bar| bar.candle).collect();
    let last = bars[bars.len() - 1];
    let close = last.candle.close;
    let atr = average_true_range(&bars).ok_or("The price has not moved")?;

    let averages = [20, 50, 200].map(|days| (days, simple_average(&bars, days)));
    let trend = match (averages[1].1, averages[2].1) {
        (Some(middle), Some(slow)) if close > middle && middle > slow => Direction::Up,
        (Some(middle), Some(slow)) if close < middle && middle < slow => Direction::Down,
        _ => Direction::Mixed,
    };
    let (highs, lows) = pivots(&bars);
    let (swing_highs, swing_lows) = (last_two(&highs), last_two(&lows));

    let all_zones = zones(&bars, atr);
    let supports: Vec<Zone> = all_zones
        .iter()
        .rev()
        .filter(|zone| zone.high < close)
        .take(MAX_ZONES)
        .copied()
        .collect();
    let resistances: Vec<Zone> = all_zones
        .iter()
        .filter(|zone| zone.low > close)
        .take(MAX_ZONES)
        .copied()
        .collect();
    let inside = all_zones
        .iter()
        .find(|zone| (zone.low..=zone.high).contains(&close))
        .copied();

    let benchmark = benchmark.filter(|_| ticker != BENCHMARK);
    let compare = |days| benchmark.and_then(|benchmark| relative(&bars, &benchmark.bars, days));
    let (month, quarter) = (compare(21), compare(63));
    if month.is_none() && ticker != BENCHMARK {
        notes.push(format!("No {BENCHMARK} prices to compare with"));
    }

    let days_to_report = match earnings {
        Earnings::On(date) => Some((date - history.today).num_days()),
        _ => None,
    };
    let earnings_text = match (earnings, days_to_report) {
        (Earnings::On(date), Some(days)) => format!("expected {date}, in {days} days"),
        (Earnings::Checking, _) => "checking".to_string(),
        _ => "unverified".to_string(),
    };

    let mut facts = Facts {
        ticker: ticker.to_string(),
        last_bar: last.date,
        close,
        trend,
        swing_highs,
        swing_lows,
        averages,
        rsi: latest_rsi(&candles),
        macd: latest_macd(&candles),
        atr,
        volume: volume_ratio(&bars),
        month,
        quarter,
        week: finished_week(&bars, history.today),
        year: low_and_high(last_year(&bars)),
        supports,
        resistances,
        inside,
        setup: current_setup(&bars),
        earnings: earnings_text,
        bias: Direction::Mixed,
        reasons: Vec::new(),
        counter: String::new(),
        risk: None,
        wrong: None,
        notes,
        candles: candles[candles.len().saturating_sub(CHART_BARS)..].to_vec(),
    };
    let soon = days_to_report
        .filter(|days| (0..=EARNINGS_SOON_DAYS).contains(days))
        .map(|days| format!("earnings are due in {days} days and can jump past any stop"));
    let rose = last.candle.close >= bars[bars.len() - 2].candle.close;
    facts.judge(soon, rose);
    Ok(facts)
}

impl Facts {
    /// Both swing highs and lows rising or falling.
    pub(crate) fn structure(&self) -> Direction {
        match (self.swing_highs, self.swing_lows) {
            (Some(highs), Some(lows)) if highs[1] > highs[0] && lows[1] > lows[0] => Direction::Up,
            (Some(highs), Some(lows)) if highs[1] < highs[0] && lows[1] < lows[0] => {
                Direction::Down
            }
            _ => Direction::Mixed,
        }
    }

    fn signals(&self, rose: bool) -> Vec<Signal> {
        let mut signals = Vec::new();
        let mut add = |up, weight, text: String| signals.push(Signal { up, weight, text });
        match self.trend {
            Direction::Mixed => {
                if let Some(slow) = self.averages[2].1 {
                    let up = self.close > slow;
                    let side = if up { "above" } else { "below" };
                    add(
                        up,
                        1,
                        format!("price is {side} its 200-day average of {slow:.2}"),
                    );
                }
            }
            trend => {
                let up = trend == Direction::Up;
                let side = if up { "above" } else { "below" };
                add(
                    up,
                    3,
                    format!(
                        "price is {side} its 50-day average, which is {side} its 200-day average"
                    ),
                );
            }
        }
        match self.structure() {
            Direction::Up => add(true, 2, "swing highs and lows are rising".to_string()),
            Direction::Down => add(false, 2, "swing highs and lows are falling".to_string()),
            Direction::Mixed => {}
        }
        if let (Some(month), Some(quarter)) = (self.month, self.quarter) {
            let ahead = [month, quarter].map(|change| change.stock > change.benchmark);
            if ahead[0] == ahead[1] {
                let verb = if ahead[0] { "beat" } else { "lagged" };
                add(
                    ahead[0],
                    2,
                    format!("it {verb} {BENCHMARK} over both 1 and 3 months"),
                );
            }
        }
        if let Ok(setup) = &self.setup {
            add(
                true,
                2,
                format!("it reclaimed the prior week's low of {:.2}", setup.level),
            );
        }
        if let Some(macd) = self.macd.filter(|macd| macd.line != macd.signal) {
            let up = macd.line > macd.signal;
            let side = if up { "above" } else { "below" };
            add(up, 1, format!("MACD is {side} its signal line"));
        }
        if let Some(volume) = self.volume.filter(|volume| *volume >= 1.5) {
            let day = if rose { "rise" } else { "fall" };
            add(
                rose,
                1,
                format!("the last day's {day} came on {volume:.2} times the usual volume"),
            );
        }
        if let Some(zone) = self.resistances.first()
            && zone.low - self.close <= self.atr
        {
            add(
                false,
                1,
                format!(
                    "resistance at {:.2} is less than a usual day away",
                    zone.low
                ),
            );
        }
        if let Some(zone) = self.supports.first()
            && self.close - zone.high <= self.atr
        {
            add(
                true,
                1,
                format!("support at {:.2} is less than a usual day away", zone.high),
            );
        }
        signals
    }

    /// Weighs the signals into a bias, its reasons and the case against it. The
    /// weights are a judgement about what a chart looks like, not fitted.
    fn judge(&mut self, earnings_soon: Option<String>, rose: bool) {
        let mut signals = self.signals(rose);
        signals.sort_by_key(|signal| -signal.weight);
        let score: i32 = signals
            .iter()
            .map(|signal| {
                if signal.up {
                    signal.weight
                } else {
                    -signal.weight
                }
            })
            .sum();
        self.bias = match score {
            3.. => Direction::Up,
            ..=-3 => Direction::Down,
            _ => Direction::Mixed,
        };
        let strongest = |up: bool| {
            signals
                .iter()
                .find(|signal| signal.up == up)
                .map(|signal| signal.text.clone())
        };
        // Trades are long only, so a tie is argued against as if bullish.
        let leans_up = score >= 0;
        self.counter = strongest(!leans_up)
            .or_else(|| earnings_soon.clone())
            .unwrap_or_else(|| "none of the checks disagree".to_string());
        self.reasons = signals
            .iter()
            .filter(|signal| match self.bias {
                Direction::Mixed => signal.text != self.counter,
                _ => signal.up == leans_up,
            })
            .take(3)
            .map(|signal| match (self.bias, signal.up) {
                // These point both ways, so each says which.
                (Direction::Mixed, true) => format!("strong: {}", signal.text),
                (Direction::Mixed, false) => format!("weak: {}", signal.text),
                _ => signal.text.clone(),
            })
            .collect();
        if self.setup.is_ok() {
            // From `eval_week_low`: 43% of 958 trades won after costs.
            const USUAL: &str = "more than half of these setups lost money in an eleven-year test";
            self.risk = earnings_soon
                .or_else(|| strongest(false))
                .or_else(|| Some(USUAL.to_string()));
        }
        self.wrong = match (&self.setup, self.bias) {
            (Ok(setup), _) => Some(setup.stop),
            (_, Direction::Up) => self
                .swing_lows
                .map(|lows| lows[1])
                .filter(|low| *low < self.close)
                .or_else(|| self.supports.first().map(|zone| zone.low)),
            (_, Direction::Down) => self
                .swing_highs
                .map(|highs| highs[1])
                .filter(|high| *high > self.close)
                .or_else(|| self.resistances.first().map(|zone| zone.high)),
            _ => None,
        };
    }

    /// The facts in words, for the model: it misreads bare numbers.
    pub(crate) fn context(&self) -> String {
        const MISSING: &str = "not available";
        let price = |value: Option<f64>| {
            value.map_or_else(|| MISSING.to_string(), |value| format!("{value:.2}"))
        };
        let zone_list = |zones: &[Zone]| {
            if zones.is_empty() {
                return MISSING.to_string();
            }
            zones.iter().map(Zone::text).collect::<Vec<_>>().join("; ")
        };
        let mut lines = vec![
            format!("Ticker: {}", self.ticker),
            format!("Last finished day: {}", self.last_bar),
            format!("Close: {:.2}", self.close),
            format!(
                "Picture: {}. This describes past prices and is not a forecast",
                self.bias.bias().to_lowercase()
            ),
        ];
        for (index, reason) in self.reasons.iter().enumerate() {
            lines.push(format!("Reason {}: {reason}", index + 1));
        }
        lines.push(format!("Best counterargument: {}", self.counter));
        lines.push(match self.wrong {
            Some(wrong) if self.setup.is_ok() => {
                format!("Price that proves the long setup wrong: {wrong:.2}")
            }
            Some(wrong) => format!("Price that would change the picture: {wrong:.2}"),
            None => {
                format!("Price that would change the picture: {MISSING}, as it is mixed")
            }
        });
        lines.push(format!("Trend: {}", self.trend.trend().to_lowercase()));
        for (days, average) in self.averages {
            lines.push(format!("{days}-day average: {}", price(average)));
        }
        lines.push(format!("Support: {}", zone_list(&self.supports)));
        lines.push(format!("Resistance: {}", zone_list(&self.resistances)));
        if let Some(zone) = &self.inside {
            lines.push(format!("Price is inside a zone: {}", zone.text()));
        }
        lines.push(format!(
            "Last finished week: low {}, high {}",
            price(self.week.map(|week| week.0)),
            price(self.week.map(|week| week.1))
        ));
        lines.push(format!(
            "52-week range: low {:.2}, high {:.2}",
            self.year.0, self.year.1
        ));
        lines.push(format!(
            "RSI (14): {}",
            self.rsi.map_or_else(
                || MISSING.to_string(),
                |rsi| format!("{rsi:.1}, {}", rsi_meaning(rsi))
            )
        ));
        lines.push(match self.macd {
            Some(macd) => format!("MACD: {:.2}, signal line {:.2}", macd.line, macd.signal),
            None => format!("MACD: {MISSING}"),
        });
        lines.push(format!("Average true range (14): {:.2}", self.atr));
        lines.push(match self.volume {
            Some(volume) => format!("Last day's volume: {volume:.2} times its 20-day average"),
            None => format!("Volume: {MISSING}"),
        });
        for (name, change) in [("1-month", self.month), ("3-month", self.quarter)] {
            lines.push(match change {
                Some(change) => format!(
                    "{name} change: {:.1}%, against {:.1}% for {BENCHMARK}",
                    change.stock, change.benchmark
                ),
                None => format!("{name} change against {BENCHMARK}: {MISSING}"),
            });
        }
        match &self.setup {
            Ok(setup) => {
                lines.push(format!(
                    "Long setup from {}: entry {:.2}, stop {:.2}, target {:.2}, reward:risk {:.2}",
                    setup.date, setup.entry, setup.stop, setup.target, setup.reward
                ));
                lines.push(format!(
                    "Main risk of the setup: {}",
                    self.risk.as_deref().unwrap_or(MISSING)
                ));
            }
            // The reason would only tempt the model to call it a trigger.
            Err(_) => lines.push("Setup: no trade setup now".to_string()),
        }
        lines.push(format!("Next earnings: {}", self.earnings));
        lines.join("\n")
    }
}

impl Zone {
    pub(crate) fn text(&self) -> String {
        format!(
            "{:.2} to {:.2} ({} touches)",
            self.low, self.high, self.touches
        )
    }
}

/// Has the local model put the facts into words. It gets one more try if it
/// uses a number that is not in them.
pub(crate) fn summarize(purpose: Purpose, facts: &Facts) -> Result<Summary, String> {
    let sheet = technical_sheet(facts);
    let check = ProseCheck {
        sheet: &sheet,
        subject: &facts.ticker,
        also: "",
    };
    let problems = |text: &str| check.problems(text);
    let mut summary = summarize_with(&facts.context(), problems, |messages| {
        chat_stream(purpose, messages, SUMMARY_TOKENS, |_| {}).map_err(|err| err.to_string())
    })?;
    let (text, wrong) = check.or_fallback(&summary.text, || technical_plain(facts));
    summary.text = if wrong.is_empty() {
        text
    } else {
        format!(
            "In the words of the app, as the model's text did not match the data ({}).\n{text}",
            wrong.join("; ")
        )
    };
    summary.unknown.clear();
    Ok(summary)
}

fn summarize_with(
    facts: &str,
    problems: impl Fn(&str) -> Vec<String>,
    ask: impl Fn(&[ChatMessage]) -> Result<String, String>,
) -> Result<Summary, String> {
    let mut messages = vec![
        ChatMessage::system(SYSTEM_PROMPT),
        ChatMessage::user(format!("FACTS\n{facts}")),
    ];
    let text = ask(&messages)?;
    let unknown = problems(&text);
    if unknown.is_empty() {
        return Ok(Summary { text, unknown });
    }
    messages.push(ChatMessage::assistant(text));
    messages.push(ChatMessage::user(format!(
        "These do not match the facts: {}. Write the summary again using only what the facts \
say, with numbers copied from them.",
        unknown.join(", ")
    )));
    let text = ask(&messages)?;
    let unknown = problems(&text);
    Ok(Summary { text, unknown })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::guard::unknown_numbers;
    use std::cell::RefCell;

    fn day(text: &str) -> NaiveDate {
        text.parse().unwrap()
    }

    /// Weekday candles ending on `last`, from (high, low, close).
    fn bars(last: &str, prices: &[(f64, f64, f64)]) -> Vec<DailyBar> {
        let mut date = day(last);
        let mut bars: Vec<DailyBar> = prices
            .iter()
            .rev()
            .map(|&(high, low, close)| {
                while is_weekend(date) {
                    date -= Duration::days(1);
                }
                let bar = DailyBar {
                    date,
                    candle: Candle {
                        timestamp: date.and_hms_opt(14, 30, 0).unwrap().and_utc().timestamp(),
                        open: close,
                        high,
                        low,
                        close,
                        volume: Some(1000.0),
                    },
                };
                date -= Duration::days(1);
                bar
            })
            .collect();
        bars.reverse();
        bars
    }

    fn history(bars: Vec<DailyBar>, today: &str) -> DailyHistory {
        DailyHistory {
            splits: None,
            bars,
            today: day(today),
        }
    }

    /// 100 quiet days between 99 and 101, with an old peak at 112, then a
    /// drop to 97 on Tuesday 22 December that closes at 98 and a close at
    /// 99.5 on Wednesday, back above last week's low of 99.
    fn sweep() -> Vec<DailyBar> {
        let mut prices = vec![(101.0, 99.0, 100.0); 100];
        prices[60] = (112.0, 99.0, 100.0);
        prices.extend([(100.0, 97.0, 98.0), (100.0, 98.0, 99.5)]);
        bars("2026-12-23", &prices)
    }

    pub(crate) fn sample() -> Facts {
        let mut bars = sweep();
        // Last week's high, far enough away to aim for.
        bars[96].candle.high = 108.0;
        analyze(
            "TEST",
            &history(bars, "2026-12-24"),
            None,
            Earnings::Unverified,
        )
        .unwrap()
    }

    #[test]
    fn true_range_counts_gaps_and_smooths_like_wilder() {
        let mut prices = vec![(11.0, 9.0, 10.0); 15];
        let quiet = average_true_range(&bars("2026-12-23", &prices)).unwrap();
        assert!((quiet - 2.0).abs() < 1e-9);
        // A gap from 10 up to 19-20 is a range of 10.
        prices.push((20.0, 19.0, 20.0));
        let gap = average_true_range(&bars("2026-12-23", &prices)).unwrap();
        assert!((gap - (2.0 * 13.0 + 10.0) / 14.0).abs() < 1e-9);
        assert_eq!(average_true_range(&bars("2026-12-23", &prices[..14])), None);
    }

    #[test]
    fn simple_averages_and_volume_use_the_right_days() {
        let prices: Vec<_> = (1..=30).map(f64::from).map(|c| (c, c, c)).collect();
        let mut days = bars("2026-12-23", &prices);
        // The last four closes are 27, 28, 29 and 30.
        assert_eq!(simple_average(&days, 4), Some(28.5));
        assert_eq!(simple_average(&days, 30), Some(15.5));
        assert_eq!(simple_average(&days, 31), None);

        // 19 of the 20 days before the last had 1000 and one had 3000, so the
        // usual is 1100. Neither the last day nor the 21st before it counts.
        days[29].candle.volume = Some(2200.0);
        days[9].candle.volume = Some(3000.0);
        days[8].candle.volume = Some(1e9);
        assert_eq!(volume_ratio(&days), Some(2.0));
        assert_eq!(volume_ratio(&days[..20]), None);
        days[15].candle.volume = None;
        assert_eq!(volume_ratio(&days), None);
    }

    #[test]
    fn a_swing_counts_only_after_three_more_candles_have_closed() {
        let mut prices = vec![(11.0, 9.0, 10.0); 10];
        prices[6] = (15.0, 9.0, 10.0);
        let all = bars("2026-12-23", &prices);
        assert_eq!(pivots(&all).0, [15.0]);
        assert!(pivots(&all[..9]).0.is_empty());
    }

    #[test]
    fn zones_need_two_touches_close_together() {
        let mut prices = vec![(11.0, 9.0, 10.0); 40];
        prices[5].0 = 15.0;
        prices[15].0 = 15.4;
        prices[25].0 = 18.0;
        let found = zones(&bars("2026-12-23", &prices), 1.0);
        assert_eq!(
            found,
            [Zone {
                low: 15.0,
                high: 15.4,
                touches: 2
            }]
        );
    }

    #[test]
    fn a_week_is_over_after_its_last_trading_day() {
        let mut prices = vec![(11.0, 9.0, 10.0); 8];
        prices.extend([(13.0, 10.0, 12.0); 4]);
        // Thursday 24 December, with the market closed on Friday.
        let bars = bars("2026-12-24", &prices);
        assert_eq!(finished_week(&bars, day("2026-12-25")), Some((9.0, 11.0)));
        assert_eq!(finished_week(&bars, day("2026-12-26")), Some((10.0, 13.0)));
    }

    #[test]
    fn a_reclaimed_low_is_a_setup_only_on_the_day_it_closes_back() {
        let bars = sweep();
        assert_eq!(setup_on_last(&bars[..101]), None);
        // Last week's high of 101 is too close.
        let near = setup_on_last(&bars).unwrap().unwrap_err();
        assert!(near.contains("under 2") && near.contains("target 101.00"));

        let setup = sample().setup.unwrap();
        let atr = 2.0 * (setup.stop - 97.0).abs();
        assert_eq!((setup.level, setup.entry), (99.0, 99.5));
        assert_eq!((setup.target, setup.date), (108.0, day("2026-12-23")));
        assert!((1.0..2.5).contains(&atr), "{atr}");
        let reward = (108.0 - 99.5) / (99.5 - setup.stop);
        assert!((setup.reward - reward).abs() < 1e-9);
    }

    #[test]
    fn a_setup_ends_at_its_stop_or_target() {
        let start = |next: (f64, f64, f64)| {
            let mut bars = sweep();
            bars[96].candle.high = 108.0;
            let mut last = bars[101];
            last.date = day("2026-12-24");
            (last.candle.high, last.candle.low, last.candle.close) = next;
            bars.push(last);
            current_setup(&bars)
        };
        assert!(start((101.0, 99.2, 100.0)).is_ok());
        assert!(
            start((101.0, 90.0, 95.0))
                .unwrap_err()
                .contains("hit its stop")
        );
        assert!(start((113.0, 99.2, 100.0)).unwrap_err().contains("target"));
        // Both on one day counts as stopped.
        assert!(start((113.0, 90.0, 95.0)).unwrap_err().contains("stop"));
    }

    #[test]
    fn later_candles_never_change_an_earlier_setup() {
        let all: Vec<DailyBar> = crate::quant::tests::walk(&[1.5; 700])
            .iter()
            .enumerate()
            .map(|(index, candle)| {
                let candle = Candle {
                    high: candle.close * 1.01,
                    low: candle.close * 0.985,
                    ..*candle
                };
                DailyBar {
                    date: day("2024-01-01") + Duration::days(index as i64),
                    candle,
                }
            })
            .collect();
        let mut altered = all.clone();
        for bar in &mut altered[600..] {
            bar.candle.high *= 3.0;
            bar.candle.low *= 0.3;
        }
        let at = |bars: &[DailyBar], count: usize| setup_on_last(&bars[..count]);
        let found = (300..=600).filter(|&count| {
            assert_eq!(at(&all, count), at(&altered, count));
            at(&all, count).is_some()
        });
        assert!(found.count() > 5);
    }

    #[test]
    fn bad_or_old_data_is_refused() {
        let run = |bars, today| {
            analyze("TEST", &history(bars, today), None, Earnings::Checking).map(|_| ())
        };
        assert!(run(sweep(), "2026-12-24").is_ok());
        assert!(run(sweep(), "2027-01-04").unwrap_err().contains("stale"));
        assert!(
            run(sweep()[60..].to_vec(), "2026-12-24")
                .unwrap_err()
                .contains("Only 42")
        );
        assert!(run(Vec::new(), "2026-12-24").is_err());
        let mut broken = sweep();
        broken[50].candle.low = 105.0;
        assert!(
            run(broken, "2026-12-24")
                .unwrap_err()
                .contains("impossible")
        );

        let mut repeated = sweep();
        repeated.push(repeated[101]);
        let facts = analyze(
            "TEST",
            &history(repeated, "2026-12-24"),
            None,
            Earnings::Checking,
        );
        assert!(facts.unwrap().notes[0].contains("1 repeated"));
    }

    #[test]
    fn changes_are_compared_between_the_same_dates() {
        let mut stock = vec![(10.0, 10.0, 10.0); 30];
        stock[29] = (12.0, 12.0, 12.0);
        let stock = bars("2026-12-23", &stock);
        let mut spy = vec![(100.0, 100.0, 100.0); 40];
        spy[39] = (105.0, 105.0, 105.0);
        let spy = bars("2026-12-23", &spy);
        let change = relative(&stock, &spy, 21).unwrap();
        assert!((change.stock - 20.0).abs() < 1e-9 && (change.benchmark - 5.0).abs() < 1e-9);
        let own = history(sweep(), "2026-12-24");
        let facts = analyze(BENCHMARK, &own, Some(&own), Earnings::Checking).unwrap();
        assert!(facts.month.is_none() && !facts.notes.concat().contains(BENCHMARK));
        assert_eq!(relative(&stock, &spy, 63), None);
        assert_eq!(relative(&stock, &spy[..30], 21), None);
    }

    #[test]
    fn the_bias_comes_with_reasons_and_the_case_against_it() {
        // Rises steadily with small dips, so every trend check agrees.
        let prices: Vec<(f64, f64, f64)> = (0..300)
            .map(|index| {
                let close = 100.0 + f64::from(index) * 0.3 + f64::from(index % 10) * 0.4;
                (close + 1.0, close - 1.0, close)
            })
            .collect();
        let rising = history(bars("2026-12-23", &prices), "2026-12-24");
        let facts = analyze("TEST", &rising, None, Earnings::On(day("2026-12-29"))).unwrap();
        assert_eq!((facts.trend, facts.bias), (Direction::Up, Direction::Up));
        assert_eq!(facts.structure(), Direction::Up);
        assert!(facts.reasons[0].contains("50-day average"));
        assert!(!facts.reasons.contains(&facts.counter));
        assert!(facts.wrong.unwrap() < facts.close);
        assert_eq!(facts.earnings, "expected 2026-12-29, in 5 days");

        let setup = sample();
        assert_eq!(
            setup.wrong,
            setup.setup.as_ref().ok().map(|setup| setup.stop)
        );
        assert!(setup.risk.is_some());
    }

    #[test]
    fn an_extreme_rsi_is_described_but_does_not_move_the_bias() {
        assert!(rsi_meaning(70.0).starts_with("overbought"));
        assert!(rsi_meaning(30.0).starts_with("oversold"));
        assert!(rsi_meaning(50.0).starts_with("neither"));
        let with = |rsi| {
            let mut facts = sample();
            facts.rsi = rsi;
            facts.judge(None, true);
            (facts.bias, facts.reasons, facts.counter)
        };
        assert_eq!(with(Some(95.0)), with(None));
        assert_eq!(with(Some(5.0)), with(None));
        let mut facts = sample();
        facts.rsi = Some(82.0);
        let text = facts.context();
        assert!(text.contains("RSI (14): 82.0, overbought"));
        assert!(!text.to_lowercase().contains("bullish"));
    }

    #[test]
    fn numbers_that_are_not_in_the_facts_are_caught() {
        let facts = "Close: 1234.50\nRSI (14): 61.3\n1-month change: -3.2%\n50-day average: 90.00";
        let check = |reply: &str| unknown_numbers(reply, facts);
        assert!(check("1. It closed at $1,234.50.\n2) RSI(14) is 61.3, down 3.2%.").is_empty());
        assert!(check("- **50-day** average is 90.").is_empty());
        assert_eq!(check("Closed at 1234.5, target 1300."), ["1300"]);
        assert_eq!(check("RSI is about 61"), ["61"]);
        assert!(check("It lagged the S&P 500 (SPY).").is_empty());
        assert_eq!(check("Support is at 500."), ["500"]);
        let all = sample().context();
        assert!(unknown_numbers(&all, &all).is_empty());
    }

    #[test]
    fn the_model_gets_one_retry_that_names_the_bad_number() {
        let run = |replies: &[&str]| {
            let replies = RefCell::new(replies.iter());
            let asked = RefCell::new(Vec::new());
            let result = summarize_with(
                "Close: 10.00",
                |text| unknown_numbers(text, "Close: 10.00"),
                |messages| {
                    asked
                        .borrow_mut()
                        .push(messages.last().unwrap().content.clone());
                    replies
                        .borrow_mut()
                        .next()
                        .map(|reply| reply.to_string())
                        .ok_or_else(|| "offline".to_string())
                },
            );
            (result, asked.into_inner())
        };
        let (first, asked) = run(&["Closed at 10.00"]);
        assert!(first.unwrap().unknown.is_empty() && asked.len() == 1);
        let (second, asked) = run(&["Closed at 11", "Closed at 10"]);
        assert_eq!(second.unwrap().text, "Closed at 10");
        assert!(asked[1].contains("not match the facts: 11."));
        let (failed, _) = run(&["Closed at 11", "Closed at 12"]);
        assert_eq!(failed.unwrap().unknown, ["12"]);
        assert_eq!(run(&[]).0, Err("offline".to_string()));
    }

    fn test_tickers(default: &str) -> Vec<String> {
        std::env::var("ROMINALS_TEST_TICKERS")
            .unwrap_or_else(|_| default.to_string())
            .split(',')
            .map(str::to_string)
            .collect()
    }

    /// Prints the facts and the model's summary:
    /// `cargo test --release live_technical -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs the network and the local model"]
    fn live_technical() {
        use crate::api::yahoo::fetch_daily_history;
        let spy = fetch_daily_history(BENCHMARK).unwrap();
        for ticker in test_tickers("AAPL,NVDA") {
            let history = fetch_daily_history(&ticker).unwrap();
            match analyze(&ticker, &history, Some(&spy), Earnings::Unverified) {
                Ok(facts) => {
                    println!("== {}\nnotes {:?}\n", facts.context(), facts.notes);
                    println!("{:#?}\n", summarize(Purpose::User, &facts));
                }
                Err(err) => println!("== {ticker}: {err}\n"),
            }
        }
    }

    /// Replays the setup over five years, with one trade at a time:
    /// `cargo test --release setup_backtest -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs the network"]
    fn setup_backtest() {
        use crate::api::yahoo::fetch_daily_history;
        let tickers = test_tickers(
            "AAPL,MSFT,NVDA,AMZN,GOOGL,META,TSLA,AMD,JPM,BAC,XOM,CVX,JNJ,PFE,KO,PEP,WMT,HD,CAT,BA,DIS,NKE,INTC,MU,CRM,NFLX,UNH,T,SPY,QQQ",
        );
        let (mut results, mut trades, mut any) = (Vec::new(), Vec::new(), Vec::new());
        let mut rejected = 0;
        for ticker in &tickers {
            let bars = fetch_daily_history(ticker).unwrap().bars;
            let percent = |from: f64, to: f64| (to / from - 1.0) * 100.0;
            let mut free_from = 0;
            for count in ZONE_BARS..=bars.len() - HOLD_DAYS {
                let entry = bars[count - 1].candle.close;
                let ahead = &bars[count..count + HOLD_DAYS];
                let end = ahead[HOLD_DAYS - 1].candle.close;
                any.push(percent(entry, end));
                let setup = match setup_on_last(&bars[..count]) {
                    Some(Ok(setup)) if count >= free_from => setup,
                    Some(Err(_)) => {
                        rejected += 1;
                        continue;
                    }
                    _ => continue,
                };
                let hit = ahead.iter().position(|bar| {
                    bar.candle.low <= setup.stop || bar.candle.high >= setup.target
                });
                let exit = match hit.map(|index| ahead[index].candle) {
                    // A gap past the stop fills at the open.
                    Some(candle) if candle.low <= setup.stop => setup.stop.min(candle.open),
                    Some(_) => setup.target,
                    None => end,
                };
                free_from = count + hit.unwrap_or(HOLD_DAYS - 1) + 1;
                results.push((exit - entry) / (entry - setup.stop));
                trades.push(percent(entry, exit));
            }
        }
        let average = |list: &[f64]| mean(list.iter().copied());
        let wins = |list: &[f64]| {
            100.0 * list.iter().filter(|result| **result > 0.0).count() as f64 / list.len() as f64
        };
        let average_result = average(&results);
        let spread = mean(results.iter().map(|r| (r - average_result).powi(2))).sqrt();
        println!(
            "{} trades, {rejected} rejected | {:.0}% won, {average_result:+.3} R each (standard error {:.3}), {:+.2}% each | any {HOLD_DAYS} days: {:.0}% rose, {:+.2}%",
            results.len(),
            wins(&results),
            spread / (results.len() as f64).sqrt(),
            average(&trades),
            wins(&any),
            average(&any),
        );
    }
}
