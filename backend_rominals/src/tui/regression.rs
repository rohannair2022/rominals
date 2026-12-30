//! Holds the dashboard to its published keys and tabs. A failure here means a
//! key someone already uses has changed.

use super::controls::handle_event;
use super::palette::Popup;
use super::state::{App, MainTab};
use super::view::draw_ui;
use crate::api::yahoo::CandleRange;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use std::cell::RefCell;

/// Presses a key; gives whether the dashboard keeps running and what it fetched.
fn press(app: &mut App, code: KeyCode, modifiers: KeyModifiers) -> (bool, Vec<(String, bool)>) {
    let fetched = RefCell::new(Vec::new());
    let running = handle_event(
        app,
        Event::Key(KeyEvent::new(code, modifiers)),
        |_, ticker, analysis| fetched.borrow_mut().push((ticker.to_string(), analysis)),
    );
    (running, fetched.into_inner())
}

fn ctrl(app: &mut App, key: char) -> (bool, Vec<(String, bool)>) {
    press(app, KeyCode::Char(key), KeyModifiers::CONTROL)
}

fn plain(app: &mut App, code: KeyCode) -> (bool, Vec<(String, bool)>) {
    press(app, code, KeyModifiers::NONE)
}

fn loaded() -> App {
    App {
        active_ticker: Some("AAPL".to_string()),
        ..App::default()
    }
}

#[test]
fn every_quit_key_quits_from_every_tab() {
    for tab in TABS {
        for (code, modifiers) in [
            (KeyCode::Esc, KeyModifiers::NONE),
            (KeyCode::Char('q'), KeyModifiers::CONTROL),
            (KeyCode::Char('Q'), KeyModifiers::CONTROL),
            (KeyCode::Char('c'), KeyModifiers::CONTROL),
        ] {
            let mut app = loaded();
            app.active_tab = tab;
            assert!(!press(&mut app, code, modifiers).0, "{tab:?} {code:?}");
        }
    }
}

const TABS: [MainTab; 11] = [
    MainTab::Market,
    MainTab::Watchlist,
    MainTab::Technical,
    MainTab::Analysts,
    MainTab::Radar,
    MainTab::Portfolio,
    MainTab::Journal,
    MainTab::Evidence,
    MainTab::Valuation,
    MainTab::Screener,
    MainTab::Summary,
];

#[test]
fn every_tab_key_opens_its_tab_from_the_overview_and_goes_back() {
    for (key, tab) in [
        ('t', MainTab::Summary),
        ('s', MainTab::Technical),
        ('b', MainTab::Analysts),
        ('g', MainTab::Radar),
        ('l', MainTab::Watchlist),
        ('o', MainTab::Portfolio),
        ('k', MainTab::Journal),
        ('x', MainTab::Evidence),
        ('u', MainTab::Valuation),
        ('f', MainTab::Screener),
    ] {
        for key in [key, key.to_ascii_uppercase()] {
            let mut app = loaded();
            assert_eq!(ctrl(&mut app, key), (true, Vec::new()));
            assert_eq!(app.active_tab, tab);
            assert_eq!(ctrl(&mut app, key), (true, Vec::new()));
            assert_eq!(app.active_tab, MainTab::Market);
            assert!(app.input.is_empty());
        }
    }
}

#[test]
fn every_range_key_sets_its_range_and_refetches_without_analysis() {
    for (key, range) in [
        ('d', CandleRange::Day),
        ('w', CandleRange::Week),
        ('m', CandleRange::Month),
        ('y', CandleRange::Year),
        ('a', CandleRange::All),
    ] {
        let mut app = loaded();
        app.yahoo_range = if range == CandleRange::Day {
            CandleRange::Week
        } else {
            CandleRange::Day
        };
        assert_eq!(
            ctrl(&mut app, key),
            (true, vec![("AAPL".to_string(), false)])
        );
        assert_eq!(app.yahoo_range, range);
        // The same range again fetches nothing.
        assert_eq!(ctrl(&mut app, key), (true, Vec::new()));
    }
}

