//! The price chart: candles drawn straight into the terminal grid.
//!
//! It only uses `│ █ ▀ ▄ ─ └ • ●`, which Consolas and other console fonts have.
//! While the market is open, the day chart ends in a live part: the prices of
//! the last minutes on the same scale as the candles.

use super::indicators::Curve;
use super::state::YahooLivePoint;
use super::theme;
use crate::api::yahoo::{Candle, CandleRange};
use chrono::{DateTime, Datelike, Local, TimeZone};
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;

const PRICE_LABELS: u16 = 5;
/// Room for a time label and the space around it.
const TIME_LABEL_SPACING: u16 = 16;
/// Time covered by one column of the live part.
const LIVE_COLUMN_MS: i64 = 5_000;
const LIVE_COLUMNS: u16 = 12;
/// Narrower charts have no live part.
const LIVE_MIN_WIDTH: u16 = 45;
const MAX_BODY_WIDTH: u16 = 5;
/// Keeps a handful of candles together instead of spread across the chart.
const MAX_PITCH: f64 = 8.0;
/// A jump this long between intraday candles means a new trading day.
const SESSION_GAP_SECONDS: i64 = 3 * 60 * 60;

#[derive(Clone, Copy)]
enum Period {
    Minutes(i64),
    Day,
    Weeks(i64),
    Months(i64),
}

/// Candle sizes to choose from, finest first.
const PERIODS: [(Period, &str); 16] = [
    (Period::Minutes(1), "1 MIN"),
    (Period::Minutes(2), "2 MIN"),
    (Period::Minutes(5), "5 MIN"),
    (Period::Minutes(10), "10 MIN"),
    (Period::Minutes(15), "15 MIN"),
    (Period::Minutes(30), "30 MIN"),
    (Period::Minutes(60), "1 HOUR"),
    (Period::Day, "1 DAY"),
    (Period::Weeks(1), "1 WEEK"),
    (Period::Weeks(2), "2 WEEK"),
    (Period::Months(1), "1 MONTH"),
    (Period::Months(3), "3 MONTH"),
    (Period::Months(6), "6 MONTH"),
    (Period::Months(12), "1 YEAR"),
    (Period::Months(24), "2 YEAR"),
    (Period::Months(60), "5 YEAR"),
];

/// Position in `PERIODS` of the data Yahoo sends for a range.
fn finest_period(range: CandleRange) -> usize {
    match range {
        CandleRange::Day => 0,
        CandleRange::Week => 2,
        CandleRange::Month => 4,
        CandleRange::Year => 7,
        CandleRange::All => 8,
    }
}

/// Merges candles into the finest standard size that gives at most `max` of
/// them. Returns the size's name too.
pub(super) fn group(
    candles: &[Candle],
    range: CandleRange,
    max: usize,
) -> (Vec<Candle>, &'static str) {
    let mut result = (Vec::new(), "");
    for (period, name) in &PERIODS[finest_period(range)..] {
        result = (merge(candles, *period), *name);
        if result.0.len() <= max {
            return result;
        }
    }
    let extra = result.0.len() - max;
    result.0.drain(..extra);
    result
}

