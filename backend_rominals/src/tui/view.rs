use super::analysts_tab;
use super::candles;
use super::datasets::{dataset_lines, prose_lines, short_title, wrap};
use super::indicators::{self, Curve, Overlay, Verdict};
use super::radar;
use super::state::{App, MARKET_MOVERS_TITLE, MainTab, SummaryStatus, YahooLivePoint};
use super::technical;
use super::theme::{self, AMBER, DIM, DOWN, UP, VALUE, YELLOW};
use super::watchlist;
use crate::api::fmp::DAILY_CALLS;
use crate::api::google_news;
use crate::api::news::{COMPANY_NEWS_TITLE, MARKET_NEWS_TITLE};
use crate::api::ninjas;
use crate::api::yahoo::{Candle, CandleRange, Meta};
use crate::forecast::Forecast;
use crate::quant::{Outlook, RANGE_DAYS};
use chrono::{Local, TimeZone};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::Style;
use ratatui::symbols;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Axis, Block, Chart, Dataset, GraphType, Paragraph};

const DATASET_MENU_COLUMNS: usize = 3;
/// Consolas, the usual Windows console font, has no Braille characters.
const CHART_MARKER: symbols::Marker = symbols::Marker::HalfBlock;

fn money(v: Option<f64>) -> String {
    match v {
        Some(x) => format!("{x:.2}"),
        None => "n/a".to_string(),
    }
}

fn display_name(meta: &Meta) -> String {
    meta.long_name
        .as_deref()
        .or(meta.short_name.as_deref())
        .unwrap_or(&meta.symbol)
        .to_string()
}

fn change_text(meta: &Meta) -> String {
    match (meta.regular_market_price, meta.chart_previous_close) {
        (Some(price), Some(previous_close)) if previous_close != 0.0 => {
            let delta = price - previous_close;
            let pct = delta / previous_close * 100.0;
            let sign = if delta >= 0.0 { "+" } else { "" };
            format!("{sign}{delta:.2} ({sign}{pct:.2}%)")
        }
        _ => "n/a".to_string(),
    }
}

const RANGE_BAR_CELLS: usize = 18;
const STRIP_COLUMN_GAP: u16 = 4;

fn compact_count(value: Option<i64>) -> String {
    let Some(value) = value else {
        return "n/a".to_string();
    };
    let count = value as f64;
    if count >= 1e9 {
        format!("{:.1}B", count / 1e9)
    } else if count >= 1e6 {
        format!("{:.1}M", count / 1e6)
    } else if count >= 1e3 {
        format!("{:.1}K", count / 1e3)
    } else {
        value.to_string()
    }
}

fn change_arrow(meta: &Meta) -> &'static str {
    match (meta.regular_market_price, meta.chart_previous_close) {
        (Some(price), Some(previous_close)) if previous_close != 0.0 => {
            if price > previous_close {
                "▲ "
            } else if price < previous_close {
                "▼ "
            } else {
                ""
            }
        }
        _ => "",
    }
}

/// Cell of the range bar that marks `price`, or `None` when there is no usable range.
fn range_marker(low: Option<f64>, high: Option<f64>, price: Option<f64>) -> Option<usize> {
    let (low, high, price) = (low?, high?, price?);
    let position = (price - low) / (high - low);
    if high <= low || !position.is_finite() {
        return None;
    }
    let last = (RANGE_BAR_CELLS - 1) as f64;
    Some((position.clamp(0.0, 1.0) * last).round() as usize)
}

fn change_style(meta: &Meta) -> Style {
    match (meta.regular_market_price, meta.chart_previous_close) {
        (Some(price), Some(previous_close)) if previous_close != 0.0 => {
            theme::signed(price - previous_close)
        }
        _ => theme::fg(DIM),
    }
}

pub(super) fn dim(text: impl Into<String>) -> Span<'static> {
    Span::styled(text.into(), theme::fg(DIM))
}

pub(super) fn label(text: impl Into<String>) -> Span<'static> {
    Span::styled(text.into(), theme::fg(AMBER))
}

pub(super) fn value(text: impl Into<String>) -> Span<'static> {
    Span::styled(text.into(), theme::fg(VALUE))
}

pub(super) fn rows<const N: usize>(area: Rect, constraints: [Constraint; N]) -> [Rect; N] {
    Layout::vertical(constraints).areas(area)
}

/// Draws a panel's title bar and returns the area left for its body.
pub(super) fn panel(frame: &mut Frame, area: Rect, title: &str, right: Line<'static>) -> Rect {
    let [bar, body] = rows(area, [Constraint::Length(1), Constraint::Min(0)]);
    let bar_style = Style::default().bg(theme::PANEL_BAR);
    frame.render_widget(
        Paragraph::new(Span::styled(format!(" {title}"), theme::bold(AMBER))).style(bar_style),
        bar,
    );
    let right_width = (right.width() as u16).min(bar.width);
    let right_area = Rect {
        x: bar.right() - right_width,
        width: right_width,
        ..bar
    };
    if usize::from(bar.width) > title.chars().count() + 2 + usize::from(right_width) {
        frame.render_widget(Paragraph::new(right).style(bar_style), right_area);
    }
    Rect {
        x: body.x + 1.min(body.width),
        width: body.width.saturating_sub(2),
        ..body
    }
}

/// Clamps a stored scroll position to the content. Returns it with the last
/// line number visible, for the panel title.
pub(super) fn scroll_position(app: &App, stored: u16, lines: usize, height: u16) -> (u16, String) {
    let max = lines.saturating_sub(usize::from(height));
    app.scroll_max.set(max.min(usize::from(u16::MAX)) as u16);
    let scroll = usize::from(stored).min(max);
    let hint = if max == 0 {
        String::new()
    } else {
        let last = (scroll + usize::from(height)).min(lines);
        format!("{last}/{lines} ↑↓ ")
    };
    (scroll as u16, hint)
}

fn range_line(
    name: &str,
    low: Option<f64>,
    high: Option<f64>,
    price: Option<f64>,
    low_width: usize,
) -> Line<'static> {
    let mut spans = vec![
        label(format!("{name:<7}")),
        value(format!("{:>low_width$} ", money(low))),
    ];
    match range_marker(low, high, price) {
        Some(marker) => spans.extend([
            Span::styled("─".repeat(marker), theme::fg(AMBER)),
            Span::styled("●", theme::bold(YELLOW)),
            dim("─".repeat(RANGE_BAR_CELLS - 1 - marker)),
        ]),
        None => spans.push(dim("─".repeat(RANGE_BAR_CELLS))),
    }
    spans.push(value(format!(" {}", money(high))));
    Line::from(spans)
}