#[test]
fn enter_loads_the_typed_ticker_and_refuses_an_empty_one() {
    let mut app = App::default();
    for c in "brk-b".chars() {
        plain(&mut app, KeyCode::Char(c));
    }
    assert_eq!(app.input, "BRK-B");
    plain(&mut app, KeyCode::Backspace);
    assert_eq!(app.input, "BRK-");
    plain(&mut app, KeyCode::Char('A'));
    assert_eq!(
        plain(&mut app, KeyCode::Enter),
        (true, vec![("BRK-A".to_string(), true)])
    );
    assert!(app.input.is_empty() && app.error.is_none());
    assert_eq!(plain(&mut app, KeyCode::Enter), (true, Vec::new()));
    assert!(app.error.is_some());
}

#[test]
fn every_letter_and_ticker_sign_can_be_typed() {
    for c in ('a'..='z').chain(['0', '.', '-', '^']) {
        let mut app = loaded();
        assert_eq!(plain(&mut app, KeyCode::Char(c)), (true, Vec::new()));
        assert_eq!(app.input, c.to_ascii_uppercase().to_string());
        assert_eq!(app.active_tab, MainTab::Market);
    }
}

#[test]
fn every_section_key_moves_to_its_section() {
    let mut app = App::default();
    let count = app.finnhub_datasets.len();
    assert!(count >= 9);
    for digit in 1..=9 {
        plain(&mut app, KeyCode::Char(char::from(b'0' + digit)));
        assert_eq!(app.active_finnhub_dataset_index, usize::from(digit) - 1);
    }
    for (index, key) in [(0, 1), (1, 2), (2, 3)] {
        plain(&mut app, KeyCode::F(key));
        assert_eq!(app.active_finnhub_dataset_index, index);
    }
    for (code, modifiers, step) in [
        (KeyCode::Tab, KeyModifiers::NONE, 1),
        (KeyCode::Right, KeyModifiers::NONE, 1),
        (KeyCode::Char(']'), KeyModifiers::NONE, 1),
        (KeyCode::Tab, KeyModifiers::SHIFT, -1),
        (KeyCode::BackTab, KeyModifiers::SHIFT, -1),
        (KeyCode::Left, KeyModifiers::NONE, -1),
        (KeyCode::Char('['), KeyModifiers::NONE, -1),
    ] {
        app.set_active_finnhub_dataset_index(4);
        press(&mut app, code, modifiers);
        assert_eq!(app.active_finnhub_dataset_index as i32, 4 + step);
        assert!(app.input.is_empty());
    }
}

#[test]
fn scroll_keys_move_by_their_published_steps() {
    let mut app = loaded();
    app.active_tab = MainTab::Technical;
    app.scroll_max.set(100);
    for (code, expected) in [
        (KeyCode::Down, 1),
        (KeyCode::PageDown, 9),
        (KeyCode::Up, 8),
        (KeyCode::PageUp, 0),
        (KeyCode::PageDown, 8),
        (KeyCode::Home, 0),
    ] {
        plain(&mut app, code);
        assert_eq!(app.technical_scroll, expected, "{code:?}");
    }
}

#[test]
fn watchlist_keys_add_select_open_and_remove() {
    let mut app = loaded();
    plain(&mut app, KeyCode::Char('+'));
    assert_eq!(app.watchlist, ["AAPL"]);
    for c in "msft".chars() {
        plain(&mut app, KeyCode::Char(c));
    }
    plain(&mut app, KeyCode::Char('+'));
    assert!(app.watchlist.contains(&"MSFT".to_string()) && app.input.is_empty());
    ctrl(&mut app, 'l');
    plain(&mut app, KeyCode::Home);
    let first = app.watchlist[0].clone();
    assert_eq!(
        plain(&mut app, KeyCode::Enter),
        (true, vec![(first.clone(), true)])
    );
    assert_eq!(app.active_tab, MainTab::Market);
    // Delete does nothing anywhere but on the watchlist.
    plain(&mut app, KeyCode::Delete);
    assert_eq!(app.watchlist.len(), 2);
    ctrl(&mut app, 'l');
    plain(&mut app, KeyCode::Home);
    plain(&mut app, KeyCode::Delete);
    assert!(app.watchlist.len() == 1 && !app.watchlist.contains(&first));
}