fn merge(candles: &[Candle], period: Period) -> Vec<Candle> {
    let mut merged: Vec<Candle> = Vec::new();
    let mut session = 0_i64;
    let mut session_start = 0;
    let mut previous_time = i64::MIN;
    let mut previous_key = None;
    for (index, candle) in candles.iter().enumerate() {
        let time = candle.timestamp;
        if time.saturating_sub(previous_time) > SESSION_GAP_SECONDS {
            session += 1;
            session_start = time;
        }
        previous_time = time;

        let key = match period {
            Period::Minutes(minutes) => (session, (time - session_start) / (minutes * 60)),
            Period::Day => (session, 0),
            // The epoch was a Thursday; this makes weeks start on Monday.
            Period::Weeks(weeks) => ((time.div_euclid(86_400) + 3).div_euclid(7 * weeks), 0),
            Period::Months(months) => {
                let month = DateTime::from_timestamp(time, 0).map_or(0, |date| {
                    i64::from(date.year()) * 12 + i64::from(date.month0())
                });
                (month.div_euclid(months), 0)
            }
        };
        // Yahoo ends a day with one lone closing trade; it belongs to the
        // last candle, not to one of its own.
        let closing_trade = index + 1 == candles.len()
            && candle.high <= candle.low
            && matches!(period, Period::Minutes(_))
            && previous_key.is_some_and(|(previous, _)| previous == key.0);
        match merged.last_mut() {
            Some(last) if previous_key == Some(key) || closing_trade => {
                last.high = last.high.max(candle.high);
                last.low = last.low.min(candle.low);
                last.close = candle.close;
            }
            _ => merged.push(*candle),
        }
        previous_key = Some(key);
    }
    merged
}

/// The finished candles that entry setups are looked for in, or `None` for
/// ranges without them. The size is fixed, so that resizing the window can't
/// change the result. The newest candle is still moving and is left out.
pub(crate) fn finished(candles: &[Candle], range: CandleRange) -> Option<Vec<Candle>> {
    let period = match range {
        CandleRange::Day => Period::Minutes(2),
        CandleRange::Year => Period::Day,
        CandleRange::Week | CandleRange::Month | CandleRange::All => return None,
    };
    let mut merged = merge(candles, period);
    merged.pop();
    Some(merged)
}

/// Candles of a fixed size to look for sudden moves in, or `None` for ranges
/// without news notes.
pub(crate) fn for_notes(candles: &[Candle], range: CandleRange) -> Option<Vec<Candle>> {
    let period = match range {
        CandleRange::Day => Period::Minutes(5),
        CandleRange::Week => Period::Minutes(30),
        CandleRange::Month | CandleRange::Year => Period::Day,
        CandleRange::All => return None,
    };
    Some(merge(candles, period))
}

/// The change over the last five minutes in percent, if it is far bigger than
/// the stock's usual five minutes today. Takes one-minute candles.
pub(super) fn major_move(candles: &[Candle]) -> Option<f64> {
    const MINUTES: usize = 5;
    const MIN_PERCENT: f64 = 0.3;
    const TIMES_USUAL: f64 = 3.0;
    /// Fewer changes than this say little about what is usual.
    const MIN_CHANGES: usize = 20;
    let mut changes: Vec<f64> = candles
        .windows(MINUTES + 1)
        .map(|window| (window[MINUTES].close / window[0].close - 1.0) * 100.0)
        .collect();
    let latest = changes.pop()?;
    if changes.len() < MIN_CHANGES || !latest.is_finite() {
        return None;
    }
    let mut sizes: Vec<f64> = changes.iter().map(|change| change.abs()).collect();
    sizes.sort_by(f64::total_cmp);
    let usual = sizes[sizes.len() / 2];
    (latest.abs() >= MIN_PERCENT && latest.abs() >= usual * TIMES_USUAL).then_some(latest)
}

/// Columns for the live part of a chart this wide. A big move gets more, so
/// that more of it can be seen.
pub(super) fn live_columns(width: u16, big_move: bool) -> u16 {
    if width < LIVE_MIN_WIDTH {
        0
    } else if big_move {
        (width / 3).max(LIVE_COLUMNS)
    } else {
        LIVE_COLUMNS
    }
}

/// Width of the price labels and the axis line beside them.
fn axis_width(candles: &[Candle]) -> u16 {
    let widest = candles
        .iter()
        .map(|candle| format!("{:.2}", candle.high).len())
        .max()
        .unwrap_or(0);
    widest as u16 + 2
}

/// How many candles fit, with a gap after each.
pub(super) fn capacity(candles: &[Candle], width: u16) -> usize {
    usize::from(width.saturating_sub(axis_width(candles)) / 2)
}

