//! The watchlist: a full tab, and a short panel on the overview.

use super::datasets::wrap;
use super::state::App;
use super::theme::{self, AMBER, DIM, DOWN, UP, VALUE, YELLOW};
use super::view::{dim, label, panel, rows, value};
use crate::tui::indicators::Verdict;
use crate::watch::StockMove;
use chrono::{Local, TimeZone};
use ratatui::Frame;
use ratatui::layout::{Constraint, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

const HOW_TO_ADD: &str = "Type a ticker and press + to add it. + alone adds the stock on screen.";

fn local_time(timestamp: i64, format: &str) -> String {
    Local
        .timestamp_opt(timestamp, 0)
        .single()
        .map_or_else(String::new, |time| time.format(format).to_string())
}

/// Ticker, price, change and, with `full`, RSI, verdict and the reason.
fn row(app: &App, ticker: &str, width: usize, full: bool) -> Line<'static> {
    let mut spans = vec![Span::styled(format!("{ticker:<9}"), theme::bold(YELLOW))];
    let quote = match app.watch_quotes.get(ticker) {
        None => {
            spans.push(dim("loading..."));
            return Line::from(spans);
        }
        Some(Err(problem)) => {
            let room = width.saturating_sub(9);
            let problem: String = problem.chars().take(room).collect();
            spans.push(Span::styled(problem, theme::fg(DOWN)));
            return Line::from(spans);
        }
        Some(Ok(quote)) => quote,
    };
    spans.push(value(format!("{:>10.2}", quote.price)));
    spans.push(Span::styled(
        format!("{:>+8.2}%", quote.change_pct),
        theme::signed(quote.change_pct),
    ));
    if full {
        let (rsi, color) = match quote.rsi {
            Some(rsi) if rsi >= 70.0 => (format!("{rsi:.0}"), DOWN),
            Some(rsi) if rsi <= 30.0 => (format!("{rsi:.0}"), UP),
            Some(rsi) => (format!("{rsi:.0}"), VALUE),
            None => ("-".to_string(), DIM),
        };
        spans.push(Span::styled(format!("{rsi:>6}"), theme::fg(color)));
        let (verdict, color) = match quote.verdict {
            Some(Verdict::Good) => ("GOOD", UP),
            Some(Verdict::Bad) => ("BAD", DOWN),
            Some(Verdict::Mixed) => ("MIXED", YELLOW),
            None => ("-", DIM),
        };
        spans.push(Span::styled(format!("  {verdict:<7}"), theme::fg(color)));
    }
    let used: usize = spans.iter().map(Span::width).sum();
    let room = width.saturating_sub(used + 2);
    if let Some(stock_move) = app.move_today(ticker)
        && room >= 12
    {
        let reason = match &stock_move.cause {
            Some(cause) if !cause.reason.is_empty() => cause.reason.clone(),
            _ => stock_move.why(),
        };
        let mut reason: String = reason.chars().take(room).collect();
        reason.insert_str(0, "  ");
        spans.push(if stock_move.cause.is_some() {
            value(reason)
        } else {
            dim(reason)
        });
    }
    Line::from(spans)
}

/// The biggest movers first, for the overview.
pub(super) fn render_short(frame: &mut Frame, app: &App, area: Rect) {
    let body = panel(
        frame,
        area,
        "WATCHLIST  BIGGEST MOVES",
        Line::from(dim("CTRL+L ")),
    );
    let size = |ticker: &String| match app.watch_quotes.get(ticker) {
        Some(Ok(quote)) => quote.change_pct.abs(),
        _ => -1.0,
    };
    let mut tickers: Vec<&String> = app.watchlist.iter().collect();
    tickers.sort_by(|left, right| size(right).total_cmp(&size(left)));
    let lines: Vec<Line> = tickers
        .into_iter()
        .take(body.height.into())
        .map(|ticker| row(app, ticker, body.width.into(), false))
        .collect();
    frame.render_widget(Paragraph::new(lines), body);
}

fn move_lines(stock_move: &StockMove, width: usize) -> Vec<Line<'static>> {
    let mut lines = vec![Line::from(vec![
        label(local_time(stock_move.at, "%d %b %H:%M  ")),
        Span::styled(
            format!("{:+.1}%  ", stock_move.change_pct),
            theme::signed(stock_move.change_pct),
        ),
        value(stock_move.triggers.join("; ")),
    ])];
    let mut add = |text: &str, color| {
        lines.extend(
            wrap(text, width)
                .into_iter()
                .map(|line| Line::styled(line, theme::fg(color))),
        );
    };
    if let Some(text) = stock_move.against_usual() {
        add(&text, VALUE);
    }
    match &stock_move.cause {
        Some(cause) => {
            add(&format!("Likely why: {}", cause.reason), YELLOW);
            add(&cause.headline, VALUE);
            let time = local_time(cause.time, "%d %b %H:%M");
            add(&format!("{}  {time}", cause.source), DIM);
            add(&cause.url, DIM);
            if let Some(holdings) = &stock_move.holdings {
                add(&format!("Holdings: {holdings}"), VALUE);
            }
        }
        None => add(&stock_move.why(), DIM),
    }
    if let Some(problem) = &stock_move.problem {
        add(problem, DOWN);
    }
    if let Some(market) = &stock_move.market {
        add(&format!("Market: {market}"), AMBER);
    }
    lines
}