#[test]
fn refresh_and_movers_keys_work_and_do_not_type() {
    let mut app = loaded();
    assert_eq!(
        ctrl(&mut app, 'r'),
        (true, vec![("AAPL".to_string(), true)])
    );
    app.new_movers = 3;
    app.set_active_finnhub_dataset_index(5);
    ctrl(&mut app, 'n');
    assert_eq!((app.new_movers, app.active_finnhub_dataset_index), (0, 0));
    assert!(app.input.is_empty());
}

#[test]
fn every_tab_draws_its_own_screen_at_every_size() {
    let title = |tab| match tab {
        MainTab::Market => "COMPANY DATA",
        MainTab::Watchlist => "WATCHLIST",
        MainTab::Technical => "TECHNICAL",
        MainTab::Analysts => "ANALYST",
        MainTab::Radar => "COMMODITIES",
        MainTab::Portfolio => "PORTFOLIO",
        MainTab::Journal => "JOURNAL",
        MainTab::Evidence => "NO EDGE",
        MainTab::Valuation => "VALUATION",
        MainTab::Screener => "SCREENER",
        MainTab::Summary => "SUMMARY",
    };
    for loaded_ticker in [false, true] {
        for tab in TABS {
            for (width, height) in [(1, 1), (40, 12), (80, 24), (120, 30), (190, 45), (237, 56)] {
                let mut app = if loaded_ticker {
                    loaded()
                } else {
                    App::default()
                };
                app.active_tab = tab;
                let mut terminal =
                    ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height))
                        .unwrap();
                terminal.draw(|frame| draw_ui(frame, &app)).unwrap();
                let screen = terminal.backend().to_string();
                if width >= 80 {
                    // Below the menu bar, which names every tab.
                    let body: String = screen.lines().skip(4).collect::<Vec<_>>().join("\n");
                    assert!(
                        body.to_uppercase().contains(title(tab)),
                        "{tab:?} at {width}x{height}\n{screen}"
                    );
                }
            }
        }
    }
}

fn typed(app: &mut App, text: &str) {
    for c in text.chars() {
        plain(app, KeyCode::Char(c));
    }
}

#[test]
fn a_ticker_a_space_and_a_function_open_it() {
    let mut app = App::default();
    typed(&mut app, "nvda ta");
    assert_eq!(
        plain(&mut app, KeyCode::Enter),
        (true, vec![("NVDA".to_string(), true)])
    );
    assert_eq!(app.active_tab, MainTab::Technical);
    assert_eq!(app.popup, Popup::None);
    assert!(app.input.is_empty());
}

#[test]
fn escape_closes_a_popup_before_it_quits() {
    for open in ['p', '?'] {
        let mut app = loaded();
        if open == 'p' {
            ctrl(&mut app, open);
        } else {
            typed(&mut app, "?");
        }
        assert_ne!(app.popup, Popup::None);
        assert!(plain(&mut app, KeyCode::Esc).0);
        assert_eq!(app.popup, Popup::None);
        assert!(!plain(&mut app, KeyCode::Esc).0);
        // Quitting outright works with a popup open.
        ctrl(&mut app, 'p');
        assert!(!ctrl(&mut app, 'c').0);
    }
}

#[test]
fn keys_typed_in_the_palette_do_not_reach_the_screen_below() {
    let mut app = loaded();
    ctrl(&mut app, 'p');
    typed(&mut app, "12+[]?<>q");
    ctrl(&mut app, 'd');
    assert_eq!(app.active_finnhub_dataset_index, 0);
    assert!(app.watchlist.is_empty() && app.input.is_empty());
    let Popup::Palette { query, .. } = &app.popup else {
        panic!("closed");
    };
    assert_eq!(query, "12+[]?<>q");
}

