//! The Technical tab: the swing setup, trend, momentum and levels, the local
//! model's summary of them, and a chart of the last 60 days.

use super::candles;
use super::datasets::{prose_lines, wrap};
use super::evidence_tab;
use super::indicators::Curve;
use super::state::App;
use super::theme::{self, AMBER, CYAN, DIM, DOWN, MAGENTA, UP, VALUE, YELLOW};
use super::view::{
    dim, flow, label, momentum_groups, outlook_groups, padded_bounds, panel, rows, scroll_position,
    value, verdict,
};
use crate::api::yahoo::CandleRange;
use crate::evalstats::Signal;
use crate::technical::{BENCHMARK, Direction, Facts, Relative, Zone};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Color;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

const WIDE: u16 = 110;
const MAX_LEVELS: usize = 6;
const LABEL_WIDTH: usize = 13;
/// Candles the side panel's RSI and MACD look at. Fixed, so that the values
/// don't change with the size of the window.
const SIDE_CANDLES: usize = 80;

pub(super) fn tab_title(app: &App) -> &'static str {
    match &app.technical {
        Some(Ok(facts)) if facts.setup.is_ok() => " TECHNICAL (SETUP) ",
        Some(Err(_)) => " TECHNICAL (NO DATA) ",
        _ => " TECHNICAL ",
    }
}

fn color(direction: Direction) -> Color {
    match direction {
        Direction::Up => UP,
        Direction::Down => DOWN,
        Direction::Mixed => YELLOW,
    }
}

fn name(text: &str) -> Span<'static> {
    label(format!("{text:<LABEL_WIDTH$}"))
}

/// A label with text that wraps under itself.
fn entry(title: &str, text: &str, color: Color, width: usize) -> Vec<Line<'static>> {
    wrap(text, width.saturating_sub(LABEL_WIDTH))
        .into_iter()
        .enumerate()
        .map(|(index, line)| {
            Line::from(vec![
                name(if index == 0 { title } else { "" }),
                Span::styled(line, theme::fg(color)),
            ])
        })
        .collect()
}

fn setup_lines(facts: &Facts, width: usize) -> Vec<Line<'static>> {
    let setup = match &facts.setup {
        Ok(setup) => setup,
        Err(reason) => {
            let mut lines = vec![Line::from(vec![
                name("SETUP"),
                Span::styled(" NONE ", theme::block(DIM)),
            ])];
            lines.extend(entry("", reason, DIM, width));
            return lines;
        }
    };
    let mut lines = vec![Line::from(vec![
        name("SETUP"),
        Span::styled("LONG", theme::bold(UP)),
        evidence_tab::tag(Signal::WeekLow),
        value(format!(
            "  reclaimed {:.2} on {}",
            setup.level,
            setup.date.format("%d %b")
        )),
    ])];
    for (title, price, note, color) in [
        ("ENTRY", setup.entry, "that day's close", YELLOW),
        ("STOP", setup.stop, "0.5 ATR under the low", DOWN),
        ("TARGET", setup.target, setup.target_name, UP),
    ] {
        lines.push(Line::from(vec![
            name(title),
            Span::styled(format!("{price:>9.2}"), theme::bold(color)),
            dim(format!("  {note}")),
        ]));
    }
    lines.push(Line::from(vec![
        name("REWARD:RISK"),
        value(format!("{:>9.2}", setup.reward)),
        dim(format!("  last close {:.2}", facts.close)),
    ]));
    if let Some(risk) = &facts.risk {
        lines.extend(entry("MAIN RISK", risk, YELLOW, width));
    }
    lines
}

fn relative_line(title: &str, change: Option<Relative>) -> Line<'static> {
    let Some(change) = change else {
        return Line::from(vec![name(title), dim("not available")]);
    };
    Line::from(vec![
        name(title),
        Span::styled(
            format!("{:+.1}%", change.stock),
            theme::signed(change.stock - change.benchmark),
        ),
        dim(format!("  {BENCHMARK} {:+.1}%", change.benchmark)),
    ])
}

fn zone_lines(title: &str, zones: &[Zone]) -> Vec<Line<'static>> {
    if zones.is_empty() {
        return vec![Line::from(vec![name(title), dim("none in the last year")])];
    }
    zones
        .iter()
        .enumerate()
        .map(|(index, zone)| {
            Line::from(vec![
                name(if index == 0 { title } else { "" }),
                value(zone.text()),
            ])
        })
        .collect()
}