fn time_label(range: CandleRange, timestamp: i64) -> String {
    let format = match range {
        CandleRange::Day => "%H:%M",
        CandleRange::Week => "%a %d",
        CandleRange::Month => "%d %b",
        CandleRange::Year => "%b %Y",
        CandleRange::All => "%Y",
    };
    Local
        .timestamp_opt(timestamp, 0)
        .single()
        .map_or_else(String::new, |time| time.format(format).to_string())
}

/// Turns prices into rows. Two steps per row, because a half block can end a
/// body in the middle of one.
struct Scale {
    low: f64,
    high: f64,
    steps: u16,
}

impl Scale {
    fn step(&self, price: f64) -> u16 {
        let part = (self.high - price) / (self.high - self.low);
        ((part * f64::from(self.steps)) as u16).min(self.steps.saturating_sub(1))
    }
}

/// A numbered mark above or below the candle where a move began.
pub(super) struct Mark {
    pub(super) timestamp: i64,
    pub(super) number: usize,
    pub(super) up: bool,
}

/// A named price, drawn as a dashed line when it is in view.
pub(super) struct Level {
    pub(super) name: &'static str,
    pub(super) price: f64,
    pub(super) color: Color,
}

/// The newest prices, for the right end of the chart.
pub(super) struct Live<'a> {
    pub(super) points: &'a [YahooLivePoint],
    pub(super) now_ms: i64,
    pub(super) columns: u16,
}

/// What a chart shows besides its candles.
#[derive(Default)]
pub(super) struct Extras<'a> {
    /// One value per candle.
    pub(super) curves: &'a [Curve],
    pub(super) marks: &'a [Mark],
    pub(super) levels: &'a [Level],
    pub(super) live: Option<Live<'a>>,
    /// Marked on the price axis, with its colour.
    pub(super) price: Option<(f64, Color)>,
}

/// Draws grouped candles with their axes.
pub(super) fn draw(
    frame: &mut Frame,
    area: Rect,
    candles: &[Candle],
    range: CandleRange,
    (low, high): (f64, f64),
    extras: &Extras,
) {
    let axis = axis_width(candles);
    if candles.is_empty() || area.width < axis + 2 || area.height < 4 {
        return;
    }
    // Two rows at the bottom hold the time axis and its labels.
    let whole = Rect {
        x: area.x + axis,
        y: area.y,
        width: area.width - axis,
        height: area.height - 2,
    };
    let live = extras
        .live
        .as_ref()
        .filter(|live| live.columns + 2 < whole.width);
    // One more column for the line between the two parts.
    let plot = Rect {
        width: whole.width - live.map_or(0, |live| live.columns + 1),
        ..whole
    };
    let scale = Scale {
        low,
        high,
        steps: plot.height * 2,
    };
    let buffer = frame.buffer_mut();

    draw_axes(buffer, area, whole, &scale);
    let levels = || {
        extras
            .levels
            .iter()
            .filter(|level| (low..=high).contains(&level.price))
    };
    for level in levels() {
        let y = plot.y + scale.step(level.price) / 2;
        for x in (whole.left()..whole.right()).step_by(2) {
            buffer[(x, y)]
                .set_symbol("─")
                .set_style(theme::fg(level.color));
        }
    }

    let pitch = (f64::from(plot.width) / candles.len() as f64).min(MAX_PITCH);
    // Odd widths keep the wick in the middle.
    let room = (pitch as u16).saturating_sub(1).clamp(1, MAX_BODY_WIDTH);
    let body_width = if room.is_multiple_of(2) {
        room - 1
    } else {
        room
    };
    let center = |index: usize| {
        let x = plot.x + ((index as f64 + 0.5) * pitch) as u16;
        x.min(plot.right() - 1)
    };
    for (index, candle) in candles.iter().enumerate() {
        draw_candle(buffer, plot, &scale, candle, center(index), body_width);
    }
    for curve in extras.curves {
        draw_curve(buffer, plot, &scale, curve, center);
    }
    for mark in extras.marks {
        // The candle that the time falls in, whatever their size on screen.
        let Some(index) = candles
            .iter()
            .rposition(|candle| candle.timestamp <= mark.timestamp)
        else {
            continue;
        };
        draw_mark(buffer, plot, &scale, &candles[index], center(index), mark);
    }
    for level in levels() {
        draw_level_name(buffer, plot, &scale, level);
    }
    if let Some(live) = live {
        draw_live(buffer, whole, &scale, live);
    }
    if let Some((price, color)) = extras
        .price
        .filter(|(price, _)| (low..=high).contains(price))
    {
        let text = format!("{price:>width$.2}", width = usize::from(axis) - 2);
        let y = plot.y + scale.step(price) / 2;
        buffer.set_string(area.x, y, text, theme::block(color));
    }

    let last = candles.len() - 1;
    let mut next_free = area.x;
    let labels = usize::from((plot.width / TIME_LABEL_SPACING).clamp(2, 8));
    for part in 0..=labels {
        let index = last * part / labels;
        let text = time_label(range, candles[index].timestamp);
        let width = text.chars().count() as u16;
        let x = center(index)
            .saturating_sub(width / 2)
            .min(plot.right().saturating_sub(width));
        if x >= next_free && x + width <= plot.right() {
            buffer.set_string(x, area.bottom() - 1, &text, theme::fg(theme::AMBER));
            next_free = x + width + 1;
        }
    }
}