#[test]
fn the_trail_goes_back_and_forward_like_a_browser() {
    let mut app = App::default();
    for ticker in ["A", "B", "B", "C"] {
        typed(&mut app, ticker);
        plain(&mut app, KeyCode::Enter);
    }
    assert_eq!(app.trail, ["A", "B", "C"]);
    let went = |app: &mut App, key| plain(app, KeyCode::Char(key)).1.pop().map(|(t, _)| t);
    assert_eq!(went(&mut app, '>'), None);
    assert_eq!(went(&mut app, '<').as_deref(), Some("B"));
    assert_eq!(went(&mut app, '<').as_deref(), Some("A"));
    assert_eq!(went(&mut app, '<'), None);
    assert_eq!(went(&mut app, '>').as_deref(), Some("B"));
    typed(&mut app, "D");
    plain(&mut app, KeyCode::Enter);
    assert_eq!(app.trail, ["A", "B", "D"]);
}

#[test]
fn popups_fit_every_size_and_show_the_real_keys() {
    let mut app = loaded();
    app.visit("AAPL");
    for popup in [
        Popup::Explain { selected: 0 },
        Popup::Health,
        Popup::Risk { scroll: 0 },
        Popup::Risk { scroll: 999 },
        Popup::Explain { selected: 99 },
        Popup::Help { scroll: 0 },
        Popup::Help { scroll: u16::MAX },
        Popup::Palette {
            query: String::new(),
            selected: usize::MAX,
        },
        Popup::Palette {
            query: "zz zz zz".to_string(),
            selected: 3,
        },
    ] {
        app.popup = popup;
        for (width, height) in [(1, 1), (20, 4), (80, 24), (237, 56)] {
            screen(&app, width, height);
        }
    }
    app.popup = Popup::Help { scroll: 0 };
    let help = screen(&app, 120, 50);
    for binding in super::keymap::BINDINGS {
        assert!(help.contains(binding.name), "{}\n{help}", binding.name);
    }
}

fn screen(app: &App, width: u16, height: u16) -> String {
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| draw_ui(frame, app)).unwrap();
    terminal.backend().to_string()
}

#[test]
fn a_trade_is_written_down_from_the_palette_and_removed_on_a_second_press() {
    use crate::holdings::Change;
    let mut app = App::default();
    ctrl(&mut app, 'p');
    typed(&mut app, "buy 10 aapl");
    // Not finished: Enter does nothing yet.
    plain(&mut app, KeyCode::Enter);
    assert!(app.book_changes.is_empty() && app.popup != Popup::None);
    assert!(screen(&app, 100, 30).contains("The price is missing"));
    typed(&mut app, " 190.5");
    assert!(screen(&app, 100, 30).contains("no order is placed"));
    assert_eq!(plain(&mut app, KeyCode::Enter), (true, Vec::new()));
    assert_eq!(app.active_tab, MainTab::Portfolio);
    let [Change::Record(trade)] = app.book_changes.as_slice() else {
        panic!("{:?}", app.book_changes);
    };
    assert_eq!((trade.shares, trade.price), (10.0, 190.5));

    app.book_changes.clear();
    app.set_portfolio(Ok(crate::holdings::tests::sample()));
    plain(&mut app, KeyCode::Delete);
    assert!(screen(&app, 160, 40).contains("DEL again to remove"));
    // Moving away takes it back.
    plain(&mut app, KeyCode::Down);
    plain(&mut app, KeyCode::Up);
    plain(&mut app, KeyCode::Delete);
    assert!(app.book_changes.is_empty());
    plain(&mut app, KeyCode::Delete);
    assert_eq!(app.book_changes, [Change::Remove(3)]);

    // A refused change keeps the positions on screen.
    app.set_portfolio(Err("sold too many".to_string()));
    assert_eq!(app.trades().len(), 3);
    let text = screen(&app, 160, 40);
    for part in [
        "sold too many",
        "4,095.00",
        "RY.TO",
        "Time-weighted",
        "SPY, same days",
    ] {
        assert!(text.contains(part), "{part} missing from\n{text}");
    }
    for (width, height) in [(1, 1), (30, 8), (80, 24), (99, 60)] {
        screen(&app, width, height);
    }
}