fn quote_strip_columns(meta: &Meta, range: CandleRange) -> [Vec<Line<'static>>; 3] {
    let mut details = vec![display_name(meta)];
    details.extend(meta.full_exchange_name.clone());
    details.extend(meta.currency.clone());

    // Yahoo's previous close is the one before the chart range starts, so
    // the change only covers one day on the daily chart.
    let daily = range == CandleRange::Day;
    let mut headline = vec![
        Span::styled(meta.symbol.clone(), theme::bold(YELLOW)),
        Span::raw("  "),
        Span::styled(money(meta.regular_market_price), theme::bold(VALUE)),
        Span::raw("  "),
        Span::styled(
            format!("{}{}", change_arrow(meta), change_text(meta)),
            change_style(meta),
        ),
    ];
    if !daily {
        headline.push(dim(format!("  {}", range.title_label().to_uppercase())));
    }
    let identity = vec![Line::from(headline), Line::from(label(details.join("  ")))];

    let price = meta.regular_market_price;
    let (day_low, year_low) = (meta.regular_market_day_low, meta.fifty_two_week_low);
    let low_width = money(day_low).len().max(money(year_low).len());
    let ranges = vec![
        range_line(
            "DAY",
            day_low,
            meta.regular_market_day_high,
            price,
            low_width,
        ),
        range_line(
            "52 WK",
            year_low,
            meta.fifty_two_week_high,
            price,
            low_width,
        ),
    ];

    let stats = vec![
        Line::from(vec![
            label("VOLUME      "),
            value(compact_count(meta.regular_market_volume)),
        ]),
        Line::from(vec![
            label(if daily {
                "PREV CLOSE  "
            } else {
                "START CLOSE "
            }),
            value(money(meta.chart_previous_close)),
        ]),
    ];

    [identity, ranges, stats]
}

fn column_width(lines: &[Line]) -> u16 {
    lines.iter().map(Line::width).max().unwrap_or(0) as u16
}

fn render_quote_strip(frame: &mut Frame, app: &App, area: Rect) {
    let inner = Rect {
        x: area.x + 1.min(area.width),
        width: area.width.saturating_sub(2),
        ..area
    };
    let Some(meta) = &app.quote else {
        let (message, style) = match (&app.active_ticker, &app.error) {
            (None, _) => (
                "Type a ticker and press Enter to load a security.".to_string(),
                theme::fg(DIM),
            ),
            (Some(_), Some(error)) => (error.clone(), theme::fg(DOWN)),
            (Some(ticker), None) => (format!("Loading {ticker}..."), theme::fg(DIM)),
        };
        let lines: Vec<Line> = wrap(&message, inner.width.into())
            .into_iter()
            .map(|line| Line::styled(line, style))
            .collect();
        frame.render_widget(Paragraph::new(lines), inner);
        return;
    };

    // Narrow terminals drop whole columns from the right instead of clipping numbers.
    let [identity, ranges, stats] = quote_strip_columns(meta, app.yahoo_range);
    let ranges_width = column_width(&ranges);
    let stats_width = column_width(&stats);
    // Only the first identity line is essential; a long company name may be cut.
    let with_ranges = column_width(&identity[..1]) + STRIP_COLUMN_GAP + ranges_width;
    let with_stats = with_ranges + STRIP_COLUMN_GAP + stats_width;

    let mut columns = vec![(identity, Constraint::Min(0))];
    if inner.width >= with_ranges {
        columns.push((ranges, Constraint::Length(ranges_width)));
    }
    if inner.width >= with_stats {
        columns.push((stats, Constraint::Length(stats_width)));
    }

    let chunks = Layout::default()
        .direction(Direction::Horizontal)
        .spacing(STRIP_COLUMN_GAP)
        .constraints(columns.iter().map(|(_, constraint)| *constraint))
        .split(inner);
    for ((lines, _), chunk) in columns.into_iter().zip(chunks.iter()) {
        frame.render_widget(Paragraph::new(lines), *chunk);
    }
}

fn live_price_points(points: &[YahooLivePoint]) -> Vec<(f64, f64)> {
    let Some(latest_ts) = points.last().map(|point| point.timestamp_ms as f64) else {
        return Vec::new();
    };

    points
        .iter()
        .map(|point| {
            (
                ((point.timestamp_ms as f64 - latest_ts) / 1_000.0).max(-10.0),
                point.price,
            )
        })
        .collect()
}

pub(super) fn padded_bounds(values: &[f64]) -> Option<(f64, f64)> {
    if values.is_empty() {
        return None;
    }

    let min = values.iter().copied().fold(f64::INFINITY, f64::min);
    let max = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if !min.is_finite() || !max.is_finite() {
        return None;
    }

    if (max - min).abs() <= f64::EPSILON {
        let pad = if min.abs() <= 1.0 {
            0.5
        } else {
            min.abs() * 0.01
        };
        return Some((min - pad, max + pad));
    }

    let pad = (max - min) * 0.05;
    Some((min - pad, max + pad))
}

fn range_menu(app: &App) -> Line<'static> {
    let mut spans = Vec::new();
    for (index, range) in CandleRange::ORDERED.iter().enumerate() {
        let style = if index == app.yahoo_range_index() {
            theme::block(AMBER)
        } else {
            theme::fg(VALUE)
        };
        spans.push(Span::styled(format!(" {} ", range.tab_label()), style));
    }
    Line::from(spans)
}

/// Uses the same candles as entry setups where there are any, so that the two
/// agree and a change of candle size on the chart can't blank it.
fn verdict_line(app: &App, shown: &[Candle]) -> Line<'static> {
    let finished = candles::finished(&app.yahoo_candles, app.yahoo_range);
    let size = match app.yahoo_range {
        CandleRange::Day => "  (2 min candles)",
        CandleRange::Year => "  (daily candles)",
        _ => "",
    };
    let candles = finished.as_deref().unwrap_or(shown);
    let Some((verdict, reasons)) = indicators::verdict(candles) else {
        return Line::from(dim("TA  Not enough candles yet"));
    };
    let (text, color) = match verdict {
        Verdict::Good => (" GOOD ", UP),
        Verdict::Bad => (" BAD ", DOWN),
        Verdict::Mixed => (" MIXED ", YELLOW),
    };
    Line::from(vec![
        label("TA "),
        Span::styled(text, theme::block(color)),
        value(format!(" {reasons}")),
        dim(size),
    ])
}

/// The newest indicator values, as many as fit in `width`. They only describe
/// the candles on screen, so they change with the candle size.
fn indicator_line(curves: &[Curve], candles: &[Candle], width: u16) -> Line<'static> {
    let mut groups: Vec<Vec<Span<'static>>> = curves
        .iter()
        .map(|curve| {
            vec![
                Span::styled(format!("{} ", curve.name), theme::fg(curve.color)),
                value(
                    curve
                        .latest()
                        .map_or("-".to_string(), |v| format!("{v:.2}")),
                ),
            ]
        })
        .collect();

    let (text, note, color) = match indicators::latest_rsi(candles) {
        Some(rsi) if rsi >= 70.0 => (format!("{rsi:.0}"), " overbought", DOWN),
        Some(rsi) if rsi <= 30.0 => (format!("{rsi:.0}"), " oversold", UP),
        Some(rsi) => (format!("{rsi:.0}"), " neutral", DIM),
        None => ("-".to_string(), "", DIM),
    };
    groups.push(vec![
        label("RSI "),
        value(text),
        Span::styled(note, theme::fg(color)),
    ]);

    let mut macd = vec![label("MACD ")];
    match indicators::latest_macd(candles) {
        Some(latest) => {
            let (note, color) = if latest.line > latest.signal {
                (" above signal", UP)
            } else if latest.line < latest.signal {
                (" below signal", DOWN)
            } else {
                (" at signal", DIM)
            };
            macd.push(value(format!("{:+.2}", latest.line)));
            macd.push(Span::styled(note, theme::fg(color)));
        }
        None => macd.push(value("-")),
    }
    groups.push(macd);

    fit(groups, width)
}