/// A mixed chart is the lack of both signals, and was no better than either.
fn bias_signal(bias: Direction) -> Signal {
    match bias {
        Direction::Down => Signal::BiasWeak,
        _ => Signal::BiasStrong,
    }
}

fn fact_lines(facts: &Facts, width: usize) -> Vec<Line<'static>> {
    let price =
        |price: Option<f64>| price.map_or_else(|| dim("n/a"), |price| value(format!("{price:.2}")));
    let mut lines = setup_lines(facts, width);
    lines.push(Line::default());

    lines.push(Line::from(vec![
        name("CHART"),
        Span::styled(
            facts.bias.bias().trim_start_matches("CHART "),
            theme::bold(color(facts.bias)),
        ),
        evidence_tab::tag(bias_signal(facts.bias)),
    ]));
    for reason in &facts.reasons {
        lines.extend(entry("", &format!("- {reason}"), VALUE, width));
    }
    lines.extend(entry("AGAINST IT", &facts.counter, YELLOW, width));
    lines.push(Line::from(vec![name("CHANGES AT"), price(facts.wrong)]));
    lines.push(Line::default());

    let structure = match facts.structure() {
        Direction::Up => "  higher highs and lows",
        Direction::Down => "  lower highs and lows",
        Direction::Mixed => "  mixed swings",
    };
    lines.push(Line::from(vec![
        name("TREND"),
        Span::styled(facts.trend.trend(), theme::bold(color(facts.trend))),
        dim(structure),
    ]));
    let mut averages = vec![name("AVERAGES")];
    for (days, average) in facts.averages {
        averages.push(dim(format!("{days}D ")));
        averages.push(price(average));
        averages.push(Span::raw("  "));
    }
    lines.push(Line::from(averages));
    let mut momentum = vec![name("MOMENTUM"), dim("RSI ")];
    momentum.push(
        facts
            .rsi
            .map_or_else(|| dim("n/a"), |rsi| value(format!("{rsi:.1}"))),
    );
    momentum.push(dim("  MACD "));
    match facts.macd {
        Some(macd) => {
            momentum.push(Span::styled(
                format!("{:+.2}", macd.line),
                theme::signed(macd.line - macd.signal),
            ));
            momentum.push(dim(format!("  signal {:+.2}", macd.signal)));
        }
        None => momentum.push(dim("n/a")),
    }
    lines.push(Line::from(momentum));
    lines.push(Line::from(vec![
        name("ATR / VOLUME"),
        value(format!("{:.2}", facts.atr)),
        dim("  /  "),
        facts
            .volume
            .map_or_else(|| dim("n/a"), |volume| value(format!("{volume:.2}x"))),
        dim(" its 20-day average"),
    ]));
    lines.push(relative_line("1 MONTH", facts.month));
    lines.push(relative_line("3 MONTHS", facts.quarter));
    lines.push(Line::default());

    lines.extend(zone_lines("RESISTANCE", &facts.resistances));
    if let Some(zone) = facts.inside {
        lines.extend(zone_lines("AT PRICE", &[zone]));
    }
    lines.extend(zone_lines("SUPPORT", &facts.supports));
    for (title, range) in [("LAST WEEK", facts.week), ("52 WEEKS", Some(facts.year))] {
        lines.push(Line::from(vec![
            name(title),
            price(range.map(|range| range.0)),
            dim(" to "),
            price(range.map(|range| range.1)),
        ]));
    }
    lines.push(Line::from(vec![
        name("EARNINGS"),
        value(facts.earnings.clone()),
    ]));
    for note in &facts.notes {
        lines.extend(entry("DATA NOTE", note, YELLOW, width));
    }
    lines
}

fn summary_lines(app: &App, width: usize) -> Vec<Line<'static>> {
    let mut lines = vec![Line::from(label("IN WORDS, BY THE LOCAL MODEL"))];
    let mut add = |text: &str, color| {
        lines.extend(
            wrap(text, width)
                .into_iter()
                .map(|line| Line::styled(line, theme::fg(color))),
        );
    };
    match &app.technical_summary {
        None => add("Working...", YELLOW),
        Some(Err(err)) => add(&format!("The model gave no summary: {err}"), DOWN),
        Some(Ok(summary)) => {
            if !summary.unknown.is_empty() {
                add(
                    &format!(
                        "UNVERIFIED: these numbers are not in the facts: {}",
                        summary.unknown.join(", ")
                    ),
                    DOWN,
                );
            }
            lines.extend(prose_lines(&summary.text, width));
        }
    }
    lines
}

