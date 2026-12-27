//! "What is this number?": every figure on the open tab with how it is worked
//! out, where it comes from, how old it is and how far to trust it.

use super::state::{App, MainTab};
use super::theme::{self, AMBER, VALUE, YELLOW};
use super::view::{dim, label, rows};
use crate::evalstats::{Signal, evidence_for};
use crate::quant::RANGE_DAYS;
use chrono::{Local, TimeZone, Utc};
use ratatui::Frame;
use ratatui::layout::{Constraint, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

pub(super) struct Item {
    pub(super) name: &'static str,
    /// `None` when it is missing, which is shown as n/a and never as zero.
    pub(super) value: Option<String>,
    pub(super) how: String,
    pub(super) source: &'static str,
    pub(super) age: String,
    pub(super) trust: String,
}

const YAHOO: &str = "Yahoo Finance chart data";
const YAHOO_DELAY: &str = "Some exchanges are delayed by 15 minutes or more; Yahoo doesn't say \
which in this data.";

/// How long ago, in words.
fn ago(at: i64, now: i64) -> String {
    let seconds = (now - at).max(0);
    let age = match seconds {
        0..=119 => format!("{seconds} seconds"),
        120..=7_199 => format!("{} minutes", seconds / 60),
        7_200..=172_799 => format!("{} hours", seconds / 3_600),
        _ => format!("{} days", seconds / 86_400),
    };
    let time = Local.timestamp_opt(at, 0).single();
    let time = time.map_or_else(String::new, |time| {
        time.format("%d %b %H:%M:%S").to_string()
    });
    format!("{time}, {age} ago")
}

fn price(value: Option<f64>) -> Option<String> {
    value.map(|value| format!("{value:.2}"))
}

fn grade(signal: Signal) -> String {
    let found = evidence_for(signal);
    if found.sample == 0 {
        return format!("{}: {}", found.grade.label(), found.note);
    }
    format!(
        "{}: {} ± {}{} on {} cases. Ctrl+X has the details.",
        found.grade.label(),
        found.effect,
        (found.error * 1.96 * 1000.0).round() / 1000.0,
        found.unit_text(),
        found.sample
    )
}

const RECORDED: &str = "A plain calculation, not a forecast.";

fn quote_items(app: &App, now: i64, items: &mut Vec<Item>) {
    let quote = app.quote.as_ref();
    let traded = quote.and_then(|quote| quote.regular_market_time);
    let age = match traded {
        Some(at) => format!("Last trade {}. {YAHOO_DELAY}", ago(at, now)),
        None => format!("Yahoo gave no time. {YAHOO_DELAY}"),
    };
    let currency = quote
        .and_then(|quote| quote.currency.clone())
        .unwrap_or_else(|| "an unknown currency".to_string());
    let mut add = |name, value, how: String| {
        items.push(Item {
            name,
            value,
            how,
            source: YAHOO,
            age: age.clone(),
            trust: "Reported by the exchange through Yahoo; not checked against a second source."
                .to_string(),
        });
    };
    add(
        "Price",
        price(quote.and_then(|quote| quote.regular_market_price)),
        format!("The last trade in regular hours, in {currency}."),
    );
    let change = quote.and_then(|quote| {
        crate::api::yahoo::percent_change(quote.regular_market_price, quote.chart_previous_close)
    });
    add(
        "Change",
        change.map(|change| format!("{change:+.2}%")),
        format!(
            "Price / {} - 1. That is the last close before the {} on the chart, so it changes \
             with the chart's range. Dividends are not counted.",
            price(quote.and_then(|quote| quote.chart_previous_close))
                .unwrap_or_else(|| "the earlier close".to_string()),
            app.yahoo_range.title_label().to_lowercase()
        ),
    );
    let candles_age = match app.yahoo_candles.last() {
        Some(last) => format!("Newest candle began {}.", ago(last.timestamp, now)),
        None => "No candles yet.".to_string(),
    };
    let mut add = |name, value, how: &str, trust: String| {
        items.push(Item {
            name,
            value,
            how: how.to_string(),
            source: "Worked out here from Yahoo's candles",
            age: candles_age.clone(),
            trust,
        });
    };
    add(
        "RSI",
        super::indicators::latest_rsi(&app.yahoo_candles).map(|rsi| format!("{rsi:.0}")),
        "Over 14 candles: 100 x average rise / (average rise + average fall), smoothed as Wilder \
         did. It uses the candles on screen, so it changes with the chart's range.",
        grade(Signal::Overbought),
    );
    add(
        "MACD",
        super::indicators::latest_macd(&app.yahoo_candles).map(|macd| format!("{:+.2}", macd.line)),
        "The 12-candle average of closes less the 26-candle one, both weighted towards newer \
         closes. Its signal line is a 9-candle average of it.",
        "Part of the TA verdict, which has no edge on daily candles.".to_string(),
    );
}

fn daily_items(app: &App, items: &mut Vec<Item>) {
    let Some(outlook) = &app.outlook else {
        return;
    };
    let mut add = |name, value: String, how: String, trust: String| {
        items.push(Item {
            name,
            value: Some(value),
            how,
            source: "Worked out here from up to 5 years of Yahoo's daily closes",
            age: "Finished days only, so today is not in it.".to_string(),
            trust,
        });
    };
    add(
        "Usual move",
        format!("±{:.1}%", outlook.usual_move),
        "Tomorrow's typical move from a GARCH(1,1) model: recent moves count more, and it \
         drifts back to the long-run level."
            .to_string(),
        "It is about size, never direction.".to_string(),
    );
    add(
        "5-day range",
        format!("{:.2} to {:.2}", outlook.range.0, outlook.range.1),
        format!(
            "5,000 made-up paths of {RANGE_DAYS} trading days with that model's moves; the range \
             leaves out the lowest and highest 5%."
        ),
        grade(Signal::Range),
    );
}

fn technical_items(app: &App, items: &mut Vec<Item>) {
    let Some(Ok(facts)) = &app.technical else {
        return;
    };
    let age = format!("Daily candles up to {}.", facts.last_bar);
    let mut add = |name, value, how: &str, trust: String| {
        items.push(Item {
            name,
            value,
            how: how.to_string(),
            source: "Worked out here from Yahoo's daily prices",
            age: age.clone(),
            trust,
        });
    };
    let chart = facts.bias.bias().trim_start_matches("CHART ").to_string();
    let signal = match facts.bias {
        crate::technical::Direction::Down => Signal::BiasWeak,
        _ => Signal::BiasStrong,
    };
    add(
        "Daily chart",
        Some(chart),
        "Points for the trend, swings, strength against SPY, MACD, volume and nearby levels, \
         added up. The weights are a judgement, not fitted.",
        grade(signal),
    );
    add(
        "ATR",
        price(Some(facts.atr)),
        "The average true range over 14 days: how far the price travels in a day, gaps \
         included.",
        RECORDED.to_string(),
    );
    add(
        "Volume",
        facts.volume.map(|volume| format!("{volume:.2}x")),
        "The last finished day's volume over the average of the 20 days before it.",
        RECORDED.to_string(),
    );
    if let Ok(setup) = &facts.setup {
        add(
            "Reward:risk",
            Some(format!("{:.2}", setup.reward)),
            "(target - entry) / (entry - stop). It says nothing about how likely either is.",
            grade(Signal::WeekLow),
        );
    }
}

fn forecast_items(app: &App, items: &mut Vec<Item>) {
    let Some(forecast) = &app.forecast else {
        return;
    };
    let range = forecast.combined_range();
    items.push(Item {
        name: "12-month estimate",
        value: range.map(|(low, high)| format!("{low:.2} to {high:.2}")),
        how: "7% a year, plus a part of the expected growth in earnings or sales and of the gap \
              to the stock's usual valuation, averaged with the analysts' targets. The width \
              comes from how much the stock usually moves in a year."
            .to_string(),
        source: "Finnhub and FMP estimates, Yahoo prices",
        age: "When the stock was loaded; analysts' targets can be months old.".to_string(),
        trust: format!(
            "{}. {}",
            forecast.validation.label().to_uppercase(),
            forecast.validation.reason()
        ),
    });
}

fn portfolio_items(app: &App, now: i64, items: &mut Vec<Item>) {
    let Some(Ok(report)) = &app.portfolio else {
        return;
    };
    let age = format!("Priced {}. {YAHOO_DELAY}", ago(report.at, now));
    for total in &report.totals {
        let mut add = |name, value, how: String| {
            items.push(Item {
                name,
                value,
                how: format!("In {}. {how}", total.currency),
                source: "Your recorded trades, with Yahoo's prices and exchange rates",
                age: age.clone(),
                trust: "Only as right as the trades you typed. Dividends and cash are not \
                        counted."
                    .to_string(),
            });
        };
        let percent = |rate: f64| format!("{:+.1}%", rate * 100.0);
        add(
            "Not yet taken",
            total
                .value
                .zip(total.cost)
                .map(|(value, cost)| super::portfolio_tab::money(value - cost)),
            "Value now less average cost, fees included, each purchase at its own day's exchange \
             rate."
                .to_string(),
        );
        add(
            "Time-weighted",
            total.time_weighted.map(|rate| percent(rate.total)),
            "Each day's return multiplied together, with the day split at every trade. Adding \
             money doesn't change it, so it can be compared with SPY."
                .to_string(),
        );
        add(
            "Money-weighted",
            total.money_weighted.ok().map(|rate| percent(rate.total)),
            "The one rate at which all your payments grow to today's value. Buying more before \
             a fall lowers it."
                .to_string(),
        );
    }
}

/// The open tab's figures, those everyone sees first.
pub(super) fn items(app: &App) -> Vec<Item> {
    let now = Utc::now().timestamp();
    let mut items = Vec::new();
    match app.active_tab {
        MainTab::Portfolio | MainTab::Journal => portfolio_items(app, now, &mut items),
        MainTab::Technical => technical_items(app, &mut items),
        MainTab::Summary => forecast_items(app, &mut items),
        _ => {}
    }
    quote_items(app, now, &mut items);
    if app.active_tab == MainTab::Market {
        daily_items(app, &mut items);
        technical_items(app, &mut items);
        forecast_items(app, &mut items);
    }
    items
}

/// Draws the list with the chosen figure explained under it.
pub(super) fn render(frame: &mut Frame, app: &App, area: Rect, selected: usize) {
    let items = items(app);
    let selected = selected.min(items.len().saturating_sub(1));
    let width = usize::from(area.width);
    let detail: Vec<Line> = items.get(selected).map_or_else(Vec::new, |item| {
        let parts = [
            ("How", item.how.as_str(), VALUE),
            ("Source", item.source, VALUE),
            ("Age", item.age.as_str(), VALUE),
            ("Trust", item.trust.as_str(), YELLOW),
        ];
        parts
            .into_iter()
            .flat_map(|(name, text, color)| {
                super::datasets::wrap(text, width.saturating_sub(8))
                    .into_iter()
                    .enumerate()
                    .map(move |(index, line)| {
                        let name = if index == 0 { name } else { "" };
                        Line::from(vec![
                            label(format!("{name:<8}")),
                            Span::styled(line, theme::fg(color)),
                        ])
                    })
            })
            .collect()
    });
    let below = (detail.len() as u16 + 1).min(area.height.saturating_sub(3));
    let [list, detail_area] = rows(area, [Constraint::Min(1), Constraint::Length(below)]);
    let height = usize::from(list.height).max(1);
    let first = (selected + 1).saturating_sub(height);
    let lines: Vec<Line> = items
        .iter()
        .enumerate()
        .skip(first)
        .take(height)
        .map(|(index, item)| {
            let value = item.value.clone().unwrap_or_else(|| "n/a".to_string());
            let text = format!("{:<20}{value:>24}", item.name);
            if index == selected {
                Line::styled(format!("{text:<width$}"), theme::block(AMBER))
            } else {
                Line::styled(text, theme::fg(VALUE))
            }
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), list);
    let mut detail = detail;
    detail.insert(0, Line::from(dim("─".repeat(width))));
    frame.render_widget(Paragraph::new(detail), detail_area);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_figure_says_how_where_from_how_old_and_how_far_to_trust_it() {
        let mut app = super::super::view::tests::trading(false);
        app.forecast = Some(crate::forecast::tests::sample());
        app.set_portfolio(Ok(crate::holdings::tests::sample()));
        let mut seen = 0;
        for tab in [
            MainTab::Market,
            MainTab::Portfolio,
            MainTab::Technical,
            MainTab::Summary,
            MainTab::Radar,
        ] {
            app.active_tab = tab;
            for item in items(&app) {
                seen += 1;
                for text in [&item.how, item.source, &item.age, &item.trust] {
                    assert!(text.len() > 10, "{tab:?} {}", item.name);
                }
            }
        }
        assert!(seen > 20);
        // Without data nothing is made up.
        for item in items(&App::default()) {
            assert_eq!(item.value, None, "{}", item.name);
        }
    }

    #[test]
    fn ages_are_told_in_the_largest_sensible_unit() {
        for (seconds, text) in [
            (5, "5 seconds ago"),
            (600, "10 minutes ago"),
            (3 * 3_600, "3 hours ago"),
            (5 * 86_400, "5 days ago"),
            (-30, "0 seconds ago"),
        ] {
            assert!(ago(1_000_000 - seconds, 1_000_000).ends_with(text));
        }
    }
}