/// As many of the groups as fit in `width`.
fn fit(groups: Vec<Vec<Span<'static>>>, width: u16) -> Line<'static> {
    let mut line = Line::default();
    for group in groups {
        let group_width: usize = group.iter().map(Span::width).sum();
        if line.width() + group_width > usize::from(width) {
            break;
        }
        line.spans.extend(group);
        line.spans.push(Span::raw("  "));
    }
    line
}

/// Statistics from daily prices, whatever candles are on screen.
fn outlook_line(outlook: &Outlook, width: u16) -> Line<'static> {
    let mut groups = vec![vec![
        label("DAILY "),
        value(format!("±{:.1}%", outlook.usual_move)),
        dim(" usual"),
    ]];
    if let Some(regime) = outlook.regime {
        let color = if regime.volatile >= 0.5 {
            YELLOW
        } else {
            VALUE
        };
        groups.push(vec![
            Span::styled(regime.name(), theme::fg(color)),
            dim(format!(" {:.0}% sure", regime.sure() * 100.0)),
        ]);
    }
    let (low, high) = outlook.range;
    groups.push(vec![
        label(format!("{RANGE_DAYS}D ")),
        value(format!("{low:.2}-{high:.2}")),
        dim(" 9 in 10"),
    ]);
    if let Some(odds) = outlook.odds {
        let verdict = match odds.verdict {
            Verdict::Good => "GOOD",
            Verdict::Bad => "BAD",
            Verdict::Mixed => "MIXED",
        };
        let note = if odds.clear { "" } else { ", no edge" };
        groups.push(vec![
            label(format!("AFTER {verdict} ")),
            value(format!("up {:.0}%", odds.up * 100.0)),
            dim(format!(" (any day {:.0}%{note})", odds.usual * 100.0)),
        ]);
    }
    fit(groups, width)
}

/// One line for each numbered mark on the chart: what moved and why.
fn note_lines(app: &App, width: usize) -> Vec<Line<'static>> {
    let format = match app.yahoo_range {
        CandleRange::Day => "%H:%M",
        CandleRange::Week => "%a %H:%M",
        _ => "%d %b",
    };
    app.chart_notes
        .iter()
        .enumerate()
        .map(|(index, note)| {
            let time = Local
                .timestamp_opt(note.timestamp, 0)
                .single()
                .map_or_else(String::new, |time| time.format(format).to_string());
            let color = if note.percent < 0.0 { DOWN } else { UP };
            let mut line = Line::from(vec![
                Span::styled((index + 1).to_string(), theme::block(color)),
                label(format!(" {time} ")),
                Span::styled(format!("{:+.1}% ", note.percent), theme::fg(color)),
            ]);
            let cause = &note.cause;
            let text = format!("{} ({})", cause.headline, cause.source);
            let room = width.saturating_sub(line.width());
            line.spans
                .push(value(text.chars().take(room).collect::<String>()));
            line
        })
        .collect()
}

fn render_price_chart(frame: &mut Frame, app: &App, area: Rect) {
    let range = app.yahoo_range;
    let menu = range_menu(app);
    let fitting = candles::capacity(&app.yahoo_candles, area.width.saturating_sub(2));
    let (grouped, size) = candles::group(&app.yahoo_candles, range, fitting);
    let mut title = format!(
        "{} PRICE  {}",
        app.active_ticker.as_deref().unwrap_or("-"),
        range.title_label().to_uppercase()
    );
    let with_size = format!("{title}  {size} CANDLES");
    if !grouped.is_empty() && with_size.len() + menu.width() + 2 < usize::from(area.width) {
        title = with_size;
    }
    let mut body = panel(frame, area, &title, menu);
    let curves = indicators::curves(&grouped, app.overlay);
    if app.overlay != Overlay::Off && !grouped.is_empty() && body.height >= 9 {
        let mut lines = vec![
            indicator_line(&curves, &grouped, body.width),
            verdict_line(app, &grouped),
        ];
        if let Some(outlook) = &app.outlook {
            lines.push(outlook_line(outlook, body.width));
        }
        let height = lines.len() as u16;
        let [readout, chart] = rows(body, [Constraint::Length(height), Constraint::Min(0)]);
        frame.render_widget(Paragraph::new(lines), readout);
        body = chart;
    }
    let notes = note_lines(app, body.width.into());
    let note_rows = notes.len() as u16 + 1;
    let show_notes = !notes.is_empty() && !grouped.is_empty() && body.height >= note_rows + 10;
    if show_notes {
        let [chart, legend] = rows(body, [Constraint::Min(0), Constraint::Length(note_rows)]);
        let mut lines = vec![Line::from(label("LIKELY WHY IT MOVED"))];
        lines.extend(notes);
        frame.render_widget(Paragraph::new(lines), legend);
        body = chart;
    }
    let marks: Vec<candles::Mark> = app
        .chart_notes
        .iter()
        .enumerate()
        .filter(|_| show_notes)
        .map(|(index, note)| candles::Mark {
            timestamp: note.timestamp,
            number: index + 1,
            up: note.percent >= 0.0,
        })
        .collect();

    // The curves count too, or wide bands would leave the chart.
    let extremes: Vec<f64> = grouped
        .iter()
        .flat_map(|candle| [candle.low, candle.high])
        .chain(
            curves
                .iter()
                .flat_map(|c| c.values.iter().copied().flatten()),
        )
        .collect();
    let Some(bounds) = padded_bounds(&extremes) else {
        frame.render_widget(Paragraph::new(dim("No price history loaded.")), body);
        return;
    };
    let previous_close = app
        .quote
        .as_ref()
        .and_then(|meta| meta.chart_previous_close);
    candles::draw(
        frame,
        body,
        &grouped,
        range,
        bounds,
        previous_close,
        (&curves, &marks),
    );
}