/// Names a level at the end of its line, or at the start if a candle is there.
fn draw_level_name(buffer: &mut Buffer, plot: Rect, scale: &Scale, level: &Level) {
    let text = format!(" {} {:.2} ", level.name, level.price);
    let width = text.chars().count() as u16;
    if width > plot.width {
        return;
    }
    let y = plot.y + scale.step(level.price) / 2;
    let free = |x: &u16| (*x..x + width).all(|x| matches!(buffer[(x, y)].symbol(), " " | "─"));
    if let Some(x) = [plot.right() - width, plot.left()].into_iter().find(free) {
        buffer.set_string(x, y, text, theme::fg(level.color));
    }
}

/// The newest prices as a line that moves left as time passes. Each column
/// covers every price in its few seconds, joined to the one before.
fn draw_live(buffer: &mut Buffer, whole: Rect, scale: &Scale, live: &Live) {
    let left = whole.right() - live.columns;
    for y in whole.top()..whole.bottom() {
        buffer[(left - 1, y)]
            .set_symbol("│")
            .set_style(theme::fg(theme::PANEL_BAR));
    }
    let seconds = i64::from(live.columns) * LIVE_COLUMN_MS / 1_000;
    let start = format!("-{seconds}s");
    let y = whole.bottom() + 1;
    buffer.set_string(left, y, start, theme::fg(theme::AMBER));
    buffer.set_string(whole.right() - 3, y, "now", theme::fg(theme::AMBER));

    let inside = |price: f64| price.clamp(scale.low, scale.high);
    let mut previous: Option<f64> = None;
    let mut newest = None;
    for column in 0..live.columns {
        let age = i64::from(live.columns - 1 - column);
        let mut prices = live
            .points
            .iter()
            .filter(|point| (live.now_ms - point.timestamp_ms).max(0) / LIVE_COLUMN_MS == age)
            .map(|point| inside(point.price))
            .peekable();
        // Without a new price the last one still stands.
        let Some(first) = prices.peek().copied().or(previous) else {
            continue;
        };
        let from = previous.unwrap_or(first);
        let (mut low, mut high, mut last) = (from, from, first);
        for price in prices {
            (low, high, last) = (low.min(price), high.max(price), price);
        }
        let color = if last > from {
            theme::UP
        } else if last < from {
            theme::DOWN
        } else {
            theme::VALUE
        };
        let (top, bottom) = (scale.step(high), scale.step(low));
        let x = left + column;
        for row in top / 2..=bottom / 2 {
            let symbol = match (top <= row * 2, bottom > row * 2) {
                (true, true) => "█",
                (true, false) => "▀",
                (false, _) => "▄",
            };
            buffer[(x, whole.y + row)]
                .set_symbol(symbol)
                .set_style(theme::fg(color));
        }
        previous = Some(last);
        newest = Some((x, last, color));
    }
    if let Some((x, price, color)) = newest {
        buffer[(x, whole.y + scale.step(price) / 2)]
            .set_symbol("●")
            .set_style(theme::bold(color));
    }
}