#[test]
fn a_thesis_is_written_from_the_palette_and_shown_with_its_test() {
    use crate::holdings::Change;
    let mut app = App::default();
    ctrl(&mut app, 'p');
    typed(&mut app, "thesis aapl Services keep growing");
    assert!(screen(&app, 100, 30).contains("prove it wrong"));
    plain(&mut app, KeyCode::Enter);
    assert!(app.book_changes.is_empty());
    typed(&mut app, " | wrong if under 5%");
    plain(&mut app, KeyCode::Enter);
    let [Change::Write(draft)] = app.book_changes.as_slice() else {
        panic!("{:?}", app.book_changes);
    };
    assert_eq!(draft.thesis, "Services keep growing");
    assert_eq!(app.active_tab, MainTab::Journal);
    app.set_portfolio(Ok(crate::holdings::tests::sample()));
    let text = screen(&app, 120, 40);
    for part in [
        "1 OPEN  1 CLOSED",
        "+30.0%",
        "-20.0%",
        "Wrong if",
        "in 35 days",
        "SPY +2.0%",
    ] {
        assert!(text.contains(part), "{part} missing from\n{text}");
    }
    for (width, height) in [(1, 1), (30, 8), (80, 24)] {
        screen(&app, width, height);
    }
}

#[test]
fn what_is_exported_is_what_the_tab_shows() {
    let mut app = loaded();
    app.export();
    assert!(app.error.as_ref().unwrap().contains("nothing to export"));
    let mut app = super::view::tests::trading(false);
    app.active_ticker = Some("AAPL".to_string());
    let tables = app.tables();
    assert_eq!(tables[0].rows.len(), app.yahoo_candles.len());
    app.set_portfolio(Ok(crate::holdings::tests::sample()));
    app.active_tab = MainTab::Portfolio;
    let names: Vec<String> = app.tables().into_iter().map(|table| table.name).collect();
    assert_eq!(names, ["positions", "trades", "theses"]);
    for table in app.tables() {
        assert!(
            table
                .rows
                .iter()
                .all(|row| row.len() == table.columns.len())
        );
    }
}

/// Drawing has 50 ms before keys feel slow. This is the unoptimized build with
/// other tests running, so the limit only catches something badly wrong.
#[test]
fn a_full_screen_draws_quickly() {
    let app = super::view::tests::trading(false);
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(237, 56)).unwrap();
    let mut times: Vec<_> = (0..15)
        .map(|_| {
            let began = std::time::Instant::now();
            terminal.draw(|frame| draw_ui(frame, &app)).unwrap();
            began.elapsed()
        })
        .collect();
    times.sort();
    println!("middle of 15 frames: {:?}", times[7]);
    assert!(times[7].as_millis() < 500, "{:?}", times[7]);
}