fn render_live_chart(frame: &mut Frame, app: &App, area: Rect) {
    let points = live_price_points(&app.yahoo_live_prices);
    let latest = points.last().map_or_else(Line::default, |(_, price)| {
        Line::from(vec![value(format!("{price:.2} "))])
    });
    let body = panel(frame, area, "LIVE  LAST 10 SECONDS", latest);
    if points.len() < 2 {
        frame.render_widget(Paragraph::new(dim("Waiting for live prices...")), body);
        return;
    }

    let prices: Vec<f64> = points.iter().map(|(_, price)| *price).collect();
    let (low, high) = padded_bounds(&prices).unwrap_or((0.0, 1.0));
    let color = if prices[prices.len() - 1] >= prices[0] {
        UP
    } else {
        DOWN
    };
    let chart = Chart::new(vec![
        Dataset::default()
            .marker(CHART_MARKER)
            .graph_type(GraphType::Line)
            .style(theme::fg(color))
            .data(&points),
    ])
    .x_axis(
        Axis::default()
            .style(theme::fg(DIM))
            .bounds([-10.0, 0.0])
            .labels([label("-10s"), label("-5s"), label("now")]),
    )
    .y_axis(
        Axis::default()
            .style(theme::fg(DIM))
            .bounds([low, high])
            .labels([value(format!("{low:.2}")), value(format!("{high:.2}"))]),
    );
    frame.render_widget(chart, body);
}

fn render_dataset_menu(frame: &mut Frame, app: &App, area: Rect) {
    let column_width = usize::from(area.width) / DATASET_MENU_COLUMNS;
    let menu_rows = app.finnhub_datasets.len().div_ceil(DATASET_MENU_COLUMNS);
    let lines: Vec<Line> = (0..menu_rows)
        .map(|row| {
            let mut spans = Vec::new();
            for index in (row..app.finnhub_datasets.len()).step_by(menu_rows) {
                let dataset = &app.finnhub_datasets[index];
                let name: String = short_title(&dataset.title)
                    .chars()
                    .take(column_width.saturating_sub(5))
                    .collect();
                let name = format!("{name:<width$}", width = column_width.saturating_sub(5));
                let style = if index == app.active_finnhub_dataset_index {
                    theme::block(AMBER)
                } else if dataset.is_error {
                    theme::fg(DOWN)
                } else {
                    theme::fg(VALUE)
                };
                spans.push(label(format!("{:>2}) ", index + 1)));
                spans.push(Span::styled(name, style));
                spans.push(Span::raw(" "));
            }
            Line::from(spans)
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), area);
}

fn render_datasets(frame: &mut Frame, app: &App, area: Rect) {
    let menu_rows = app.finnhub_datasets.len().div_ceil(DATASET_MENU_COLUMNS) as u16;
    let [menu_area, body_area] = rows(
        area,
        [Constraint::Length(menu_rows + 2), Constraint::Min(3)],
    );
    let menu = panel(
        frame,
        menu_area,
        "COMPANY DATA",
        Line::from(dim("1-9 or Tab ")),
    );
    render_dataset_menu(frame, app, menu);

    let Some(dataset) = app.finnhub_datasets.get(app.active_finnhub_dataset_index) else {
        return;
    };
    // The title bar takes one row and the side margins two columns.
    let width = usize::from(body_area.width.saturating_sub(2));
    let height = body_area.height.saturating_sub(1);
    let lines = match &dataset.content {
        Some(content) if dataset.is_error => wrap(content, width)
            .into_iter()
            .map(|line| Line::styled(line, theme::fg(DOWN)))
            .collect(),
        Some(content) => dataset_lines(&dataset.title, content, width),
        None => {
            let status = if dataset.title == MARKET_MOVERS_TITLE {
                match (google_news::enabled(), app.analysis_loading) {
                    (false, _) => "Google News is off (ROMINALS_GOOGLE_NEWS).",
                    (true, true) => {
                        "Searching Google News. Major stories appear here one by one..."
                    }
                    (true, false) => "Load a ticker to find market-moving news.",
                }
            } else {
                app.finnhub_status
                    .as_deref()
                    .unwrap_or("No data yet. Set ROMINALS_FINNHUB_API_KEY and load a ticker.")
            };
            wrap(status, width)
                .into_iter()
                .map(|line| Line::from(dim(line)))
                .collect()
        }
    };
    let (scroll, hint) = scroll_position(app, dataset.scroll, lines.len(), height);
    let title = dataset.title.to_uppercase();
    let mut right = Line::from(dim(hint));
    if ninjas::STOCK_TITLES.contains(&dataset.title.as_str()) {
        right.spans.push(dim("API NINJAS "));
    }
    let live = match dataset.title.as_str() {
        MARKET_MOVERS_TITLE => &app.movers_live,
        MARKET_NEWS_TITLE if app.feeds_live.is_some() => &app.feeds_live,
        MARKET_NEWS_TITLE | COMPANY_NEWS_TITLE => &app.news_live,
        _ => &None,
    };
    if let Some(live) = live {
        right
            .spans
            .insert(0, Span::styled(live.clone(), theme::fg(UP)));
    }
    let body = panel(frame, body_area, &title, right);
    frame.render_widget(Paragraph::new(lines).scroll((scroll, 0)), body);
}

fn render_market_view(frame: &mut Frame, app: &App, area: Rect) {
    let [charts, data] =
        Layout::horizontal([Constraint::Percentage(58), Constraint::Percentage(42)])
            .spacing(1)
            .areas(area);
    let live_height = if charts.height >= 22 { 8 } else { 0 };
    let [price, live] = rows(
        charts,
        [Constraint::Min(6), Constraint::Length(live_height)],
    );
    render_price_chart(frame, app, price);
    if live_height > 0 {
        // The watchlist shares the row when both fit.
        if app.watchlist.is_empty() || live.width < 70 {
            render_live_chart(frame, app, live);
        } else {
            let [live, watched] = Layout::horizontal([Constraint::Fill(1), Constraint::Fill(1)])
                .spacing(1)
                .areas(live);
            render_live_chart(frame, app, live);
            watchlist::render_short(frame, app, watched);
        }
    }
    render_datasets(frame, app, data);
}

fn summary_status_text(app: &App) -> String {
    match &app.summary.status {
        SummaryStatus::Idle => "idle".to_string(),
        SummaryStatus::Waiting => "macro and micro workers running".to_string(),
        SummaryStatus::Condensing { worker_title } => {
            format!("{worker_title} finished first, condensing both")
        }
        SummaryStatus::Ready => "ready".to_string(),
        SummaryStatus::Failed(err) => format!("failed: {err}"),
    }
}