/// Above the candle for a rise and below it for a fall, moved further out if
/// another mark is there already.
fn draw_mark(buffer: &mut Buffer, plot: Rect, scale: &Scale, candle: &Candle, x: u16, mark: &Mark) {
    let (color, first, step) = if mark.up {
        (theme::UP, scale.step(candle.high) / 2, -1)
    } else {
        (theme::DOWN, scale.step(candle.low) / 2, 1)
    };
    let style = theme::block(color);
    let (top, bottom) = (i32::from(plot.top()), i32::from(plot.bottom()) - 1);
    let mut y = (i32::from(plot.y + first) + step).clamp(top, bottom);
    while buffer[(x, y as u16)].bg == color && (top..=bottom).contains(&(y + step)) {
        y += step;
    }
    buffer[(x, y as u16)]
        .set_symbol(&mark.number.to_string())
        .set_style(style);
}

fn draw_axes(buffer: &mut Buffer, area: Rect, plot: Rect, scale: &Scale) {
    let line = theme::fg(theme::DIM);
    let axis_x = plot.x - 1;
    for y in plot.top()..plot.bottom() {
        buffer[(axis_x, y)].set_symbol("│").set_style(line);
    }
    buffer[(axis_x, plot.bottom())]
        .set_symbol("└")
        .set_style(line);
    for x in plot.left()..plot.right() {
        buffer[(x, plot.bottom())].set_symbol("─").set_style(line);
    }

    let last_row = plot.height - 1;
    let labels = PRICE_LABELS.min(plot.height);
    for index in 0..labels {
        let part = f64::from(index) / f64::from((labels - 1).max(1));
        let row = (part * f64::from(last_row)).round() as u16;
        let price = scale.high - (scale.high - scale.low) * part;
        let width = usize::from(plot.x - 2 - area.x) + 1;
        buffer.set_stringn(
            area.x,
            plot.y + row,
            format!("{price:>pad$.2}", pad = width - 1),
            width,
            theme::fg(theme::VALUE),
        );
    }
}

/// Dots a line through the candles' centres. It passes behind them, so that
/// their shapes stay readable.
fn draw_curve(
    buffer: &mut Buffer,
    plot: Rect,
    scale: &Scale,
    curve: &Curve,
    center: impl Fn(usize) -> u16,
) {
    let mut dot = |x: u16, price: f64| {
        if !(scale.low..=scale.high).contains(&price) {
            return;
        }
        let cell = &mut buffer[(x, plot.y + scale.step(price) / 2)];
        if matches!(cell.symbol(), " " | "─") {
            cell.set_symbol("•").set_style(theme::fg(curve.color));
        }
    };
    let mut previous: Option<(u16, f64)> = None;
    for (index, value) in curve.values.iter().enumerate() {
        let Some(price) = *value else {
            previous = None;
            continue;
        };
        let x = center(index);
        if let Some((from_x, from_price)) = previous {
            for between in from_x + 1..x {
                let part = f64::from(between - from_x) / f64::from(x - from_x);
                dot(between, from_price + (price - from_price) * part);
            }
        }
        dot(x, price);
        previous = Some((x, price));
    }
}

