//! The Screener tab: the stocks of the watchlist, or of the whole market, that
//! match a filter line.

use super::datasets::wrap;
use super::state::App;
use super::theme::{self, AMBER, DIM, DOWN, VALUE, YELLOW};
use super::view::{dim, label, panel, rows};
use crate::market::{LEAST_PRICE, LEAST_TRADED};
use crate::screener::{Field, Scope, Screen, Stock};
use ratatui::Frame;
use ratatui::layout::{Constraint, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

const WARNING: &str = "A screen is a filter, not a forecast: it says what these stocks have done, \
not what they will do. Only the watchlist is looked at, each price in the stock's own currency.";
const MARKET_WARNING: &str = "A screen is a filter, not a forecast: it says what these stocks have \
done, not what they will do. US-listed company shares only, no funds. Prices are up to the last \
finished day before today, adjusted for splits but not dividends. Data: Massive, and Yahoo for the rows on screen.";
const HOW: &str = "CTRL+P, then SCREEN PRICE > 20 RSI < 40 MONTH > 5 BELOW200 SORT MONTH";
/// Room for the changes over a quarter and a year, and the 52-week high.
const WIDE: u16 = 104;
/// And for the companies' names.
const NAMED: u16 = 130;
const NAME_WIDTH: usize = 24;
/// Tickers to list before only counting them.
const MOST_NAMED: usize = 12;

/// `missing` says why there is no value: not known, or on its way.
fn cell(value: Option<f64>, width: usize, places: usize, missing: &str) -> Span<'static> {
    match value {
        Some(value) => Span::styled(format!("{value:>width$.places$}"), theme::fg(VALUE)),
        None => dim(format!("{missing:>width$}")),
    }
}

fn change(value: Option<f64>, missing: &str) -> Span<'static> {
    match value {
        Some(value) => Span::styled(format!("{value:>+8.1}%"), theme::signed(value)),
        None => dim(format!("{missing:>9}")),
    }
}

fn header(wide: bool, named: bool) -> Line<'static> {
    let mut text = format!("{:<9}", "");
    if named {
        text += &format!("{:<NAME_WIDTH$}", "COMPANY");
    }
    text += &format!("{:>10}{:>9}{:>9}", "PRICE", "DAY", "MONTH");
    if wide {
        text += &format!("{:>9}{:>9}{:>9}", "QUARTER", "YEAR", "VS HIGH");
    }
    text += &format!(
        "{:>6}{:>8}{:>9}{:>9}  {}",
        "RSI", "VOL", "VS 50D", "VS 200D", "TO"
    );
    Line::from(label(text))
}

fn stock_line(
    stock: &Stock,
    (wide, named): (bool, bool),
    loading: bool,
    selected: bool,
) -> Line<'static> {
    let missing = if loading { "..." } else { "n/a" };
    let mut spans = vec![Span::styled(
        format!("{:<9.9}", stock.ticker),
        theme::bold(AMBER),
    )];
    if named {
        let most = NAME_WIDTH - 1;
        spans.push(dim(format!(
            "{:<NAME_WIDTH$}",
            format!("{:.most$}", stock.name)
        )));
    }
    spans.extend([
        cell(stock.get(Field::Price), 10, 2, missing),
        change(stock.get(Field::Day), missing),
        change(stock.get(Field::Month), missing),
    ]);
    if wide {
        for field in [Field::Quarter, Field::Year, Field::High] {
            spans.push(change(stock.get(field), missing));
        }
    }
    spans.extend([
        cell(stock.get(Field::Rsi), 6, 1, missing),
        cell(stock.get(Field::Volume), 8, 1, missing),
        change(stock.gap_to_average(50), missing),
        change(stock.gap_to_average(200), missing),
        dim(format!("  {}", stock.date.format("%b %-d"))),
    ]);
    let line = Line::from(spans);
    if selected {
        Line::styled(line.to_string(), theme::block(AMBER))
    } else {
        line
    }
}

/// The first few, and how many more there are.
fn names(tickers: &[&str]) -> String {
    let shown = tickers[..tickers.len().min(MOST_NAMED)].join(", ");
    match tickers.len().saturating_sub(MOST_NAMED) {
        0 => shown,
        more => format!("{shown} and {more} more"),
    }
}

/// How far the market is loaded and how it did.
fn market_lines(screen: &Screen) -> Vec<(String, ratatui::style::Color)> {
    let Some(note) = &screen.market else {
        return Vec::new();
    };
    let mut lines = Vec::new();
    if let Some(problem) = &note.problem {
        lines.push((format!("PROBLEM: {problem}"), DOWN));
    }
    if note.days_loaded < note.days_wanted {
        lines.push((
            format!(
                "LOADING: {} of the {} trading days this filter needs, up to 4 a minute, once. The \
                 rows on screen get their other figures from Yahoo.",
                note.days_loaded, note.days_wanted
            ),
            YELLOW,
        ));
    }
    if !screen.stocks.is_empty() {
        let breadth = screen.breadth();
        let mut text = format!("BREADTH: {} rose, {} fell", breadth.rose, breadth.fell);
        for (days, share) in [50, 200].into_iter().zip(breadth.above) {
            if let Some(share) = share {
                text += &format!(", {share:.0}% above their {days}-day average");
            }
        }
        lines.push((text, VALUE));
        lines.push((
            format!(
                "Left out: {} stocks under ${LEAST_PRICE} or with less than ${LEAST_TRADED} \
                 million traded a day.",
                note.left_out
            ),
            DIM,
        ));
    }
    lines
}

