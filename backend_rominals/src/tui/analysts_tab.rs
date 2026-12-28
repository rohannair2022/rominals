//! The Analysts tab: Wall Street ratings with the flagged buys on top, and
//! the saved ratings of the selected stock.

use super::datasets::wrap;
use super::state::App;
use super::theme::{self, AMBER, DIM, DOWN, UP, VALUE, YELLOW};
use super::view::{dim, label, panel, rows, value};
use crate::analysts::{Rating, Side, on_top};
use chrono::{Local, TimeZone, Utc};
use ratatui::Frame;
use ratatui::layout::{Constraint, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

const DETAIL_HEIGHT: u16 = 14;

fn time(at: i64) -> String {
    Local
        .timestamp_opt(at, 0)
        .single()
        .map_or_else(String::new, |time| time.format("%d %b %H:%M").to_string())
}

/// Cut or filled to exactly `width`, with a space after it.
fn cell(text: &str, width: usize) -> String {
    let cut: String = text.chars().take(width).collect();
    format!("{cut:<width$} ")
}

fn color(rating: &Rating) -> Color {
    match rating.side() {
        Some(Side::Buy) => UP,
        Some(Side::Sell) => DOWN,
        Some(Side::Hold) => YELLOW,
        None => DIM,
    }
}

fn prices(rating: &Rating) -> [Span<'static>; 2] {
    let target = rating
        .target
        .map_or_else(|| "-".to_string(), |target| format!("{target:.2}"));
    let upside = rating.upside().map_or_else(
        || dim(format!("{:>7}  ", "-")),
        |upside| Span::styled(format!("{upside:>+6.0}%  "), theme::signed(upside)),
    );
    [value(format!("{target:>9}")), upside]
}

fn row(rating: &Rating, top: bool, width: usize) -> Line<'static> {
    let mark = if top { "► " } else { "  " };
    let mut line = Line::from(vec![
        Span::styled(mark, theme::bold(UP)),
        dim(cell(&time(rating.at), 12)),
        Span::styled(cell(&rating.symbol, 7), theme::bold(YELLOW)),
        value(cell(rating.firm.as_deref().unwrap_or("-"), 22)),
        Span::styled(cell(&rating.what(), 32), theme::fg(color(rating))),
    ]);
    line.spans.extend(prices(rating));
    let room = width.saturating_sub(line.width());
    let (text, color) = if rating.flagged() {
        (rating.reasons.join("; "), VALUE)
    } else {
        (rating.title.clone(), DIM)
    };
    line.spans.push(Span::styled(
        text.chars().take(room).collect::<String>(),
        theme::fg(color),
    ));
    line
}

fn detail_lines(rating: &Rating, all: &[Rating], width: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut add = |text: &str, color| {
        lines.extend(
            wrap(text, width)
                .into_iter()
                .map(|line| Line::styled(line, theme::fg(color))),
        );
    };
    add(&rating.title, VALUE);
    if rating.flagged() {
        add(&format!("Why flagged: {}", rating.reasons.join("; ")), UP);
    }
    if let (Some(target), Some(price)) = (rating.target, rating.price) {
        add(
            &format!("Target {target:.2}, from a price of {price:.2} when it was published"),
            AMBER,
        );
    }
    add(&format!("{}  {}", rating.source, rating.url), DIM);

    let mut saved: Vec<&Rating> = all
        .iter()
        .filter(|other| other.symbol == rating.symbol)
        .collect();
    saved.sort_by_key(|other| -other.at);
    let count = |side| {
        saved
            .iter()
            .filter(|other| other.side() == Some(side))
            .count()
    };
    lines.push(Line::from(vec![
        label("SAVED, LAST 6 MONTHS  "),
        Span::styled(format!("{} buy", count(Side::Buy)), theme::fg(UP)),
        value(format!("  {} hold  ", count(Side::Hold))),
        Span::styled(format!("{} sell", count(Side::Sell)), theme::fg(DOWN)),
    ]));
    lines.extend(saved.into_iter().map(|other| {
        let mut line = Line::from(vec![
            dim(cell(&time(other.at), 12)),
            value(cell(other.firm.as_deref().unwrap_or("-"), 22)),
            Span::styled(cell(&other.what(), 32), theme::fg(color(other))),
        ]);
        line.spans.extend(prices(other));
        line
    }));
    lines
}