fn draw_candle(
    buffer: &mut Buffer,
    plot: Rect,
    scale: &Scale,
    candle: &Candle,
    center: u16,
    body_width: u16,
) {
    let style = theme::fg(if candle.close >= candle.open {
        theme::UP
    } else {
        theme::DOWN
    });
    let (wick_top, wick_bottom) = (scale.step(candle.high) / 2, scale.step(candle.low) / 2);
    let (top, bottom) = {
        let (open, close) = (scale.step(candle.open), scale.step(candle.close));
        (open.min(close), open.max(close))
    };
    let half = body_width / 2;
    let left = center.saturating_sub(half).max(plot.left());
    let right = (center + half).min(plot.right() - 1);

    for row in wick_top..=wick_bottom {
        let y = plot.y + row;
        if row < top / 2 || row > bottom / 2 {
            buffer[(center, y)].set_symbol("│").set_style(style);
            continue;
        }
        // Fill the whole row where the body meets its wick, or there would
        // be a gap between them.
        let upper = top <= row * 2 || row > wick_top;
        let lower = bottom > row * 2 || row < wick_bottom;
        let symbol = match (upper, lower) {
            (true, false) => "▀",
            (false, true) => "▄",
            _ => "█",
        };
        for x in left..=right {
            buffer[(x, y)].set_symbol(symbol).set_style(style);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn candle(timestamp: i64, open: f64, high: f64, low: f64, close: f64) -> Candle {
        Candle {
            timestamp,
            open,
            high,
            low,
            close,
        }
    }

    #[test]
    fn grouping_keeps_open_high_low_close_and_the_closing_trade() {
        let start = 1_797_949_800;
        let mut minutes: Vec<Candle> = (0..10)
            .map(|minute| {
                let price = 100.0 + minute as f64;
                candle(
                    start + minute * 60,
                    price,
                    price + 3.0,
                    price - 2.0,
                    price + 1.0,
                )
            })
            .collect();
        minutes.push(candle(start + 600, 105.0, 105.0, 105.0, 105.0));

        let (grouped, name) = group(&minutes, CandleRange::Day, 2);
        assert_eq!(name, "5 MIN");
        assert_eq!(grouped.len(), 2);
        let first = &grouped[0];
        assert_eq!(
            (first.open, first.high, first.low, first.close),
            (100.0, 107.0, 98.0, 105.0)
        );
        assert_eq!((grouped[1].open, grouped[1].close), (105.0, 105.0));
    }

    #[test]
    fn grouping_never_mixes_trading_days() {
        let day = 86_400;
        let candles: Vec<Candle> = (0..3)
            .flat_map(|index| {
                [0, 900, 1_800].map(|offset| candle(index * day + offset, 1.0, 2.0, 0.5, 1.5))
            })
            .collect();
        let (grouped, name) = group(&candles, CandleRange::Month, 4);
        assert_eq!((grouped.len(), name), (3, "1 HOUR"));
        // More than fit at any size: the newest stay.
        let (grouped, _) = group(&candles, CandleRange::Month, 0);
        assert!(grouped.is_empty());
    }

    #[test]
    fn candles_have_bodies_wicks_and_colours() {
        let candles = [
            candle(0, 2.0, 9.0, 1.0, 6.0),
            candle(60, 6.0, 8.0, 1.0, 3.0),
        ];
        let mut terminal = Terminal::new(TestBackend::new(30, 12)).unwrap();
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    frame.area(),
                    &candles,
                    CandleRange::Day,
                    (0.0, 10.0),
                    &Extras {
                        levels: &[Level {
                            name: "PREV CLOSE",
                            price: 5.0,
                            color: theme::AMBER,
                        }],
                        ..Extras::default()
                    },
                );
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let count = |symbol: &str, color| {
            buffer
                .content()
                .iter()
                .filter(|cell| cell.symbol() == symbol && cell.fg == color)
                .count()
        };
        for color in [theme::UP, theme::DOWN] {
            assert!(count("█", color) > 0 && count("│", color) > 0);
        }
        assert!(count("─", theme::AMBER) > 0);
        let text = terminal.backend().to_string();
        assert!(text.contains("10.00") && text.contains("0.00"));
    }
    #[test]
    fn curves_pass_behind_candles_and_skip_missing_values() {
        let candles: Vec<Candle> = (0..4)
            .map(|index| candle(index * 60, 4.0, 6.0, 3.0, 5.0))
            .collect();
        let curve = Curve {
            name: "TEST".to_string(),
            color: theme::CYAN,
            // Missing, behind the candles, then outside the chart.
            values: vec![None, Some(4.5), Some(4.5), Some(99.0)],
        };
        let mut terminal = Terminal::new(TestBackend::new(40, 12)).unwrap();
        let mut render = |curves: &[Curve]| {
            terminal
                .draw(|frame| {
                    let area = frame.area();
                    let range = CandleRange::Day;
                    draw(
                        frame,
                        area,
                        &candles,
                        range,
                        (0.0, 10.0),
                        &Extras {
                            curves,
                            ..Extras::default()
                        },
                    );
                })
                .unwrap();
            terminal.backend().buffer().clone()
        };
        let (without, with) = (render(&[]), render(&[curve]));
        let mut dots = 0;
        for (before, after) in without.content().iter().zip(with.content()) {
            if after.symbol() == "•" {
                assert_eq!((before.symbol(), after.fg), (" ", theme::CYAN));
                dots += 1;
            } else {
                assert_eq!(before, after);
            }
        }
        assert!(dots > 0);
    }

    fn minutes(closes: impl Iterator<Item = f64>) -> Vec<Candle> {
        closes
            .enumerate()
            .map(|(index, close)| candle(index as i64 * 60, close, close, close, close))
            .collect()
    }

    #[test]
    fn only_a_move_far_above_the_usual_is_major() {
        let calm = |index: usize| 100.0 + (index % 3) as f64 * 0.05;
        assert_eq!(major_move(&minutes((0..60).map(calm))), None);
        let drop = |index: usize| calm(index) - index.saturating_sub(56) as f64 * 0.4;
        let found = major_move(&minutes((0..60).map(drop))).unwrap();
        assert!((-1.4..-1.0).contains(&found), "{found}");
        // The same drop is usual for a stock that always moves like this.
        let wild = |index: usize| if index % 10 < 5 { 100.0 } else { 98.8 };
        assert_eq!(major_move(&minutes((0..60).map(wild))), None);
        assert_eq!(major_move(&minutes((0..10).map(drop))), None);
        assert_eq!(major_move(&[]), None);
    }

    #[test]
    fn live_prices_share_the_scale_of_the_candles() {
        let candles = [candle(0, 5.0, 6.0, 4.0, 5.0)];
        let point = |seconds: i64, price| YahooLivePoint {
            timestamp_ms: seconds * 1_000,
            price,
        };
        let points = [point(10, 5.0), point(50, 5.0), point(98, 9.5)];
        let mut terminal = Terminal::new(TestBackend::new(70, 22)).unwrap();
        terminal
            .draw(|frame| {
                let extras = Extras {
                    live: Some(Live {
                        points: &points,
                        now_ms: 100_000,
                        columns: 12,
                    }),
                    price: Some((9.5, theme::UP)),
                    ..Extras::default()
                };
                let area = frame.area();
                draw(
                    frame,
                    area,
                    &candles,
                    CandleRange::Day,
                    (0.0, 10.0),
                    &extras,
                );
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        // The last column holds the jump from 5.00 up to 9.50.
        assert_eq!(buffer[(69, 1)].symbol(), "●");
        assert_eq!(buffer[(69, 5)].symbol(), "█");
        assert_eq!(buffer[(69, 5)].fg, theme::UP);
        // Quiet seconds before it are a flat line.
        assert_eq!(buffer[(66, 10)].fg, theme::VALUE);
        // The price is marked on the axis, on the same row.
        assert_eq!(buffer[(3, 1)].bg, theme::UP);
        let text = terminal.backend().to_string();
        assert!(text.contains("-60s") && text.contains("now"), "{text}");
        assert_eq!(live_columns(30, true), 0);
        assert!(live_columns(120, true) > live_columns(120, false));
    }
}
