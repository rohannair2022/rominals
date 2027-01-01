use super::keymap::{self, Command, Entry};
use super::palette::{self, Outcome, Popup};
use super::state::{App, MainTab};
use crate::api::yahoo::CandleRange;
use crate::holdings::Change;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

const INVALID_TICKER_ERROR: &str = "Ticker can only include letters, numbers, '.', '-', and '^'.";

fn is_valid_ticker_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '^')
}

pub(crate) fn normalize_ticker(input: &str) -> Option<String> {
    let normalized = input.trim().to_uppercase();

    if normalized.is_empty() || !normalized.chars().all(is_valid_ticker_char) {
        return None;
    }

    Some(normalized)
}

pub(super) fn handle_event<F>(app: &mut App, event: Event, fetch_quote: F) -> bool
where
    F: Fn(&mut App, &str, bool),
{
    if let Event::Key(key_event) = event {
        return handle_key_event(app, key_event, fetch_quote);
    }
    true
}

/// Refetches the active ticker when the range really changed.
fn change_range<F>(app: &mut App, range: CandleRange, fetch_quote: F)
where
    F: Fn(&mut App, &str, bool),
{
    if app.set_yahoo_range(range)
        && let Some(ticker) = app.active_ticker.clone()
    {
        fetch_quote(app, &ticker, false);
    }
}

/// Loads a stock and remembers it for the way back.
fn load<F>(app: &mut App, ticker: &str, fetch_quote: F)
where
    F: Fn(&mut App, &str, bool),
{
    app.visit(ticker);
    fetch_quote(app, ticker, true);
}

/// Does what a palette row says: the stock first, then the function.
fn choose<F>(app: &mut App, entry: Entry, fetch_quote: F) -> bool
where
    F: Fn(&mut App, &str, bool),
{
    if let Some(filter) = entry.filter {
        app.active_tab = MainTab::Screener;
        app.set_screen(filter);
        return true;
    }
    if let Some(change) = entry.change {
        app.active_tab = match change {
            Change::Write(_) | Change::Close { .. } => MainTab::Journal,
            _ => MainTab::Portfolio,
        };
        if matches!(change, Change::Try(_)) {
            app.popup = Popup::Risk { scroll: 0 };
        }
        app.book_changes.push(change);
        return true;
    }
    let Some(ticker) = entry.ticker else {
        return match entry.command {
            // From the palette a tab is opened, never closed.
            Some(Command::Tab(tab)) => {
                app.active_tab = tab;
                true
            }
            Some(command) => run_command(app, command, fetch_quote),
            None => true,
        };
    };
    match entry.command {
        Some(Command::Watch) => {
            app.watch(&ticker);
            return true;
        }
        Some(Command::Tab(tab)) => app.active_tab = tab,
        Some(Command::Range(range)) => {
            app.active_tab = MainTab::Market;
            app.set_yahoo_range(range);
        }
        _ => app.active_tab = MainTab::Market,
    }
    load(app, &ticker, fetch_quote);
    true
}

/// Gives false to quit.
fn run_command<F>(app: &mut App, command: Command, fetch_quote: F) -> bool
where
    F: Fn(&mut App, &str, bool),
{
    match command {
        Command::Tab(tab) => app.toggle(tab),
        Command::Range(range) => change_range(app, range, fetch_quote),
        Command::Refresh => {
            if let Some(ticker) = app.active_ticker.clone() {
                fetch_quote(app, &ticker, true);
            }
        }
        Command::NextOverlay => app.overlay = app.overlay.next(),
        Command::NextTheme => app.theme = app.theme.next(),
        Command::NewMovers => app.open_new_movers(),
        Command::Watch => {
            let typed = normalize_ticker(&app.input);
            app.input.clear();
            if let Some(ticker) = typed.or_else(|| app.active_ticker.clone()) {
                app.watch(&ticker);
            }
        }
        Command::Back | Command::Forward => {
            if let Some(ticker) = app.step_trail(command == Command::Forward) {
                fetch_quote(app, &ticker, true);
            }
        }
        Command::Palette => palette::open_with(app),
        Command::Risk => {
            app.active_tab = MainTab::Portfolio;
            app.popup = Popup::Risk { scroll: 0 };
        }
        Command::Health => app.popup = Popup::Health,
        Command::Export => app.export(),
        Command::Explain => app.popup = Popup::Explain { selected: 0 },
        Command::Help => app.popup = Popup::Help { scroll: 0 },
        Command::Quit => return false,
    }
    true
}