/// The analysts' target, our own estimate and their average, against the
/// price now.
fn forecast_lines(forecast: &Forecast, now: Option<f64>, width: usize) -> Vec<Line<'static>> {
    let row = |name: &str, price: f64, range: Option<(f64, f64)>, note: &str| {
        let mut spans = vec![label(format!("{name:<13}")), value(format!("{price:>9.2}"))];
        if let Some(now) = now.filter(|now| *now > 0.0) {
            let change = (price / now - 1.0) * 100.0;
            spans.push(Span::styled(
                format!("{change:>+7.0}%"),
                theme::signed(change),
            ));
        }
        if let Some((low, high)) = range {
            spans.push(dim(format!("  {low:.2}-{high:.2} {note}")));
        }
        Line::from(spans)
    };
    let missing = |name: &str, reason: &str| {
        Line::from(vec![label(format!("{name:<13}")), dim(reason.to_string())])
    };
    let mut lines = vec![
        match &forecast.target {
            Ok(target) => row(
                "ANALYSTS",
                target.average,
                Some((target.low, target.high)),
                "lowest-highest",
            ),
            Err(reason) => missing("ANALYSTS", &format!("No price target: {reason}")),
        },
        match &forecast.estimate {
            Some(estimate) => row(
                "FUNDAMENTALS",
                estimate.price,
                estimate.range,
                "about 8 in 10",
            ),
            None => missing("FUNDAMENTALS", "Not enough earnings or sales estimates"),
        },
    ];
    if let Some(combined) = forecast.combined() {
        lines.push(row("AVERAGE", combined, None, ""));
    }
    if let Some(ratings) = forecast.ratings {
        lines.push(Line::from(vec![
            label(format!("{:<13}", "RATINGS")),
            Span::styled(format!("{} buy", ratings.buy), theme::fg(UP)),
            value(format!("  {} hold  ", ratings.hold)),
            Span::styled(format!("{} sell", ratings.sell), theme::fg(DOWN)),
        ]));
    }
    let mut add = |text: &str, color| {
        lines.extend(
            wrap(text, width)
                .into_iter()
                .map(|line| Line::styled(line, theme::fg(color))),
        );
    };
    if let Some(estimate) = &forecast.estimate {
        add(&format!("Fundamentals: {}.", estimate.why), VALUE);
        add(
            "A rough guide: in past tests it was typically 15% off after a year.",
            DIM,
        );
    }
    lines
}

fn render_summary_tab(frame: &mut Frame, app: &App, area: Rect) {
    // The two worker outputs sit beside the summary when there is room.
    let summary_area = if area.width >= 110 {
        let [summary, workers] =
            Layout::horizontal([Constraint::Percentage(54), Constraint::Percentage(46)])
                .spacing(1)
                .areas(area);
        let sections =
            Layout::vertical(vec![Constraint::Fill(1); app.mlx_sections.len()]).split(workers);
        for (section, section_area) in app.mlx_sections.iter().zip(sections.iter()) {
            let title = section.title.to_uppercase();
            let body = panel(frame, *section_area, &title, Line::default());
            let lines = match &section.content {
                Some(content) => prose_lines(content, body.width.into()),
                None if app.analysis_loading => vec![Line::from(dim("Working..."))],
                None => vec![Line::from(dim("No output yet."))],
            };
            frame.render_widget(Paragraph::new(lines), body);
        }
        summary
    } else {
        area
    };

    let width = usize::from(summary_area.width.saturating_sub(2));
    let mut lines = Vec::new();
    let mut summary_area = summary_area;
    if let Some(forecast) = &app.forecast {
        let now = app
            .quote
            .as_ref()
            .and_then(|meta| meta.regular_market_price);
        let found = forecast_lines(forecast, now, width);
        let height = found.len() as u16 + 1;
        const TITLE: &str = "PRICE FORECAST  12 MONTHS";
        if summary_area.height >= height + 12 {
            let [top, rest] = rows(
                summary_area,
                [Constraint::Length(height), Constraint::Min(0)],
            );
            let right = now.map_or_else(Line::default, |now| {
                Line::from(vec![label("NOW "), value(format!("{now:.2} "))])
            });
            let body = panel(frame, top, TITLE, right);
            frame.render_widget(Paragraph::new(found), body);
            summary_area = rest;
        } else {
            // Too little room for a panel, so it scrolls with the summary.
            lines.push(Line::from(label(TITLE)));
            lines.extend(found);
            lines.push(Line::default());
        }
    }
    if app.summary.status != SummaryStatus::Ready {
        let color = match app.summary.status {
            SummaryStatus::Failed(_) => DOWN,
            SummaryStatus::Idle => DIM,
            _ => YELLOW,
        };
        let status = match app.summary.status {
            SummaryStatus::Idle => "Load a ticker to generate a summary.".to_string(),
            _ => format!("Summary {}", summary_status_text(app)),
        };
        lines.extend(
            wrap(&status, width)
                .into_iter()
                .map(|line| Line::styled(line, theme::fg(color))),
        );
        lines.push(Line::default());
    }
    lines.extend(prose_lines(&app.summary.content, width));

    let height = summary_area.height.saturating_sub(1);
    let (scroll, hint) = scroll_position(app, app.summary.scroll, lines.len(), height);
    let title = format!("{} AI SUMMARY", app.active_ticker.as_deref().unwrap_or("-"));
    let body = panel(frame, summary_area, &title, Line::from(dim(hint)));
    frame.render_widget(Paragraph::new(lines).scroll((scroll, 0)), body);
}

fn render_command_line(frame: &mut Frame, app: &App, area: Rect) {
    let mut spans = vec![
        Span::styled(
            format!(" {} ", app.active_ticker.as_deref().unwrap_or("ROMINALS")),
            theme::block(AMBER),
        ),
        label(" > "),
        Span::styled(app.input.clone(), theme::bold(YELLOW)),
        Span::styled(
            if app.input_cursor_visible { "█" } else { " " },
            theme::fg(YELLOW),
        ),
    ];
    if app.input.is_empty() {
        spans.push(dim(" Type a ticker"));
    }
    let clock = Local::now().format("%d %b %Y  %H:%M:%S ").to_string();
    let [command, time] = Layout::horizontal([
        Constraint::Min(30),
        Constraint::Length(clock.chars().count() as u16),
    ])
    .areas(area);
    frame.render_widget(Paragraph::new(Line::from(spans)), command);
    frame.render_widget(
        Paragraph::new(label(clock.to_uppercase())).alignment(Alignment::Right),
        time,
    );
}