#[test]
fn a_filter_from_the_palette_narrows_the_screener() {
    use super::keymap::entries;
    let stock = |ticker: &str, rsi| crate::screener::Stock {
        ticker: ticker.to_string(),
        name: "Some Company Inc.".to_string(),
        date: "2026-12-24".parse().unwrap(),
        price: 50.0,
        day: None,
        week: None,
        month: None,
        quarter: None,
        year: None,
        rsi,
        volume: None,
        high: None,
        traded: None,
        averages: [None; 3],
        saved: false,
    };
    let mut app = loaded();
    app.screen = Some(crate::screener::Screen {
        stocks: vec![
            stock("LOW", Some(30.0)),
            stock("TOP", Some(80.0)),
            stock("NONE", None),
        ],
        ..Default::default()
    });
    app.active_tab = MainTab::Screener;
    assert_eq!(app.screened().len(), 3);
    app.screen_filter = entries(&app, "screen rsi < 40").remove(0).filter.unwrap();
    assert_eq!(app.screened(), ["LOW"]);
    let text = screen(&app, 100, 30);
    assert!(text.contains("1 match, 1 fail, 1 lacked data"), "{text}");
    assert_eq!(app.tables()[0].rows.len(), 1);
    assert!(entries(&app, "screen nonsense > 1")[0].filter.is_none());
    assert!(
        entries(&app, "screen all")[0]
            .filter
            .as_ref()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn the_arrows_switch_the_screener_to_the_market_and_back() {
    use crate::screener::{MarketNote, Scope, Screen};
    let mut app = loaded();
    app.active_tab = MainTab::Screener;
    app.switch_screen();
    assert_eq!(app.screen_scope, Scope::Market);
    let mut stock = crate::screener::tests::sample().stocks.remove(0);
    stock.name = "Apple Inc.".to_string();
    app.screen = Some(Screen {
        scope: Scope::Market,
        market: Some(MarketNote {
            days_loaded: 12,
            days_wanted: 268,
            left_out: 3_210,
            problem: Some("no answer".to_string()),
        }),
        stocks: vec![stock],
        ..Default::default()
    });
    let text = screen(&app, 160, 40);
    for part in [
        "WHOLE MARKET",
        "12 of the 268 trading days",
        "Apple Inc.",
        "0 rose, 1 fell",
        "3210 stocks",
        "PROBLEM: no answer",
        "sorted by DAY",
    ] {
        assert!(text.contains(part), "{part} missing from {text}");
    }
    // What is missing is asked for, shown, and then no longer asked for.
    app.screen.as_mut().unwrap().stocks[0].month = None;
    assert!(screen(&app, 160, 40).contains("..."));
    let row = app.screen_lacking.borrow()[0].clone();
    assert_eq!(row.0, "AAPL");
    let mut found = crate::screener::tests::sample().stocks.remove(0);
    (found.month, found.day) = (Some(77.7), Some(55.5));
    let detail = |stock| crate::screener::Detail {
        date: row.1,
        stock,
        at: std::time::Instant::now(),
    };
    app.screen_details
        .insert(row.0.clone(), detail(Some(found)));
    let text = screen(&app, 160, 40);
    assert!(
        text.contains("+77.7%") && !text.contains("+55.5%"),
        "{text}"
    );
    assert!(app.screen_lacking.borrow().is_empty());
    assert_eq!(app.tables()[0].rows.len(), 1);
    // The filter still goes by the market's own figures.
    app.set_screen(crate::screener::Filter::parse("month > 5").unwrap());
    assert!(app.screened().is_empty());
    app.screen_details.insert(row.0.clone(), detail(None));
    app.set_screen(crate::screener::Filter::default());
    assert!(screen(&app, 160, 40).contains("n/a"));
    app.switch_screen();
    assert!(app.screen_scope == Scope::Watchlist && app.screen.is_none());
}

/// The Screener as it is with the saved prices, and how long it takes:
/// `cargo test --release live_market_screen -- --ignored --nocapture`.
#[test]
#[ignore = "needs a filled market.db"]
fn live_market_screen() {
    use super::keymap::entries;
    let line = std::env::var("ROMINALS_TEST_SCREEN").unwrap_or_else(|_| "screen market".into());
    let mut app = loaded();
    app.active_tab = MainTab::Screener;
    app.set_screen(entries(&app, &line).remove(0).filter.unwrap());
    let began = std::time::Instant::now();
    app.screen = Some(crate::market::screen(app.screen_filter.days_needed()));
    let measured = began.elapsed();
    screen(&app, 150, 40);
    // The rows on screen, as the dashboard asks for them.
    let (ask, asked) = std::sync::mpsc::channel();
    ask.send(app.screen_lacking.borrow().clone()).unwrap();
    drop(ask);
    let found = std::cell::RefCell::new(Vec::new());
    crate::screener::run_details(
        &asked,
        |ticker| crate::api::yahoo::fetch_two_years(ticker).ok(),
        |ticker, detail| {
            found.borrow_mut().push((ticker, detail));
            true
        },
    );
    let details = found.into_inner();
    let failed = details.iter().filter(|(_, detail)| detail.stock.is_none());
    let failed: Vec<&String> = failed.map(|(ticker, _)| ticker).collect();
    println!(
        "{} rows from Yahoo in {:?}, nothing for {failed:?}",
        details.len(),
        began.elapsed() - measured
    );
    app.screen_details.extend(details);
    let began = std::time::Instant::now();
    println!("{}", screen(&app, 150, 40));
    println!("measured in {measured:?}, drawn in {:?}", began.elapsed());
}