pub(super) fn render_tab(frame: &mut Frame, app: &App, area: Rect) {
    let [list, detail] = rows(area, [Constraint::Min(4), Constraint::Length(10)]);
    let body = panel(
        frame,
        list,
        &format!("WATCHLIST  {} STOCKS", app.watchlist.len()),
        Line::from(dim("ENTER open   + add   DEL remove ")),
    );
    if app.watchlist.is_empty() {
        let lines: Vec<Line> = wrap(HOW_TO_ADD, body.width.into())
            .into_iter()
            .map(|line| Line::from(dim(line)))
            .collect();
        frame.render_widget(Paragraph::new(lines), body);
    } else {
        let [head, table] = rows(body, [Constraint::Length(1), Constraint::Min(0)]);
        let heads = format!(
            "{:<9}{:>10}{:>9}{:>6}  {:<7}  LIKELY WHY IT MOVED",
            "TICKER", "PRICE", "TODAY", "RSI", "TA"
        );
        frame.render_widget(Paragraph::new(label(heads)), head);
        // Keeps the selected stock in view.
        let height = usize::from(table.height).max(1);
        let first = (app.watch_selected + 1).saturating_sub(height);
        let lines: Vec<Line> = app
            .watchlist
            .iter()
            .enumerate()
            .skip(first)
            .take(height)
            .map(|(index, ticker)| {
                let mut line = row(app, ticker, table.width.into(), true);
                if index == app.watch_selected {
                    let pad = usize::from(table.width).saturating_sub(line.width());
                    line.spans.push(Span::raw(" ".repeat(pad)));
                    line = line.style(ratatui::style::Style::default().bg(theme::PANEL_BAR));
                }
                line
            })
            .collect();
        frame.render_widget(Paragraph::new(lines), table);
    }

    let selected = app.watchlist.get(app.watch_selected);
    let title = selected.map_or("MOVE".to_string(), |ticker| format!("{ticker} MOVE"));
    let body = panel(frame, detail, &title, Line::default());
    let lines = match selected.and_then(|ticker| app.move_today(ticker)) {
        Some(stock_move) => move_lines(stock_move, body.width.into()),
        None => vec![Line::from(dim("No massive move today."))],
    };
    frame.render_widget(Paragraph::new(lines), body);
}

#[cfg(test)]
mod tests {
    use super::super::controls::handle_event;
    use super::super::state::MainTab;
    use super::super::view::draw_ui;
    use super::*;
    use crate::api::yahoo::{Candle, CandleRange, Meta};
    use crate::watch::cause::Cause;
    use crate::watch::notes::ChartNote;
    use crate::watch::tests::sample;
    use crate::watch::{MAX_TICKERS, WatchEvent, WatchQuote};
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use std::cell::RefCell;

