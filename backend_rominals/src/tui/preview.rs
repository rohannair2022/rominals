//! Writes screens as HTML, to look at them without an open market:
//! `ROMINALS_PREVIEW_DIR=dir cargo test preview_screens -- --ignored`.

use super::state::App;
use super::view::draw_ui;
use crate::api::yahoo::{Candle, CandleRange};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::style::{Color, Modifier};

pub(super) fn html(app: &App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| draw_ui(frame, app)).unwrap();
    let buffer = terminal.backend().buffer();
    let css = |color, default: &str| match color {
        Color::Rgb(r, g, b) => format!("rgb({r},{g},{b})"),
        _ => default.to_string(),
    };
    let mut html = String::from(
        "<meta charset=utf-8><body style='margin:0;background:#000'><pre style='margin:0;font:15px/18px Consolas'>",
    );
    for y in 0..height {
        for x in 0..width {
            let cell = &buffer[(x, y)];
            let weight = if cell.modifier.contains(Modifier::BOLD) {
                "bold"
            } else {
                "normal"
            };
            let (mut fg, mut bg) = (css(cell.fg, "#fff"), css(cell.bg, "#000"));
            if cell.modifier.contains(Modifier::REVERSED) {
                std::mem::swap(&mut fg, &mut bg);
            }
            let symbol = match cell.symbol() {
                "<" => "&lt;",
                "&" => "&amp;",
                symbol => symbol,
            };
            html += &format!(
                "<span style='color:{fg};background:{bg};font-weight:{weight}'>{symbol}</span>"
            );
        }
        html.push('\n');
    }
    html
}

/// Saves one screen at 80x24 and wide, when a folder is given.
pub(super) fn save(app: &App, name: &str) {
    let dir = std::env::var("ROMINALS_PREVIEW_DIR").expect("a folder");
    for (width, height) in [(80, 24), (190, 45)] {
        std::fs::write(
            format!("{dir}/{name}-{width}x{height}.html"),
            html(app, width, height),
        )
        .unwrap();
    }
}

/// A made-up year of trading days with volume.
fn year() -> Vec<Candle> {
    let price = |day: i64| {
        let day = day as f64;
        150.0 + day * 0.1 + (day / 17.0).sin() * 9.0 + (day * 1.9).sin() * 2.0
    };
    (0..365)
        .filter(|day| day % 7 < 5)
        .map(|day| {
            let (open, close) = (price(day), price(day + 1));
            Candle {
                timestamp: 1_767_623_400 + day * 86_400,
                open,
                high: open.max(close) + 1.0,
                low: open.min(close) - 1.0,
                close,
                volume: Some(2e7 + (day * 7_919 % 31) as f64 * 1e6),
            }
        })
        .collect()
}

#[test]
#[ignore = "writes files to look at"]
fn preview_screens() {
    use super::palette::Popup;
    let mut app = super::view::tests::trading(false);
    app.active_ticker = Some("AAPL".to_string());
    app.visit("NVDA");
    app.visit("AAPL");
    save(&app, "overview");
    let day = app.yahoo_candles.clone();
    app.yahoo_candles = year();
    app.yahoo_range = CandleRange::Year;
    save(&app, "overview_year");
    app.yahoo_candles = day;
    app.yahoo_range = CandleRange::Day;
    app.popup = Popup::Help { scroll: 0 };
    save(&app, "help");
    app.popup = Popup::Palette {
        query: "aapl t".to_string(),
        selected: 0,
    };
    save(&app, "palette");
    app.popup = Popup::Explain { selected: 1 };
    save(&app, "explain");
    app.popup = Popup::Health;
    save(&app, "health");
    app.popup = Popup::None;
    app.toggle(super::state::MainTab::Technical);
    save(&app, "technical");
    app.set_portfolio(Ok(crate::holdings::tests::sample()));
    app.toggle(super::state::MainTab::Portfolio);
    save(&app, "portfolio");
    app.set_portfolio(Ok(crate::holdings::tests::risky_sample()));
    save(&app, "portfolio_risk");
    app.popup = Popup::Risk { scroll: 0 };
    save(&app, "risk");
    app.popup = Popup::None;
    app.set_portfolio(Ok(crate::holdings::tests::sample()));
    app.toggle(super::state::MainTab::Journal);
    save(&app, "journal");
    let sample = super::valuation_tab::tests::sample();
    app.valuation = Some(("AAPL".to_string(), Ok(sample)));
    app.toggle(super::state::MainTab::Valuation);
    save(&app, "valuation");
    app.toggle(super::state::MainTab::Evidence);
    save(&app, "evidence");
    app.toggle(super::state::MainTab::Market);
    for name in ["blind", "light", "none"] {
        app.theme = app.theme.next();
        save(&app, &format!("theme_{name}"));
    }
}