/// The stock on screen first, then the newest buys, flagged ones on top.
pub(super) fn render_short(frame: &mut Frame, app: &App, area: Rect) {
    let now = Utc::now().timestamp();
    let body = panel(
        frame,
        area,
        "WALL STREET  BUY RATINGS",
        Line::from(dim("► FLAGGED   CTRL+B MORE ")),
    );
    let width = usize::from(body.width);
    let mut lines = vec![stock_line(app)];
    if let Some(Err(problem)) = &app.analysts_status {
        let problem: String = problem.chars().take(width).collect();
        lines.push(Line::styled(problem, theme::fg(DOWN)));
    }
    // Narrow panels lose the end of the firm and rating first.
    let room = width.saturating_sub(2 + 7 + 7 + 18 + 2);
    let firm = (room * 2 / 5).min(18);
    let what = room.saturating_sub(firm);
    lines.push(Line::from(label(format!(
        "  {}{}{}{}{:>9}{:>7}",
        cell("DATE", 6),
        cell("TICKER", 6),
        cell("FIRM", firm),
        cell("RATING", what),
        "TARGET",
        "UPSIDE"
    ))));
    let day = |at| {
        Local
            .timestamp_opt(at, 0)
            .single()
            .map_or_else(String::new, |time| time.format("%d %b").to_string())
    };
    let buys = app
        .analysts
        .iter()
        .filter(|rating| rating.side() == Some(Side::Buy));
    let before = lines.len();
    lines.extend(
        buys.take(usize::from(body.height).saturating_sub(before))
            .map(|rating| {
                let mark = if on_top(rating, now) { "► " } else { "  " };
                let mut line = Line::from(vec![
                    Span::styled(mark, theme::bold(UP)),
                    dim(cell(&day(rating.at), 6)),
                    Span::styled(cell(&rating.symbol, 6), theme::bold(YELLOW)),
                    value(cell(rating.firm.as_deref().unwrap_or("-"), firm)),
                    Span::styled(cell(&rating.what(), what), theme::fg(UP)),
                ]);
                line.spans.extend(prices(rating));
                line
            }),
    );
    if lines.len() == before {
        lines.push(Line::from(dim(
            "No buys yet. New ratings are fetched once an hour.",
        )));
    }
    frame.render_widget(Paragraph::new(lines), body);
}

/// What analysts say about the stock on screen.
fn stock_line(app: &App) -> Line<'static> {
    let Some(ticker) = &app.active_ticker else {
        return Line::from(dim("Load a ticker to see its price target."));
    };
    let mut line = Line::from(vec![
        Span::styled(format!(" {ticker} "), theme::block(AMBER)),
        Span::raw(" "),
    ]);
    let Some(forecast) = &app.forecast else {
        let text = if app.analysis_loading {
            "Loading the price target..."
        } else {
            "No price target."
        };
        line.spans.push(dim(text));
        return line;
    };
    let now = app
        .quote
        .as_ref()
        .and_then(|meta| meta.regular_market_price)
        .filter(|now| *now > 0.0);
    match &forecast.target {
        Ok(target) => {
            line.spans.push(label("TARGET "));
            line.spans.push(value(format!("{:.2}", target.average)));
            if let Some(now) = now {
                let change = (target.average / now - 1.0) * 100.0;
                let text = format!(" {change:+.0}%");
                line.spans.push(Span::styled(text, theme::signed(change)));
            }
            let range = format!("  {:.2}-{:.2}", target.low, target.high);
            line.spans.push(dim(range));
            if let Some(firms) = target.firms_text() {
                line.spans.push(dim(format!(" ({firms})")));
            }
        }
        Err(_) => line.spans.push(dim("No price target")),
    }
    if let Some(ratings) = forecast.ratings {
        line.spans.extend([
            Span::styled(format!("   {} buy", ratings.buy), theme::fg(UP)),
            value(format!("  {} hold  ", ratings.hold)),
            Span::styled(format!("{} sell", ratings.sell), theme::fg(DOWN)),
        ]);
    }
    line
}