    fn screen(app: &App, width: u16, height: u16) -> String {
        let backend = ratatui::backend::TestBackend::new(width, height);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|frame| draw_ui(frame, app)).unwrap();
        terminal.backend().to_string()
    }

    /// Presses the keys and returns the tickers that were opened.
    fn press(app: &mut App, keys: &[(KeyCode, KeyModifiers)]) -> Vec<String> {
        let opened = RefCell::new(Vec::new());
        for (code, modifiers) in keys {
            let event = Event::Key(KeyEvent::new(*code, *modifiers));
            assert!(handle_event(app, event, |_, ticker, _| {
                opened.borrow_mut().push(ticker.to_string());
            }));
        }
        opened.into_inner()
    }

    fn quote(ticker: &str, change_pct: f64) -> WatchEvent {
        WatchEvent::Quote {
            ticker: ticker.to_string(),
            result: Ok(WatchQuote {
                price: 93.8,
                change_pct,
                rsi: Some(18.0),
                verdict: Some(Verdict::Bad),
                day: sample(ticker).day,
            }),
        }
    }

    fn cause() -> Cause {
        Cause {
            headline: "US bans chip sales to China".to_string(),
            source: "Reuters".to_string(),
            url: "https://example.com/1".to_string(),
            time: 1_798_129_000,
            reason: "Lost sales in China".to_string(),
        }
    }

    const NONE: KeyModifiers = KeyModifiers::NONE;
    const CTRL: KeyModifiers = KeyModifiers::CONTROL;

    #[test]
    fn stocks_are_added_opened_and_removed_with_the_keys() {
        let mut app = App {
            active_ticker: Some("AAPL".to_string()),
            ..App::default()
        };
        let plus = (KeyCode::Char('+'), KeyModifiers::SHIFT);
        let (m, u) = (KeyCode::Char('m'), KeyCode::Char('u'));
        press(&mut app, &[plus, (m, NONE), (u, NONE), plus, plus]);
        assert_eq!(app.watchlist, ["AAPL", "MU"]);
        assert!(app.watchlist_changed && app.input.is_empty());

        // Delete only works where the list can be seen.
        press(&mut app, &[(KeyCode::Delete, NONE)]);
        assert_eq!(app.watchlist.len(), 2);
        let open = [
            (KeyCode::Char('l'), CTRL),
            (KeyCode::Down, NONE),
            (KeyCode::Down, NONE),
            (KeyCode::Enter, NONE),
        ];
        assert_eq!(press(&mut app, &open), ["MU"]);
        assert_eq!(app.active_tab, MainTab::Market);

        press(&mut app, &[open[0], (KeyCode::Delete, NONE)]);
        assert_eq!((app.watchlist.len(), app.watch_selected), (1, 0));
        press(&mut app, &[(KeyCode::Delete, NONE); 2]);
        assert!(app.watchlist.is_empty());
        assert!(press(&mut app, &[(KeyCode::Enter, NONE)]).is_empty());

        for index in 0..=MAX_TICKERS {
            app.watch(&format!("T{index}"));
        }
        assert_eq!(app.watchlist.len(), MAX_TICKERS);
        assert!(app.error.unwrap().contains("full"));
    }

    #[test]
    fn a_move_is_announced_once_and_shows_its_reason() {
        let mut app = App::default();
        app.watch("NVDA");
        app.apply_watch_event(quote("NVDA", -6.2));
        let event = |fresh, cause, id| WatchEvent::Move {
            stock_move: Box::new(StockMove {
                id,
                cause,
                ..sample("NVDA")
            }),
            fresh,
        };
        assert!(app.apply_watch_event(event(true, None, 2)));
        assert!(!app.apply_watch_event(event(false, Some(cause()), 2)));
        // Late news about an older move doesn't replace the newer one.
        app.apply_watch_event(event(false, None, 1));
        // Nor does anything about a stock that isn't on the list.
        assert!(!app.apply_watch_event(quote("AMD", 1.0)));
        assert_eq!(app.watch_quotes.len(), 1);

        let market = screen(&app, 170, 45);
        assert!(market.contains("CTRL+L  NVDA -6.2%"));
        assert!(market.contains("WATCHLIST  BIGGEST MOVES"));
        app.toggle_watchlist();
        let tab = screen(&app, 170, 45);
        assert!(!tab.contains("CTRL+L  NVDA"));
        assert!(tab.contains("-6.20%") && tab.contains("Likely why: Lost sales in China"));
        assert!(tab.contains("US bans chip sales to China"));

        // The next trading day, the old move is gone.
        if let Some(Ok(quote)) = app.watch_quotes.get_mut("NVDA") {
            quote.day = "2026-12-28".to_string();
        }
        assert!(screen(&app, 170, 45).contains("No massive move today."));
        for (width, height) in [(1, 1), (12, 5), (40, 12), (80, 24)] {
            screen(&app, width, height);
        }
    }

    #[test]
    fn chart_moves_with_news_are_numbered_and_explained() {
        let candles: Vec<Candle> = (0..60)
            .map(|index| {
                let price = if index < 30 { 100.0 } else { 94.0 };
                Candle {
                    timestamp: 1_798_122_600 + index * 60,
                    open: price,
                    high: price + 0.2,
                    low: price - 0.2,
                    close: price,
                    volume: None,
                }
            })
            .collect();
        let mut app = App {
            active_ticker: Some("NVDA".to_string()),
            quote: Some(Meta {
                symbol: "NVDA".to_string(),
                ..Meta::default()
            }),
            ..App::default()
        };
        app.chart_notes = vec![ChartNote {
            timestamp: candles[30].timestamp,
            percent: -6.0,
            cause: cause(),
        }];
        app.yahoo_candles = candles;
        let marked = |app: &App| {
            let backend = ratatui::backend::TestBackend::new(170, 50);
            let mut terminal = ratatui::Terminal::new(backend).unwrap();
            terminal.draw(|frame| draw_ui(frame, app)).unwrap();
            let buffer = terminal.backend().buffer();
            buffer
                .content()
                .iter()
                .filter(|cell| cell.symbol() == "1" && cell.bg == DOWN)
                .count()
        };
        let shown = screen(&app, 170, 50);
        assert!(shown.contains("-6.0% US bans chip sales to China (Reuters)"));
        // One on the chart and one beside its explanation.
        assert_eq!(marked(&app), 2);
        for (width, height) in [(1, 1), (12, 5), (40, 12), (80, 24)] {
            screen(&app, width, height);
        }

        app.set_yahoo_range(CandleRange::Month);
        assert!(app.chart_notes.is_empty() && app.yahoo_candles.is_empty());
    }
}