/// The most useful price levels, at most six, with those of a setup first.
fn levels(facts: &Facts) -> Vec<(&'static str, f64, Color)> {
    let mut found = Vec::new();
    if let Ok(setup) = &facts.setup {
        found.extend([
            ("ENTRY", setup.entry, YELLOW),
            ("STOP", setup.stop, DOWN),
            ("TARGET", setup.target, UP),
            ("RECLAIMED", setup.level, AMBER),
        ]);
    }
    let resistances = facts.resistances.iter().map(|zone| zone.low);
    let supports = facts.supports.iter().map(|zone| zone.high);
    found.extend(
        resistances
            .take(1)
            .map(|price| ("RESISTANCE", price, MAGENTA)),
    );
    found.extend(supports.take(1).map(|price| ("SUPPORT", price, CYAN)));
    if let Some((low, high)) = facts.week {
        found.push(("WEEK HIGH", high, AMBER));
        found.push(("WEEK LOW", low, AMBER));
    }
    // One line is enough when two levels are the same price.
    let mut shown: Vec<(&'static str, f64, Color)> = Vec::new();
    for level in found {
        if shown.iter().all(|other| (other.1 - level.1).abs() >= 0.005) {
            shown.push(level);
        }
    }
    shown.truncate(MAX_LEVELS);
    shown
}

fn render_chart(frame: &mut Frame, facts: &Facts, area: Rect) {
    let fitting = candles::capacity(&facts.candles, area.width.saturating_sub(2));
    let shown = &facts.candles[facts.candles.len().saturating_sub(fitting)..];
    let title = format!("{} DAILY  LAST {} DAYS", facts.ticker, shown.len());
    let right = Line::from(dim(format!("TO {} ", facts.last_bar)));
    let body = panel(frame, area, &title, right);
    let prices = shown.iter().flat_map(|candle| [candle.low, candle.high]);
    let (low, high) = prices.fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), price| {
        (low.min(price), high.max(price))
    });

    // Levels far from the candles would squash them; a setup's always count.
    let room = (high - low) * 0.25;
    let setup_levels = if facts.setup.is_ok() { 4 } else { 0 };
    let levels: Vec<_> = levels(facts)
        .into_iter()
        .enumerate()
        .filter(|(index, level)| {
            *index < setup_levels || (low - room..=high + room).contains(&level.1)
        })
        .map(|(_, level)| level)
        .collect();
    let mut legend = vec![Line::default()];
    for (title, price, color) in &levels {
        let text = format!("• {title} {price:.2}  ");
        let used = legend[legend.len() - 1].width();
        if used > 0 && used + text.chars().count() > usize::from(body.width) {
            legend.push(Line::default());
        }
        let last = legend.len() - 1;
        legend[last]
            .spans
            .push(Span::styled(text, theme::fg(*color)));
    }
    let [top, plot] = rows(
        body,
        [Constraint::Length(legend.len() as u16), Constraint::Min(0)],
    );
    frame.render_widget(Paragraph::new(legend), top);

    let curves: Vec<Curve> = levels
        .iter()
        .map(|(title, price, color)| Curve {
            name: title.to_string(),
            color: *color,
            values: vec![Some(*price); shown.len()],
        })
        .collect();
    let mut extremes = vec![low, high];
    extremes.extend(levels.iter().map(|level| level.1));
    if let Some(bounds) = padded_bounds(&extremes) {
        let range = CandleRange::Month;
        let extras = candles::Extras {
            curves: &curves,
            ..candles::Extras::default()
        };
        candles::draw(frame, plot, shown, range, bounds, &extras);
    }
}

/// The levels worth drawing on the price chart.
pub(super) fn chart_levels(app: &App) -> Vec<candles::Level> {
    let Some(Ok(facts)) = &app.technical else {
        return Vec::new();
    };
    levels(facts)
        .into_iter()
        .filter(|(name, ..)| !name.starts_with("WEEK") && *name != "RECLAIMED")
        .map(|(name, price, color)| candles::Level { name, price, color })
        .collect()
}