fn render_menu_bar(frame: &mut Frame, app: &App, area: Rect) {
    let summary_title = match app.summary.status {
        SummaryStatus::Idle => " AI SUMMARY ",
        SummaryStatus::Waiting | SummaryStatus::Condensing { .. } => " AI SUMMARY (WORKING) ",
        SummaryStatus::Ready => " AI SUMMARY (READY) ",
        SummaryStatus::Failed(_) => " AI SUMMARY (FAILED) ",
    };
    let tab = |title: &'static str, tab: MainTab| {
        let style = if app.active_tab == tab {
            theme::block(VALUE)
        } else {
            theme::bold(VALUE)
        };
        Span::styled(title, style)
    };
    let mut line = Line::from(vec![
        Span::raw(" "),
        tab(" MARKET ", MainTab::Market),
        Span::raw(" "),
        tab(" WATCHLIST ", MainTab::Watchlist),
        Span::raw(" "),
        tab(technical::tab_title(app), MainTab::Technical),
        Span::raw(" "),
        tab(" ANALYSTS ", MainTab::Analysts),
        Span::raw(" "),
        tab(" RADAR ", MainTab::Radar),
        Span::raw(" "),
        tab(summary_title, MainTab::Summary),
    ]);
    if let Some(ticker) = app.unseen_moves.last()
        && let Some(stock_move) = app.watch_moves.get(ticker)
    {
        let color = if stock_move.change_pct < 0.0 {
            YELLOW
        } else {
            UP
        };
        let more = match app.unseen_moves.len() {
            1 => String::new(),
            count => format!("  +{} MORE", count - 1),
        };
        line.spans.push(Span::raw("  "));
        line.spans.push(Span::styled(
            format!(" CTRL+L  {ticker} {:+.1}%{more} ", stock_move.change_pct),
            theme::block(color),
        ));
    }
    if let Some(setup) = app.entry_setup {
        let format = if app.yahoo_range == CandleRange::Day {
            "%H:%M"
        } else {
            "%d %b"
        };
        let now = Local::now();
        let time = Local
            .timestamp_opt(setup.timestamp, 0)
            .single()
            .map_or_else(String::new, |time| time.format(format).to_string());
        // Swaps colour every second, to stand out from the other buttons.
        let color = if now.timestamp() % 2 == 0 { UP } else { YELLOW };
        line.spans.push(Span::raw("  "));
        line.spans.push(Span::styled(
            format!(" ▲ TA ENTRY SETUP  {:.2} at {time} ", setup.price),
            theme::block(color),
        ));
    }
    if app.new_movers > 0 {
        let stories = if app.new_movers == 1 {
            "STORY"
        } else {
            "STORIES"
        };
        line.spans.push(Span::raw("  "));
        line.spans.push(Span::styled(
            format!(" CTRL+N  {} NEW {stories} ", app.new_movers),
            theme::block(UP),
        ));
    }
    frame.render_widget(
        Paragraph::new(line).style(Style::default().bg(theme::MENU_BAR)),
        area,
    );
}

fn status_line(app: &App) -> Line<'static> {
    if app.analysis_loading {
        return Line::styled(
            format!(" LOADING  AI summary: {}", summary_status_text(app)),
            theme::fg(YELLOW),
        );
    }
    if let Some(error) = &app.error {
        return Line::styled(format!(" ERROR  {error}"), theme::fg(DOWN));
    }
    if let Some(status) = app
        .finnhub_status
        .as_ref()
        .filter(|status| status.contains("unavailable"))
    {
        return Line::styled(format!(" {status}"), theme::fg(YELLOW));
    }

    let finnhub_ready = app
        .finnhub_datasets
        .iter()
        .skip(1)
        .any(|dataset| dataset.content.is_some() && !dataset.is_error);
    let mut spans = Vec::new();
    for (name, ready) in [("YAHOO", app.quote.is_some()), ("FINNHUB", finnhub_ready)] {
        spans.push(label(format!(" {name} ")));
        spans.push(if ready {
            Span::styled("ready ", theme::fg(UP))
        } else {
            dim("waiting ")
        });
    }
    spans.push(label(" AI SUMMARY "));
    spans.push(match app.summary.status {
        SummaryStatus::Ready => Span::styled("ready", theme::fg(UP)),
        SummaryStatus::Failed(_) => Span::styled(summary_status_text(app), theme::fg(DOWN)),
        _ => dim(summary_status_text(app)),
    });
    if let Some(left) = app.fmp_calls_left {
        spans.push(label("  FMP "));
        let color = if left > 50 { UP } else { YELLOW };
        spans.push(Span::styled(
            format!("{left}/{DAILY_CALLS} calls left"),
            theme::fg(color),
        ));
    }
    if let Some(left) = app.ninjas_calls_left {
        spans.push(label("  NINJAS "));
        let color = if left > 20 { UP } else { YELLOW };
        spans.push(Span::styled(
            format!("{left}/{} calls left", ninjas::DAILY_CALLS),
            theme::fg(color),
        ));
    }
    spans.push(label("  ALERTS "));
    spans.push(match &app.alerts {
        Some(Ok(status)) => Span::styled(status.clone(), theme::fg(UP)),
        Some(Err(problem)) => Span::styled(format!("waiting: {problem}"), theme::fg(YELLOW)),
        None => dim("off"),
    });
    Line::from(spans)
}

fn key_line() -> Line<'static> {
    let mut spans = vec![Span::styled(" ENTER ", theme::block(UP)), value(" Go  ")];
    for (key, action) in [
        ("CTRL+T", "Market / AI"),
        ("CTRL+S", "Technical"),
        ("CTRL+B", "Analysts"),
        ("CTRL+G", "Radar"),
        ("CTRL+L", "Watchlist"),
        ("CTRL+R", "Refresh"),
        ("CTRL+D W M Y A", "Range"),
        ("CTRL+E", "Lines"),
        ("TAB", "Data"),
        ("↑ ↓", "Scroll"),
    ] {
        spans.push(Span::styled(format!(" {key} "), theme::block(YELLOW)));
        spans.push(value(format!(" {action}  ")));
    }
    spans.push(Span::styled(" ESC ", theme::block(DOWN)));
    spans.push(value(" Quit"));
    Line::from(spans)
}