fn handle_key_event<F>(app: &mut App, key_event: KeyEvent, fetch_quote: F) -> bool
where
    F: Fn(&mut App, &str, bool),
{
    if key_event.kind != KeyEventKind::Press {
        return true;
    }

    app.input_cursor_visible = true;
    app.notice = None;

    match palette::handle(app, &key_event) {
        Outcome::Done => return true,
        Outcome::Chosen(entry) => return choose(app, *entry, fetch_quote),
        Outcome::Pass => {}
    }
    if let Some(command) = keymap::command_for(&key_event) {
        return run_command(app, command, fetch_quote);
    }

    match (key_event.code, key_event.modifiers) {
        (KeyCode::Esc, _) => false,
        (KeyCode::Char('c' | 'C'), modifiers) if modifiers.contains(KeyModifiers::CONTROL) => false,
        (KeyCode::Enter, _) => {
            // On these lists, Enter alone opens the selected stock.
            let selected = match app.active_tab {
                _ if !app.input.is_empty() => None,
                MainTab::Watchlist => app.watchlist.get(app.watch_selected).cloned(),
                MainTab::Screener => app.screened().get(app.screen_selected).cloned(),
                MainTab::Analysts => app
                    .analysts
                    .get(app.analyst_selected)
                    .and_then(|rating| normalize_ticker(&rating.symbol)),
                _ => None,
            };
            if let Some(ticker) = selected {
                app.active_tab = MainTab::Market;
                load(app, &ticker, fetch_quote);
                return true;
            }
            if let Some(ticker) = normalize_ticker(&app.input) {
                app.input.clear();
                load(app, &ticker, fetch_quote);
            } else {
                app.error = Some(INVALID_TICKER_ERROR.to_string());
            }
            true
        }
        (KeyCode::Tab, modifiers) if modifiers.contains(KeyModifiers::SHIFT) => {
            app.prev_finnhub_dataset();
            true
        }
        (KeyCode::Left | KeyCode::Right, _) if app.active_tab == MainTab::Screener => {
            app.switch_screen();
            true
        }
        (KeyCode::BackTab | KeyCode::Left | KeyCode::Char('['), _) => {
            app.prev_finnhub_dataset();
            true
        }
        (KeyCode::Tab | KeyCode::Right | KeyCode::Char(']'), _) => {
            app.next_finnhub_dataset();
            true
        }
        (KeyCode::F(1), _) => {
            app.set_active_finnhub_dataset_index(0);
            true
        }
        (KeyCode::F(2), _) => {
            app.set_active_finnhub_dataset_index(1);
            true
        }
        (KeyCode::F(3), _) => {
            app.set_active_finnhub_dataset_index(2);
            true
        }
        (KeyCode::Char(c @ '1'..='9'), _) => {
            let index = (c as usize) - ('1' as usize);
            if index < app.finnhub_datasets.len() {
                app.set_active_finnhub_dataset_index(index);
            }
            true
        }
        (KeyCode::Up, _) => {
            app.scroll_by(-1);
            true
        }
        (KeyCode::Down, _) => {
            app.scroll_by(1);
            true
        }
        (KeyCode::PageUp, _) => {
            app.scroll_by(-8);
            true
        }
        (KeyCode::PageDown, _) => {
            app.scroll_by(8);
            true
        }
        // After a ticker, a space asks what to show about it.
        (KeyCode::Char(' '), _) if !app.input.is_empty() => {
            palette::open_with(app);
            true
        }
        (KeyCode::Delete, _) if app.active_tab == MainTab::Watchlist => {
            app.unwatch_selected();
            true
        }
        (KeyCode::Delete, _) if app.active_tab == MainTab::Portfolio => {
            app.remove_trade();
            true
        }
        (KeyCode::Home, _) if app.active_tab == MainTab::Portfolio => {
            app.trade_to_remove = None;
            app.trade_selected = 0;
            true
        }
        (KeyCode::Home, _) if app.active_tab == MainTab::Screener => {
            app.screen_selected = 0;
            true
        }
        (KeyCode::Home, _) if app.active_tab == MainTab::Watchlist => {
            app.watch_selected = 0;
            true
        }
        (KeyCode::Home, _) if app.active_tab == MainTab::Analysts => {
            app.analyst_selected = 0;
            true
        }
        (KeyCode::Home, _) => {
            if let Some(scroll) = app.active_scroll_mut() {
                *scroll = 0;
            }
            true
        }
        (KeyCode::Backspace, _) => {
            app.input.pop();
            true
        }
        (KeyCode::Char(c), _) => {
            if is_valid_ticker_char(c) {
                app.input.push(c.to_ascii_uppercase());
            }
            true
        }
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::super::state::MainTab;
    use super::*;
    use std::cell::Cell;

    #[test]
    fn normalize_ticker_accepts_supported_symbols() {
        assert_eq!(normalize_ticker(" msft "), Some("MSFT".to_string()));
        assert_eq!(normalize_ticker("^gspc"), Some("^GSPC".to_string()));
        assert_eq!(normalize_ticker("btc-usd"), Some("BTC-USD".to_string()));
    }

    #[test]
    fn normalize_ticker_rejects_empty_or_invalid_values() {
        assert_eq!(normalize_ticker(""), None);
        assert_eq!(normalize_ticker("  "), None);
        assert_eq!(normalize_ticker("AAPL!"), None);
    }

    #[test]
    fn handle_event_accepts_q_character_for_input() {
        let mut app = App::default();
        let event = Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));

        let keep_running = handle_event(&mut app, event, |_app, _ticker, _run_analysis| {});

        assert!(keep_running);
        assert_eq!(app.input, "Q");
    }

    #[test]
    fn handle_event_accepts_r_character_for_input() {
        let mut app = App::default();
        let event = Event::Key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));

        let keep_running = handle_event(&mut app, event, |_app, _ticker, _run_analysis| {});

        assert!(keep_running);
        assert_eq!(app.input, "R");
    }

    #[test]
    fn handle_event_quits_on_escape() {
        let mut app = App::default();
        let event = Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

        let keep_running = handle_event(&mut app, event, |_app, _ticker, _run_analysis| {});

        assert!(!keep_running);
    }

    #[test]
    fn handle_event_refreshes_on_ctrl_r() {
        let mut app = App {
            active_ticker: Some("MSFT".to_string()),
            ..App::default()
        };
        let event = Event::Key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
        let called = Cell::new(false);

        let keep_running = handle_event(&mut app, event, |_app, ticker, run_analysis| {
            called.set(true);
            assert_eq!(ticker, "MSFT");
            assert!(run_analysis);
        });

        assert!(keep_running);
        assert!(called.get());
    }

    #[test]
    fn ctrl_s_opens_and_closes_the_technical_tab() {
        let mut app = App::default();
        let press = |app: &mut App| {
            let event = Event::Key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
            handle_event(app, event, |_app, _ticker, _run_analysis| {})
        };
        assert!(press(&mut app));
        assert_eq!(app.active_tab, MainTab::Technical);
        app.scroll_max.set(5);
        app.scroll_by(2);
        assert_eq!(app.technical_scroll, 2);
        assert!(press(&mut app));
        assert_eq!(app.active_tab, MainTab::Market);
        assert!(app.input.is_empty());
    }

    #[test]
    fn handle_event_scrolls_finnhub_dataset_with_arrow_keys() {
        let mut app = App::default();
        if let Some(dataset) = app.active_finnhub_dataset_mut() {
            dataset.scroll = 2;
        }

        let down = Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        let up = Event::Key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));

        assert!(handle_event(
            &mut app,
            down,
            |_app, _ticker, _run_analysis| {}
        ));
        assert_eq!(app.finnhub_datasets[0].scroll, 3);
        assert!(handle_event(
            &mut app,
            up,
            |_app, _ticker, _run_analysis| {}
        ));
        assert_eq!(app.finnhub_datasets[0].scroll, 2);
    }

    #[test]
    fn handle_event_cycles_finnhub_datasets_with_navigation_keys() {
        let mut app = App::default();

        let right = Event::Key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        let f2 = Event::Key(KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE));
        let f3 = Event::Key(KeyEvent::new(KeyCode::F(3), KeyModifiers::NONE));
        let tab = Event::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        let backtab = Event::Key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE));
        let left = Event::Key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));

        assert!(handle_event(
            &mut app,
            right,
            |_app, _ticker, _run_analysis| {}
        ));
        assert_eq!(app.active_finnhub_dataset_index, 1);
        assert!(handle_event(
            &mut app,
            f2,
            |_app, _ticker, _run_analysis| {}
        ));
        assert_eq!(app.active_finnhub_dataset_index, 1);
        assert!(handle_event(
            &mut app,
            f3,
            |_app, _ticker, _run_analysis| {}
        ));
        assert_eq!(app.active_finnhub_dataset_index, 2);
        assert!(handle_event(
            &mut app,
            tab,
            |_app, _ticker, _run_analysis| {}
        ));
        assert_eq!(app.active_finnhub_dataset_index, 3);
        assert!(handle_event(
            &mut app,
            backtab,
            |_app, _ticker, _run_analysis| {}
        ));
        assert_eq!(app.active_finnhub_dataset_index, 2);
        assert!(handle_event(
            &mut app,
            left,
            |_app, _ticker, _run_analysis| {}
        ));
        assert_eq!(app.active_finnhub_dataset_index, 1);
    }

    #[test]
    fn handle_event_switches_finnhub_datasets() {
        let mut app = App::default();
        let next = Event::Key(KeyEvent::new(KeyCode::Char(']'), KeyModifiers::NONE));
        let jump = Event::Key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE));

        assert!(handle_event(
            &mut app,
            next,
            |_app, _ticker, _run_analysis| {}
        ));
        assert_eq!(app.active_finnhub_dataset_index, 1);
        assert!(handle_event(
            &mut app,
            jump,
            |_app, _ticker, _run_analysis| {}
        ));
        assert_eq!(app.active_finnhub_dataset_index, 1);
    }

    #[test]
    fn handle_event_brackets_switch_finnhub_without_refreshing_yahoo() {
        let mut app = App {
            active_ticker: Some("AAPL".to_string()),
            ..App::default()
        };
        let next = Event::Key(KeyEvent::new(KeyCode::Char(']'), KeyModifiers::NONE));
        let called = Cell::new(false);

        assert!(handle_event(
            &mut app,
            next,
            |_app, ticker, run_analysis| {
                called.set(true);
                assert_eq!(ticker, "AAPL");
                assert!(!run_analysis);
            }
        ));
        assert!(!called.get());
        assert_eq!(app.active_finnhub_dataset_index, 1);
        assert_eq!(app.yahoo_range, CandleRange::Day);
    }

    #[test]
    fn handle_event_keeps_typing_letters_for_ticker_input() {
        let mut app = App {
            active_ticker: Some("MSFT".to_string()),
            ..App::default()
        };
        let event = Event::Key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
        let called = Cell::new(false);

        assert!(handle_event(
            &mut app,
            event,
            |_app, _ticker, _run_analysis| {
                called.set(true);
            }
        ));
        assert_eq!(app.input, "A");
        assert!(!called.get());
    }

    #[test]
    fn handle_event_switches_yahoo_range_with_ctrl_hotkey() {
        let mut app = App {
            active_ticker: Some("AAPL".to_string()),
            ..App::default()
        };
        let event = Event::Key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        let called = Cell::new(false);

        assert!(handle_event(
            &mut app,
            event,
            |_app, ticker, run_analysis| {
                called.set(true);
                assert_eq!(ticker, "AAPL");
                assert!(!run_analysis);
            }
        ));
        assert!(called.get());
        assert_eq!(app.yahoo_range, CandleRange::Week);
    }

    #[test]
    fn ctrl_e_cycles_the_indicators_without_typing() {
        let mut app = App::default();
        let first = app.overlay;
        let key = Event::Key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL));
        for _ in 0..4 {
            assert!(handle_event(&mut app, key.clone(), |_, _, _| {}));
            assert!(app.input.is_empty());
        }
        assert_eq!(app.overlay, first);
    }

    #[test]
    fn ctrl_t_toggles_the_summary_tab_and_scroll_follows_it() {
        let mut app = App::default();
        let toggle = Event::Key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL));
        let down = Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));

        assert!(handle_event(&mut app, toggle.clone(), |_, _, _| {}));
        assert_eq!(app.active_tab, MainTab::Summary);
        assert!(app.input.is_empty());
        assert!(handle_event(&mut app, down, |_, _, _| {}));
        assert_eq!(app.summary.scroll, 1);
        assert_eq!(app.finnhub_datasets[0].scroll, 0);

        assert!(handle_event(&mut app, toggle, |_, _, _| {}));
        assert_eq!(app.active_tab, MainTab::Market);
    }
}