/// The panel beside the price chart: what the candles on it say, then the
/// daily picture. The most useful lines come first, as short windows cut the
/// end off.
pub(super) fn render_side(frame: &mut Frame, app: &App, area: Rect) {
    let title = match &app.technical {
        Some(Ok(facts)) if facts.setup.is_ok() => "TECHNICALS  SETUP FOUND",
        _ => "TECHNICALS",
    };
    let body = panel(frame, area, title, Line::from(dim("CTRL+S MORE ")));
    let lines = side_lines(app, body.width.into());
    frame.render_widget(Paragraph::new(lines), body);
}

fn side_lines(app: &App, width: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if app.yahoo_candles.is_empty() {
        lines.push(Line::from(dim("Load a ticker to analyze it.")));
        return lines;
    }
    match verdict(app) {
        Some((verdict, reasons, size)) => {
            let mut spans = vec![name("RIGHT NOW")];
            spans.extend(verdict);
            spans.push(dim(format!("  {size}")));
            lines.push(Line::from(spans));
            lines.extend(entry("", &reasons, VALUE, width));
        }
        None => lines.push(Line::from(vec![
            name("RIGHT NOW"),
            dim("too few candles yet"),
        ])),
    }
    let (shown, _) = candles::group(&app.yahoo_candles, app.yahoo_range, SIDE_CANDLES);
    lines.extend(flow(momentum_groups(&shown), width, 2));
    lines.push(Line::default());

    let facts = match &app.technical {
        Some(Ok(facts)) => facts,
        Some(Err(err)) => {
            lines.extend(entry("DAILY", &format!("No analysis. {err}."), DOWN, width));
            return lines;
        }
        None => {
            lines.extend(entry("DAILY", "Working...", YELLOW, width));
            return lines;
        }
    };
    let trend = facts.trend;
    lines.push(Line::from(vec![
        name("DAILY CHART"),
        Span::styled(
            facts.bias.bias().trim_start_matches("CHART "),
            theme::bold(color(facts.bias)),
        ),
        evidence_tab::tag(bias_signal(facts.bias)),
    ]));
    for reason in &facts.reasons {
        lines.extend(entry("", &format!("- {reason}"), VALUE, width));
    }
    lines.extend(entry("AGAINST IT", &facts.counter, YELLOW, width));
    lines.push(Line::from(vec![
        name("TREND"),
        Span::styled(trend.trend(), theme::bold(color(trend))),
    ]));
    lines.push(Line::default());
    lines.extend(setup_lines(facts, width));
    lines.push(Line::default());
    lines.extend(zone_lines(
        "RESISTANCE",
        &facts.resistances[..facts.resistances.len().min(1)],
    ));
    if let Some(zone) = facts.inside {
        lines.extend(zone_lines("AT PRICE", &[zone]));
    }
    lines.extend(zone_lines(
        "SUPPORT",
        &facts.supports[..facts.supports.len().min(1)],
    ));
    lines.push(relative_line("1 MONTH", facts.month));
    lines.push(relative_line("3 MONTHS", facts.quarter));
    lines.push(Line::from(vec![
        name("EARNINGS"),
        value(facts.earnings.clone()),
    ]));
    if let Some(outlook) = &app.outlook {
        lines.push(Line::default());
        lines.extend(flow(outlook_groups(outlook), width, 4));
    }
    lines
}