pub(super) fn draw_ui(frame: &mut Frame, app: &App) {
    frame.render_widget(
        Block::default().style(theme::fg(VALUE).bg(theme::BACKGROUND)),
        frame.area(),
    );
    let [command, menu, quote, body, status, keys] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(2),
        Constraint::Min(10),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(frame.area());

    render_command_line(frame, app, command);
    render_menu_bar(frame, app, menu);
    render_quote_strip(frame, app, quote);
    match app.active_tab {
        MainTab::Market => render_market_view(frame, app, body),
        MainTab::Watchlist => watchlist::render_tab(frame, app, body),
        MainTab::Technical => technical::render_tab(frame, app, body),
        MainTab::Analysts => analysts_tab::render_tab(frame, app, body),
        MainTab::Radar => radar::render_tab(frame, app, body),
        MainTab::Summary => render_summary_tab(frame, app, body),
    }
    frame.render_widget(Paragraph::new(status_line(app)), status);
    frame.render_widget(Paragraph::new(key_line()), keys);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen_at(app: &App, width: u16, height: u16) -> String {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| draw_ui(frame, app)).unwrap();
        terminal.backend().to_string()
    }

    #[test]
    fn summary_tab_shows_the_summary_and_market_tab_flags_it_ready() {
        let mut app = App::default();
        app.active_ticker = Some("AAPL".to_string());
        app.summary.content = "BOTTOM LINE: steady".to_string();
        app.summary.status = SummaryStatus::Ready;
        app.mlx_sections[0].content = Some("macro view".to_string());

        let market = screen_at(&app, 160, 40);
        assert!(market.contains("AI SUMMARY (READY)"));
        assert!(market.contains("COMPANY DATA"));
        assert!(!market.contains("steady"));

        app.toggle_tab();
        let summary = screen_at(&app, 160, 40);
        assert!(summary.contains("AAPL AI SUMMARY"));
        assert!(summary.contains("steady") && summary.contains("macro view"));
        assert!(!summary.contains("COMPANY DATA"));
        assert!(!screen_at(&app, 90, 30).contains("macro view"));
    }

    #[test]
    fn the_summary_tab_has_the_price_forecast() {
        let mut app = App {
            active_tab: MainTab::Summary,
            quote: Some(Meta {
                regular_market_price: Some(100.0),
                ..sample_meta()
            }),
            forecast: Some(crate::forecast::tests::sample()),
            ..App::default()
        };
        app.summary.content = "BOTTOM LINE: steady".to_string();
        for (width, height) in [(160, 45), (90, 18)] {
            let screen = screen_at(&app, width, height);
            assert!(screen.contains("PRICE FORECAST  12 MONTHS"), "{screen}");
            assert!(screen.contains("130.00    +30%  90.00-160.00 lowest-highest"));
            assert!(screen.contains("30 buy  8 hold  2 sell"));
        }
        let screen = screen_at(&app, 160, 45);
        assert!(screen.contains("AVERAGE") && screen.contains("steady"));

        app.forecast.as_mut().unwrap().target = Err("not in the free FMP plan".to_string());
        let screen = screen_at(&app, 160, 45);
        assert!(screen.contains("No price target: not in the free FMP plan"));
        assert!(!screen.contains("AVERAGE"));
    }

    #[test]
    fn fmp_calls_left_are_shown_with_a_key() {
        let mut app = App::default();
        assert!(!screen_at(&app, 160, 40).contains("calls left"));
        app.fmp_calls_left = Some(236);
        assert!(screen_at(&app, 160, 40).contains("FMP 236/250 calls left"));
    }

    #[test]
    fn every_dataset_is_listed_and_the_chart_shows_prices() {
        let mut app = App::default();
        app.active_ticker = Some("AAPL".to_string());
        app.quote = Some(sample_meta());
        app.yahoo_candles = flat_candles(&[100.0, 110.0, 104.0]);

        let market = screen_at(&app, 140, 40);
        for dataset in &app.finnhub_datasets {
            assert!(market.contains(short_title(&dataset.title)));
        }
        assert!(market.contains("AAPL PRICE  DAILY  1 MIN CANDLES") && market.contains("99.50"));
    }

    #[test]
    fn the_outlook_has_its_own_line_and_goes_with_the_indicators() {
        let mut app = App::default();
        app.active_ticker = Some("AAPL".to_string());
        app.quote = Some(sample_meta());
        app.yahoo_candles = flat_candles(&[100.0; 60]);
        app.outlook = Some(Outlook {
            usual_move: 1.8,
            regime: Some(crate::quant::Regime {
                volatile: 0.08,
                switch: 0.02,
            }),
            range: (181.0, 205.5),
            odds: Some(crate::quant::Odds {
                verdict: Verdict::Good,
                up: 0.53,
                usual: 0.52,
                clear: false,
            }),
        });
        let wide = screen_at(&app, 240, 50);
        assert!(wide.contains("DAILY ±1.8% usual  CALM 92% sure  5D 181.00-205.50 9 in 10"));
        assert!(wide.contains("AFTER GOOD up 53% (any day 52%, no edge)"));
        app.overlay = Overlay::Off;
        assert!(!screen_at(&app, 240, 50).contains("CALM"));
    }

    #[test]
    fn indicators_follow_the_chosen_overlay() {
        let mut app = App::default();
        app.active_ticker = Some("AAPL".to_string());
        app.quote = Some(sample_meta());
        let closes: Vec<f64> = (0..60).map(|index| 100.0 + f64::from(index)).collect();
        app.yahoo_candles = flat_candles(&closes);
        // A flat last candle would be merged into the one before it.
        app.yahoo_candles[59].low -= 1.0;

        let averages = screen_at(&app, 240, 50);
        assert!(averages.contains("EMA9 155.00") && averages.contains("EMA21 149.00"));
        assert!(averages.contains("RSI 100 overbought") && averages.contains("MACD +7.00"));
        assert!(averages.contains('•'));

        app.overlay = app.overlay.next();
        let bands = screen_at(&app, 240, 50);
        assert!(bands.contains("BB HIGH") && !bands.contains("EMA9"));

        app.overlay = app.overlay.next();
        assert!(screen_at(&app, 240, 50).contains("KALMAN"));

        app.overlay = app.overlay.next();
        let off = screen_at(&app, 240, 50);
        assert!(!off.contains("RSI") && !off.contains('•'));

        // Too little history for any of them.
        app.overlay = Overlay::Averages;
        app.yahoo_candles.truncate(5);
        let early = screen_at(&app, 240, 50);
        assert!(early.contains("RSI -") && early.contains("Not enough candles"));

        // Two one-minute candles for each two-minute one, the last unfinished.
        let closes = indicators::dip_and_recovery();
        let minutes: Vec<f64> = closes.iter().flat_map(|close| [*close; 2]).collect();
        app.yahoo_candles = flat_candles(&minutes[..142]);
        let good = screen_at(&app, 240, 50);
        assert!(good.contains("TA  GOOD  trend up, momentum up  (2 min candles)"));
    }

    #[test]
    fn an_entry_setup_shows_on_both_tabs_and_rings_once() {
        let mut app = App::default();
        app.active_ticker = Some("AAPL".to_string());
        let closes = indicators::dip_and_recovery();
        // Two one-minute candles for each two-minute one.
        let minutes: Vec<f64> = closes.iter().flat_map(|close| [*close; 2]).collect();
        let all = flat_candles(&minutes);
        let mut rings = 0;
        let mut shown = false;
        for count in 100..=all.len() {
            app.yahoo_candles = all[..count].to_vec();
            let now = all[count - 1].timestamp;
            for _ in 0..3 {
                rings += usize::from(app.update_entry_setup(now));
            }
            for _ in 0..2 {
                let badge = screen_at(&app, 160, 40).contains("TA ENTRY SETUP");
                assert_eq!(badge, app.entry_setup.is_some());
                shown |= badge;
                app.toggle_tab();
            }
        }
        assert!(shown && rings == 1);

        // The same prices after the market has closed.
        assert!(!app.update_entry_setup(all[all.len() - 1].timestamp + 3_600));
        assert!(app.entry_setup.is_none());
    }

    #[test]
    fn draws_at_any_size_without_panicking() {
        let mut app = App::default();
        app.quote = Some(sample_meta());
        app.yahoo_candles = flat_candles(&[100.0, 110.0]);
        for _ in 0..2 {
            for (width, height) in [(1, 1), (12, 5), (40, 12), (80, 24), (240, 70)] {
                screen_at(&app, width, height);
            }
            app.toggle_tab();
        }
    }

    #[test]
    fn change_is_labelled_when_it_covers_more_than_a_day() {
        let headline = |range| quote_strip_columns(&sample_meta(), range)[0][0].to_string();
        assert!(!headline(CandleRange::Day).contains("DAILY"));
        assert!(headline(CandleRange::Month).contains("MONTHLY"));
    }

    #[test]
    fn scroll_position_stops_at_the_last_line() {
        let app = App::default();
        let at_end = scroll_position(&app, 99, 30, 10);
        assert_eq!(at_end, (20, "30/30 ↑↓ ".to_string()));
        assert_eq!(scroll_position(&app, 5, 8, 10), (0, String::new()));
    }

    #[test]
    fn new_stories_go_on_top_with_a_button_until_opened() {
        use crate::api::google_news::{Impact, Story};
        let story = |headline: &str| Story {
            topic: "EXPORT CURBS".to_string(),
            datetime: 1_797_981_189,
            headline: headline.to_string(),
            source: "Reuters".to_string(),
            url: String::new(),
            impact: Impact::Down,
            reason: String::new(),
        };
        let mut app = App::default();
        app.add_market_mover(&story("Older story"), false);
        assert!(!screen_at(&app, 160, 50).contains("CTRL+N"));

        app.add_market_mover(&story("Fresh story"), true);
        app.add_market_mover(&story("Fresh story"), true);
        app.active_tab = MainTab::Summary;
        assert!(screen_at(&app, 160, 50).contains("CTRL+N  1 NEW STORY"));

        app.open_new_movers();
        let screen = screen_at(&app, 160, 50);
        assert!(!screen.contains("CTRL+N") && screen.matches(" NEW ").count() == 1);
        assert!(screen.find("Fresh story") < screen.find("Older story"));

        app.add_market_mover(&story("Third story"), true);
        assert_eq!(app.new_movers, 1);
        let rows = app.finnhub_datasets[0].content.clone().unwrap();
        assert_eq!(rows.matches("\"new\":true").count(), 1);
    }

    #[test]
    fn scrolling_back_up_works_after_pressing_down_past_the_end() {
        for tab in [MainTab::Market, MainTab::Summary] {
            let mut app = App {
                active_tab: tab,
                ..App::default()
            };
            let long = "word ".repeat(3_000);
            app.finnhub_datasets[0].is_error = true;
            app.finnhub_datasets[0].content = Some(long.clone());
            app.summary.content = long;
            screen_at(&app, 160, 50);
            for _ in 0..500 {
                app.scroll_by(1);
            }
            let end = screen_at(&app, 160, 50);
            app.scroll_by(-1);
            assert_ne!(screen_at(&app, 160, 50), end);

            // A list that fits on screen has nowhere to go.
            app.finnhub_datasets[0].content = Some("short".to_string());
            app.summary.content = "short".to_string();
            screen_at(&app, 160, 50);
            app.scroll_by(5);
            assert_eq!(app.active_scroll_mut().copied(), Some(0));
        }
    }

    fn flat_candles(closes: &[f64]) -> Vec<Candle> {
        closes
            .iter()
            .enumerate()
            .map(|(index, close)| Candle {
                timestamp: 1_700_000_000 + index as i64 * 60,
                open: *close,
                high: *close,
                low: *close,
                close: *close,
            })
            .collect()
    }

    fn sample_meta() -> Meta {
        Meta {
            symbol: "AAPL".to_string(),
            long_name: Some("Apple Inc.".to_string()),
            short_name: Some("Apple".to_string()),
            regular_market_price: Some(100.0),
            chart_previous_close: Some(95.0),
            ..Default::default()
        }
    }

    #[test]
    fn money_formats_option_values() {
        assert_eq!(money(Some(123.456)), "123.46");
        assert_eq!(money(None), "n/a");
    }

    #[test]
    fn change_text_formats_change_and_percent() {
        assert_eq!(change_text(&sample_meta()), "+5.00 (+5.26%)");
    }

    #[test]
    fn change_text_hides_change_when_previous_close_is_zero() {
        let mut meta = sample_meta();
        meta.chart_previous_close = Some(0.0);
        assert_eq!(change_text(&meta), "n/a");
    }

    #[test]
    fn display_name_prefers_long_name_then_short_name_then_symbol() {
        let meta = sample_meta();
        assert_eq!(display_name(&meta), "Apple Inc.");

        let mut no_long = sample_meta();
        no_long.long_name = None;
        assert_eq!(display_name(&no_long), "Apple");

        let mut symbol_only = sample_meta();
        symbol_only.long_name = None;
        symbol_only.short_name = None;
        assert_eq!(display_name(&symbol_only), "AAPL");
    }

    #[test]
    fn live_price_points_anchor_latest_as_now() {
        let points = vec![
            YahooLivePoint {
                timestamp_ms: 10_000,
                price: 99.5,
            },
            YahooLivePoint {
                timestamp_ms: 12_000,
                price: 100.0,
            },
            YahooLivePoint {
                timestamp_ms: 15_000,
                price: 100.2,
            },
        ];

        let live = live_price_points(&points);
        assert_eq!(live.len(), 3);
        assert_eq!(live.last().unwrap().0, 0.0);
        assert!(live.first().unwrap().0 <= -5.0);
    }

    #[test]
    fn padded_bounds_adds_padding_for_flat_series() {
        let bounds = padded_bounds(&[100.0, 100.0, 100.0]).unwrap();
        assert!(bounds.0 < 100.0);
        assert!(bounds.1 > 100.0);
    }

    #[test]
    fn range_marker_places_price_and_handles_unusable_ranges() {
        let last = RANGE_BAR_CELLS - 1;
        assert_eq!(range_marker(Some(10.0), Some(20.0), Some(10.0)), Some(0));
        assert_eq!(range_marker(Some(10.0), Some(20.0), Some(20.0)), Some(last));
        assert_eq!(range_marker(Some(10.0), Some(20.0), Some(99.0)), Some(last));
        assert_eq!(range_marker(Some(10.0), Some(10.0), Some(10.0)), None);
        assert_eq!(range_marker(None, Some(20.0), Some(15.0)), None);
    }

    #[test]
    fn compact_count_scales_units() {
        assert_eq!(compact_count(Some(950)), "950");
        assert_eq!(compact_count(Some(48_210_334)), "48.2M");
        assert_eq!(compact_count(None), "n/a");
    }

    #[test]
    fn quote_strip_drops_columns_when_narrow() {
        let mut app = App::default();
        app.active_ticker = Some("AAPL".to_string());
        app.quote = Some(sample_meta());
        let strip = |width: u16| {
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, 4)).unwrap();
            terminal
                .draw(|frame| render_quote_strip(frame, &app, frame.area()))
                .unwrap();
            terminal.backend().to_string()
        };

        let wide = strip(160);
        assert!(wide.contains("AAPL  100.00  ▲ +5.00 (+5.26%)"));
        assert!(wide.contains("52 WK") && wide.contains("PREV CLOSE"));

        let medium = strip(80);
        assert!(medium.contains("52 WK") && !medium.contains("PREV CLOSE"));

        let narrow = strip(40);
        assert!(narrow.contains("+5.00 (+5.26%)") && !narrow.contains("52 WK"));
    }
}