pub(super) fn render_tab(frame: &mut Frame, app: &App, area: Rect) {
    let now = Utc::now().timestamp();
    let flagged = app
        .analysts
        .iter()
        .filter(|rating| on_top(rating, now))
        .count();
    let right = match &app.analysts_status {
        Some(Ok(status)) => Line::from(dim(format!("{status}  ENTER open "))),
        Some(Err(_)) => Line::styled("PROBLEM ", theme::fg(DOWN)),
        None => Line::default(),
    };
    let [list, detail] = rows(
        area,
        [Constraint::Min(4), Constraint::Length(DETAIL_HEIGHT)],
    );
    let title = format!(
        "ANALYST RATINGS  {} SAVED  ► {flagged} BUYS FLAGGED IN 7 DAYS",
        app.analysts.len()
    );
    let mut body = panel(frame, list, &title, right);
    if let Some(Err(problem)) = &app.analysts_status {
        let [line, rest] = rows(body, [Constraint::Length(1), Constraint::Min(0)]);
        frame.render_widget(
            Paragraph::new(Span::styled(problem.clone(), theme::fg(DOWN))),
            line,
        );
        body = rest;
    }
    if app.analysts.is_empty() {
        let text = "No ratings yet. The ten newest are fetched once an hour.";
        frame.render_widget(Paragraph::new(dim(text)), body);
    } else {
        let [head, table] = rows(body, [Constraint::Length(1), Constraint::Min(0)]);
        let heads = format!(
            "  {}{}{}{}{:>9}{:>7}  WHY FLAGGED, OR HEADLINE",
            cell("TIME", 12),
            cell("TICKER", 7),
            cell("FIRM", 22),
            cell("RATING", 32),
            "TARGET",
            "UPSIDE"
        );
        frame.render_widget(Paragraph::new(label(heads)), head);
        // Keeps the selected rating in view.
        let height = usize::from(table.height).max(1);
        let first = (app.analyst_selected + 1).saturating_sub(height);
        let lines: Vec<Line> = app
            .analysts
            .iter()
            .enumerate()
            .skip(first)
            .take(height)
            .map(|(index, rating)| {
                let width = usize::from(table.width);
                let mut line = row(rating, on_top(rating, now), width);
                if index == app.analyst_selected {
                    let pad = width.saturating_sub(line.width());
                    line.spans.push(Span::raw(" ".repeat(pad)));
                    line = line.style(Style::default().bg(theme::PANEL_BAR));
                }
                line
            })
            .collect();
        frame.render_widget(Paragraph::new(lines), table);
    }

    let selected = app.analysts.get(app.analyst_selected);
    let title = selected.map_or("RATING".to_string(), |rating| rating.symbol.clone());
    let body = panel(frame, detail, &title, Line::default());
    if let Some(rating) = selected {
        let lines = detail_lines(rating, &app.analysts, body.width.into());
        frame.render_widget(Paragraph::new(lines), body);
    }
}

#[cfg(test)]
mod tests {
    use super::super::controls::handle_event;
    use super::super::state::MainTab;
    use super::super::view::draw_ui;
    use super::*;
    use crate::analysts::Update;
    use crate::analysts::tests::{arranged, rating};
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use std::cell::RefCell;

    fn screen(app: &App, width: u16, height: u16) -> String {
        let backend = ratatui::backend::TestBackend::new(width, height);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|frame| draw_ui(frame, app)).unwrap();
        terminal.backend().to_string()
    }

    fn update(ratings: Vec<Rating>) -> Update {
        let now = Utc::now().timestamp();
        let mut ratings = arranged(ratings);
        for rating in &mut ratings {
            rating.at = now - 60;
        }
        Update {
            ratings,
            status: Ok("CHECKED 10:00  NEXT 11:00".to_string()),
        }
    }

    fn press(app: &mut App, code: KeyCode, modifiers: KeyModifiers) -> Option<String> {
        let opened = RefCell::new(None);
        let event = Event::Key(KeyEvent::new(code, modifiers));
        assert!(handle_event(app, event, |_, ticker, _| {
            *opened.borrow_mut() = Some(ticker.to_string());
        }));
        opened.into_inner()
    }

    #[test]
    fn the_tab_lists_flagged_buys_first_and_opens_the_selected_stock() {
        let mut app = App::default();
        press(&mut app, KeyCode::Char('b'), KeyModifiers::CONTROL);
        assert!(app.active_tab == MainTab::Analysts);
        assert!(screen(&app, 180, 40).contains("No ratings yet"));

        app.set_analysts(update(vec![
            rating("DULL", "Small Firm", "keep", "Hold"),
            rating("GOOD", "Goldman Sachs", "upgrade", "Buy"),
        ]));
        let text = screen(&app, 180, 40);
        assert!(text.contains("2 SAVED  ► 1 BUYS FLAGGED"), "{text}");
        assert!(text.contains("upgraded to a buy; Goldman Sachs is a large firm"));
        assert!(text.find("GOOD").unwrap() < text.find("DULL").unwrap());
        assert!(text.contains("1 buy  0 hold  0 sell") && text.contains("NEXT 11:00"));

        press(&mut app, KeyCode::Down, KeyModifiers::NONE);
        // A new one on top doesn't move the selection to another stock.
        app.set_analysts(update(vec![
            rating("DULL", "Small Firm", "keep", "Hold"),
            rating("GOOD", "Goldman Sachs", "upgrade", "Buy"),
            rating("NEXT", "Goldman Sachs", "upgrade", "Buy"),
        ]));
        let opened = press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(opened.as_deref(), Some("DULL"));
        assert!(app.active_tab == MainTab::Market);
    }

    #[test]
    fn problems_are_shown_with_the_saved_ratings() {
        let mut app = App {
            active_tab: MainTab::Analysts,
            ..App::default()
        };
        app.set_analysts(Update {
            status: Err("FMP answered HTTP 500. Next try 11:00".to_string()),
            ..update(vec![rating("KEPT", "UBS", "keep", "Buy")])
        });
        let text = screen(&app, 180, 40);
        assert!(text.contains("HTTP 500. Next try 11:00") && text.contains("KEPT"));
        for (width, height) in [(1, 1), (40, 12), (80, 24), (300, 90)] {
            screen(&app, width, height);
        }
    }
}