/// What was looked at, and what is not known.
fn counts(app: &App, width: usize) -> Vec<Line<'static>> {
    let Some(screen) = &app.screen else {
        return vec![Line::from(dim("Working out the figures..."))];
    };
    let found = app.screen_filter.apply(&screen.stocks);
    let mut lines = Vec::new();
    let mut add = |text: String, color| {
        lines.extend(
            wrap(&text, width)
                .into_iter()
                .map(|line| Line::styled(line, theme::fg(color))),
        );
    };
    for (text, color) in market_lines(screen) {
        add(text, color);
    }
    let looked_at = screen.looked_at();
    if looked_at == 0 && screen.scope == Scope::Market {
        return lines;
    }
    if looked_at == 0 {
        add(
            "The watchlist is empty. Press + on a stock to add it.".to_string(),
            YELLOW,
        );
        return lines;
    }
    let lacking = screen.missing.len() + found.unknown.len();
    add(
        format!(
            "Looked at {looked_at}: {} match, {} fail, {lacking} lacked data.",
            found.passed.len(),
            looked_at - lacking - found.passed.len(),
        ),
        VALUE,
    );
    if !screen.missing.is_empty() {
        let tickers = screen.missing.iter().map(|(ticker, _)| ticker.as_str());
        let tickers: Vec<&str> = tickers.collect();
        add(format!("No usable prices: {}", names(&tickers)), YELLOW);
    }
    if !found.unknown.is_empty() {
        let tickers = found.unknown.iter().map(|stock| stock.ticker.as_str());
        let tickers: Vec<&str> = tickers.collect();
        add(
            format!("Lacking a figure the filter needs: {}", names(&tickers)),
            YELLOW,
        );
    }
    let saved = screen.stocks.iter().filter(|stock| stock.saved).count();
    if saved > 0 {
        add(
            format!("STALE: Yahoo gave no new prices for {saved}, saved ones are used"),
            DOWN,
        );
    }
    lines
}

pub(super) fn render_tab(frame: &mut Frame, app: &App, area: Rect) {
    let dates = app.screen.as_ref().and_then(|screen| screen.dates());
    let dates = dates.map_or_else(String::new, |(first, last)| {
        let last = last.format("%b %-d, %Y").to_string();
        if first.format("%b %-d, %Y").to_string() == last {
            format!("closing prices of {last} ")
        } else {
            format!("closing prices, {} to {last} ", first.format("%b %-d"))
        }
    });
    let market = app.screen_scope == Scope::Market;
    let (title, warning, switch) = if market {
        (
            "SCREENER: WHOLE MARKET",
            MARKET_WARNING,
            "← → for the watchlist",
        )
    } else {
        ("SCREENER: WATCHLIST", WARNING, "← → for the whole market")
    };
    let body = panel(frame, area, title, dim(dates).into());
    let width = usize::from(body.width);
    let filter = if app.screen_filter.is_empty() {
        "none, every stock is shown".to_string()
    } else {
        app.screen_filter.text()
    };
    let order = app.screen_filter.order().map(|(field, down)| {
        let way = if down { "high to low" } else { "low to high" };
        format!("; sorted by {}, {way}", field.name())
    });
    let filter = format!("{filter}{}", order.unwrap_or_default());
    let mut top: Vec<Line> = wrap(&filter, width.saturating_sub(8))
        .into_iter()
        .enumerate()
        .map(|(index, line)| {
            let name = if index == 0 { "FILTER  " } else { "        " };
            Line::from(vec![label(name), Span::styled(line, theme::bold(YELLOW))])
        })
        .collect();
    top.extend(counts(app, width));
    top.push(Line::default());
    let how = format!("{switch}. {HOW}");
    let bottom: Vec<Line> = [(how.as_str(), YELLOW), (warning, DIM)]
        .into_iter()
        .flat_map(|(text, color)| {
            let lines = wrap(text, width).into_iter();
            lines.map(move |line| Line::styled(line, theme::fg(color)))
        })
        .collect();
    let [above, table, below] = rows(
        body,
        [
            // A table of one row and its header stays on a small screen.
            Constraint::Length((top.len() as u16).min(body.height.saturating_sub(6))),
            Constraint::Min(2),
            Constraint::Length(bottom.len() as u16),
        ],
    );
    frame.render_widget(Paragraph::new(top), above);
    frame.render_widget(Paragraph::new(bottom), below);

    app.screen_lacking.borrow_mut().clear();
    let Some(screen) = &app.screen else { return };
    let found = app.screen_filter.apply(&screen.stocks).passed;
    if found.is_empty() {
        if !screen.stocks.is_empty() {
            frame.render_widget(Paragraph::new(dim("No stock matches.")), table);
        }
        return;
    }
    let wide = table.width >= WIDE;
    let selected = app.screen_selected.min(found.len() - 1);
    let height = usize::from(table.height).saturating_sub(1).max(1);
    let first = (selected + 1).saturating_sub(height);
    let named = market && table.width >= NAMED;
    let mut lines = vec![header(wide, named)];
    lines.extend(
        found
            .iter()
            .enumerate()
            .skip(first)
            .take(height)
            .map(|(index, stock)| {
                let stock = if market {
                    app.detailed(stock)
                } else {
                    (*stock).clone()
                };
                let loading = market && stock.lacks(wide) && app.wants_detail(&stock);
                if loading {
                    let row = (stock.ticker.clone(), stock.date, stock.price);
                    app.screen_lacking.borrow_mut().push(row);
                }
                stock_line(&stock, (wide, named), loading, index == selected)
            }),
    );
    frame.render_widget(Paragraph::new(lines), table);
}