pub(super) fn render_tab(frame: &mut Frame, app: &App, area: Rect) {
    let facts = match &app.technical {
        Some(Ok(facts)) => facts,
        other => {
            let (text, color) = match other {
                Some(Err(err)) => (format!("No analysis. {err}."), DOWN),
                _ if app.active_ticker.is_some() => ("Working...".to_string(), YELLOW),
                _ => ("Load a ticker to analyze it.".to_string(), DIM),
            };
            let body = panel(frame, area, "TECHNICAL ANALYSIS", Line::default());
            app.scroll_max.set(0);
            let lines: Vec<Line> = wrap(&text, body.width.into())
                .into_iter()
                .map(|line| Line::styled(line, theme::fg(color)))
                .collect();
            frame.render_widget(Paragraph::new(lines), body);
            return;
        }
    };
    let text_area = if area.width >= WIDE {
        let [text, chart] =
            Layout::horizontal([Constraint::Percentage(48), Constraint::Percentage(52)])
                .spacing(1)
                .areas(area);
        render_chart(frame, facts, chart);
        text
    } else {
        area
    };
    let width = usize::from(text_area.width.saturating_sub(2));
    let mut lines = fact_lines(facts, width);
    lines.push(Line::default());
    lines.extend(summary_lines(app, width));

    let height = text_area.height.saturating_sub(1);
    let (scroll, hint) = scroll_position(app, app.technical_scroll, lines.len(), height);
    let title = format!("{} TECHNICAL ANALYSIS", facts.ticker);
    let body = panel(frame, text_area, &title, Line::from(dim(hint)));
    frame.render_widget(Paragraph::new(lines).scroll((scroll, 0)), body);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::technical::Summary;
    use crate::technical::tests::sample;
    use crate::tui::state::MainTab;

    fn screen_at(app: &App, width: u16, height: u16) -> String {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| crate::tui::view::draw_ui(frame, app))
            .unwrap();
        terminal.backend().to_string()
    }

    fn app() -> App {
        App {
            active_tab: MainTab::Technical,
            active_ticker: Some("TEST".to_string()),
            technical: Some(Ok(sample())),
            ..App::default()
        }
    }

    #[test]
    fn the_tab_shows_the_setup_its_risk_and_labelled_levels() {
        let app = app();
        let screen = screen_at(&app, 180, 60);
        let setup = sample().setup.unwrap();
        for text in [
            "TECHNICAL (SETUP)".to_string(),
            "reclaimed 99.00 on 23 Dec".to_string(),
            "MAIN RISK".to_string(),
            "• ENTRY 99.50".to_string(),
            format!("• STOP {:.2}", setup.stop),
            "• TARGET 108.00".to_string(),
            "unverified".to_string(),
            "Working...".to_string(),
        ] {
            assert!(screen.contains(&text), "{text} missing from\n{screen}");
        }
        assert!(levels(&sample()).len() <= MAX_LEVELS);
    }

    #[test]
    fn a_summary_with_made_up_numbers_is_marked() {
        let mut app = app();
        let summary = |unknown: &[&str]| {
            Some(Ok(Summary {
                text: "Leaning up.".to_string(),
                unknown: unknown.iter().map(|number| number.to_string()).collect(),
            }))
        };
        app.technical_summary = summary(&[]);
        let screen = screen_at(&app, 180, 60);
        assert!(screen.contains("Leaning up.") && !screen.contains("UNVERIFIED"));
        app.technical_summary = summary(&["123.45"]);
        assert!(screen_at(&app, 180, 60).contains("not in the facts: 123.45"));
        app.technical_summary = Some(Err("offline".to_string()));
        assert!(screen_at(&app, 180, 60).contains("no summary: offline"));
    }

    #[test]
    fn without_a_setup_or_data_it_says_why() {
        let mut app = app();
        if let Some(Ok(facts)) = &mut app.technical {
            facts.setup = Err("nothing was reclaimed".to_string());
        }
        let screen = screen_at(&app, 180, 60);
        assert!(screen.contains(" NONE ") && screen.contains("nothing was reclaimed"));
        assert!(!screen.contains("(SETUP)") && !screen.contains("ENTRY"));
        app.technical = Some(Err("The data is stale".to_string()));
        assert!(screen_at(&app, 180, 60).contains("No analysis. The data is stale."));
        app.technical = None;
        assert!(screen_at(&app, 180, 60).contains("Working..."));
    }

    #[test]
    fn it_draws_at_any_size() {
        let app = app();
        for (width, height) in [(1, 1), (20, 10), (80, 24), (110, 14), (111, 40), (300, 90)] {
            screen_at(&app, width, height);
        }
    }

    /// `cargo test --release live_tab -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs the network"]
    fn live_tab() {
        use crate::api::yahoo::fetch_daily_history;
        use crate::technical::{Earnings, analyze};
        let ticker = std::env::var("ROMINALS_TEST_TICKERS").unwrap_or_else(|_| "AAPL".into());
        let history = fetch_daily_history(&ticker).unwrap();
        let app = App {
            technical: Some(analyze(&ticker, &history, None, Earnings::Unverified)),
            ..app()
        };
        println!("{}", screen_at(&app, 170, 50));
    }
}
