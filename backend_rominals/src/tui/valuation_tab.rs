//! The Valuation tab: what today's price needs the company to do, three cases,
//! and the assumptions behind them. Everything is worked out in
//! `valuation_report`; this only prints it.

use super::datasets::wrap;
use super::state::{App, MainTab};
use super::theme::{self, AMBER, VALUE, YELLOW};
use super::view::{dim, label, panel, scroll_position, value};
use crate::api::edgar;
use crate::api::yahoo::{self, Meta};
use crate::risk;
use crate::valuation::Kind;
use crate::valuation_report::{self, CaseTable, Implied, Market, Multiple, Report, Unit, show};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use std::collections::HashMap;

const BENCHMARK: &str = "SPY";
/// Two years: long enough to be steady, short enough to be the same company.
const BETA_DAYS: usize = 504;

/// A report, and how old the accounts in it are.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Valued {
    pub(crate) report: Report,
    pub(crate) age_seconds: i64,
    pub(crate) stale_because: Option<String>,
}

/// Blocks on the network the first time each day, so never on the drawing thread.
pub(super) fn load(ticker: &str, meta: &Meta) -> Result<Valued, String> {
    let instrument = meta.instrument_type.as_deref().unwrap_or_default();
    let name = meta
        .long_name
        .as_deref()
        .or(meta.short_name.as_deref())
        .unwrap_or(ticker);
    let kind = Kind::new(instrument, None, name);
    match kind {
        Kind::Fund => {
            return Err(format!(
                "{ticker} is a fund. It has no sales or margins of its own, so a cash flow \
                 valuation would be meaningless."
            ));
        }
        Kind::LeveragedFund => {
            return Err(format!(
                "{ticker} is a leveraged or inverse fund. It resets every day, so over weeks it \
                 drifts away from its multiple of the index and loses in choppy markets. It has \
                 no value of its own to work out."
            ));
        }
        _ => {}
    }
    if meta.stale_seconds.is_some() {
        return Err("Yahoo gives no price now, and an old one would mislead.".to_string());
    }
    let price = meta
        .regular_market_price
        .ok_or("There is no price to value it against.")?;
    let saved = edgar::company_facts(ticker).map_err(|why| format!("No accounts: {why}."))?;
    let history = yahoo::fetch_daily_history(ticker).map_err(|err| err.to_string())?;
    let closes: Vec<_> = history
        .bars
        .iter()
        .map(|bar| (bar.date, bar.candle.close))
        .collect();
    let market = yahoo::fetch_daily_history(BENCHMARK).ok();
    let beta = market.and_then(|market| beta(&history, &market));
    let report = valuation_report::build(
        &saved.facts,
        &Market {
            kind,
            industry: None,
            today: history.today,
            price,
            currency: meta.currency.as_deref(),
            closes: &closes,
            splits: history.splits.as_deref(),
            shares: None,
            beta,
            risk_free: None,
        },
    );
    Ok(Valued {
        report,
        age_seconds: saved.age_seconds,
        stale_because: saved.stale_because,
    })
}

/// Against SPY over the days both traded, pulled a third of the way to 1 as
/// measured betas drift there (Blume 1971): a raw one near zero would make a
/// steady company look worth almost anything.
fn beta(own: &yahoo::DailyHistory, market: &yahoo::DailyHistory) -> Option<f64> {
    let other: HashMap<_, _> = market
        .bars
        .iter()
        .map(|bar| (bar.date, bar.candle.close))
        .collect();
    let mut closes: Vec<(f64, f64)> = own
        .bars
        .iter()
        .filter_map(|bar| Some((bar.candle.close, *other.get(&bar.date)?)))
        .collect();
    closes.drain(..closes.len().saturating_sub(BETA_DAYS + 1));
    let (own, market): (Vec<f64>, Vec<f64>) = closes
        .windows(2)
        .map(|pair| (pair[1].0 / pair[0].0 - 1.0, pair[1].1 / pair[0].1 - 1.0))
        .unzip();
    let found = risk::beta(&own, &market).ok()?;
    Some(found.beta * 2.0 / 3.0 + 1.0 / 3.0)
}

fn heading(text: &str) -> Line<'static> {
    Line::styled(text.to_string(), theme::bold(AMBER))
}

fn paragraph(text: &str, color: ratatui::style::Color, width: usize) -> Vec<Line<'static>> {
    wrap(text, width)
        .into_iter()
        .map(|line| Line::styled(line, theme::fg(color)))
        .collect()
}

fn percent(share: f64) -> String {
    show(share, Unit::Percent)
}

fn implied_lines(implied: &Implied, width: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    match &implied.value {
        Ok(found) => {
            let mut spans = vec![
                label(format!("{:<26}", implied.name)),
                Span::styled(format!("{:>8}", percent(*found)), theme::bold(VALUE)),
            ];
            if let (Some(low), Some(high)) = (implied.cheaper_capital, implied.dearer_capital) {
                spans.push(dim(format!(
                    "  {} to {} if capital is 1 point off",
                    percent(low),
                    percent(high)
                )));
            }
            lines.push(Line::from(spans));
            lines.extend(paragraph(&implied.meaning, VALUE, width));
        }
        Err(reason) => {
            lines.push(Line::from(vec![
                label(format!("{:<26}", implied.name)),
                dim(format!("{:>8}", "n/a")),
            ]));
            lines.extend(paragraph(reason, YELLOW, width));
        }
    }
    let history: Vec<String> = implied
        .history
        .iter()
        .map(|(years, past)| {
            let past = past
                .as_ref()
                .map_or("n/a".to_string(), |past| percent(*past));
            format!("{years} years {past}")
        })
        .collect();
    if !history.is_empty() {
        lines.push(Line::from(dim(format!(
            "Its own past: {}",
            history.join(", ")
        ))));
    }
    lines
}

fn case_lines(table: &CaseTable) -> Vec<Line<'static>> {
    let mut lines = vec![Line::from(label(format!(
        "{:<6}{:>12}{:>10}{:>9}{:>9}{:>9}{:>12}",
        "CASE", "PER SHARE", "TO PRICE", "GROWTH", "MARGIN", "CAPITAL", "LATE VALUE"
    )))];
    for case in &table.cases {
        lines.push(Line::from(vec![
            Span::styled(
                format!("{:<6}", case.name.to_uppercase()),
                theme::bold(AMBER),
            ),
            value(format!("{:>12.2}", case.per_share)),
            Span::styled(
                format!("{:>+9.0}%", case.against_price * 100.0),
                theme::signed(case.against_price),
            ),
            value(format!("{:>9}", percent(case.growth))),
            value(format!("{:>9}", percent(case.margin))),
            value(format!("{:>9}", percent(case.cost_of_capital))),
            dim(format!("{:>11.0}%", case.last_stage_share * 100.0)),
        ]));
    }
    lines.push(Line::default());
    let grid = &table.grid;
    let mut head = format!("{:<16}", "GROWTH / CAPITAL");
    for cost in &grid.cost_of_capital {
        head += &format!("{:>10}", percent(*cost));
    }
    lines.push(Line::from(label(head)));
    for (growth, cells) in grid.growth.iter().zip(&grid.values) {
        let mut spans = vec![label(format!("{:<16}", percent(*growth)))];
        for cell in cells {
            spans.push(match cell {
                Ok(worth) => value(format!("{worth:>10.2}")),
                Err(_) => dim(format!("{:>10}", "n/a")),
            });
        }
        lines.push(Line::from(spans));
    }
    lines
}

fn multiple_lines(multiple: &Multiple, width: usize) -> Vec<Line<'static>> {
    let line = &multiple.line;
    let mut spans = vec![
        label(format!("{:<21}", line.name)),
        value(format!(
            "{:>9}",
            line.value
                .as_ref()
                .map_or("n/a".to_string(), |now| show(*now, line.unit))
        )),
    ];
    let note = match (&line.value, &multiple.past) {
        (Err(reason), _) => reason.clone(),
        (_, Ok(past)) => {
            let rank = past.below_now.map_or(String::new(), |below| {
                format!(", higher than {:.0}% of them", below * 100.0)
            });
            format!(
                "past {} to {}, middle {} ({} filings{rank})",
                show(past.low, line.unit),
                show(past.high, line.unit),
                show(past.median, line.unit),
                past.count
            )
        }
        (_, Err(reason)) => format!("no past: {reason}"),
    };
    let mut parts = wrap(&note, width.saturating_sub(32)).into_iter();
    spans.push(dim(format!("  {}", parts.next().unwrap_or_default())));
    let mut lines = vec![Line::from(spans)];
    lines.extend(parts.map(|part| Line::from(dim(format!("{:32}{part}", "")))));
    lines
}

fn lines(valued: &Valued, width: usize) -> Vec<Line<'static>> {
    let report = &valued.report;
    let mut lines = Vec::new();
    if report.made_up {
        lines.extend(paragraph(
            "MADE-UP EXAMPLE: no such company exists.",
            YELLOW,
            width,
        ));
    }
    if let Some(why) = &valued.stale_because {
        let days = valued.age_seconds / 86_400;
        let text = format!("STALE: these accounts were fetched {days} days ago, as {why}.");
        lines.extend(paragraph(&text, YELLOW, width));
    }
    lines.push(heading("WHAT TODAY'S PRICE NEEDS"));
    for implied in &report.implied {
        lines.extend(implied_lines(implied, width));
    }
    lines.push(Line::default());
    lines.push(heading("THREE CASES, NOT A TARGET"));
    let caution = "They follow from the assumptions below and were never tested as a forecast. \
                   LATE VALUE is the part of the worth that comes after the forecast years.";
    match &report.cases {
        Ok(table) => {
            lines.extend(case_lines(table));
            lines.extend(wrap(caution, width).into_iter().map(|l| Line::from(dim(l))));
        }
        Err(reason) => lines.extend(paragraph(reason, YELLOW, width)),
    }
    lines.push(Line::default());
    lines.push(heading("MULTIPLES AGAINST ITS OWN PAST"));
    for multiple in &report.multiples {
        lines.extend(multiple_lines(multiple, width));
    }
    lines.push(Line::default());
    lines.push(heading("QUALITY AND DEBT"));
    for line in &report.quality {
        let shown = match &line.value {
            Ok(found) => show(*found, line.unit),
            Err(_) => "n/a".to_string(),
        };
        let note = line.value.as_ref().err().unwrap_or(&line.meaning);
        let mut parts = wrap(note, width.saturating_sub(36)).into_iter();
        lines.push(Line::from(vec![
            label(format!("{:<24}", line.name)),
            value(format!("{shown:>10}")),
            dim(format!("  {}", parts.next().unwrap_or_default())),
        ]));
        lines.extend(parts.map(|part| Line::from(dim(format!("{:36}{part}", "")))));
    }
    lines.push(Line::default());
    lines.push(heading("WHAT WAS ASSUMED"));
    for assumed in &report.assumptions {
        let mut parts = wrap(&assumed.from, width.saturating_sub(36)).into_iter();
        lines.push(Line::from(vec![
            label(format!("{:<24}", assumed.name)),
            value(format!("{:>10}", show(assumed.value, assumed.unit))),
            dim(format!("  {}", parts.next().unwrap_or_default())),
        ]));
        lines.extend(parts.map(|part| Line::from(dim(format!("{:36}{part}", "")))));
    }
    if !report.notes.is_empty() {
        lines.push(Line::default());
        lines.push(heading("BEFORE TRUSTING IT"));
        for note in &report.notes {
            lines.extend(paragraph(&format!("- {note}"), VALUE, width));
        }
    }
    lines
}

pub(super) fn render_tab(frame: &mut Frame, app: &App, area: Rect) {
    let width = usize::from(area.width.saturating_sub(2));
    let ticker = app.active_ticker.as_deref();
    let ready = app
        .valuation
        .as_ref()
        .filter(|(of, _)| Some(of.as_str()) == ticker);
    let mut source = String::new();
    let lines = match (ticker, ready) {
        (None, _) => vec![Line::from(dim("Type a ticker first"))],
        (_, None) => vec![Line::from(dim(
            "Reading the company's accounts. The first time each day takes some seconds...",
        ))],
        (_, Some((_, Err(why)))) => paragraph(why, YELLOW, width),
        (_, Some((_, Ok(valued)))) => {
            if let Some(newest) = valued.report.newest {
                source = format!(
                    "SEC accounts to {}, filed {} ",
                    newest.period_end, newest.filed
                );
            }
            lines(valued, width)
        }
    };
    let height = area.height.saturating_sub(1);
    let (scroll, hint) = scroll_position(app, app.valuation_scroll, lines.len(), height);
    let title = match ready {
        Some((_, Ok(valued))) if width >= 90 => format!("VALUATION  {}", valued.report.company),
        _ => "VALUATION".to_string(),
    };
    let body = panel(frame, area, &title, dim(format!("{hint}{source}")).into());
    frame.render_widget(Paragraph::new(lines).scroll((scroll, 0)), body);
}

/// The stock whose accounts are to be read next, if the tab is open.
pub(super) fn wanted(app: &App) -> Option<(String, Meta)> {
    let ticker = app.active_ticker.as_ref()?;
    let ready = app.valuation.as_ref().is_some_and(|(of, _)| of == ticker);
    let asked = app.valuation_asked.as_ref() == Some(ticker);
    if app.active_tab != MainTab::Valuation || ready || asked {
        return None;
    }
    let meta = app.quote.as_ref()?;
    Some((ticker.clone(), meta.clone()))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(crate) fn sample() -> Valued {
        Valued {
            report: valuation_report::sample(),
            age_seconds: 3 * 86_400,
            stale_because: Some("the SEC answered 503".to_string()),
        }
    }

    #[test]
    fn the_screen_fits_and_says_what_is_assumed_and_missing() {
        for width in [78, 150] {
            let lines = lines(&sample(), width);
            for line in &lines {
                assert!(line.width() <= width.max(78), "{} {line}", line.width());
            }
            let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
            for part in [
                "MADE-UP",
                "STALE",
                "NOT A TARGET",
                "BEAR",
                "BULL",
                "WHAT WAS ASSUMED",
            ] {
                assert!(text.contains(part), "{part}");
            }
        }
    }

    #[test]
    fn funds_are_declined_before_anything_is_fetched() {
        let of = |instrument: &str, name: &str| {
            let meta = Meta {
                instrument_type: Some(instrument.to_string()),
                long_name: Some(name.to_string()),
                ..Default::default()
            };
            load("X", &meta).unwrap_err()
        };
        assert!(of("ETF", "SPDR S&P 500 ETF Trust").contains("is a fund"));
        assert!(of("ETF", "ProShares UltraPro QQQ").contains("resets every day"));
        assert!(of("EQUITY", "Some Company").contains("no price"));
    }

    #[test]
    fn accounts_are_asked_for_once_and_only_on_the_tab() {
        let mut app = App {
            active_ticker: Some("AAPL".to_string()),
            quote: Some(Meta::default()),
            ..Default::default()
        };
        assert!(wanted(&app).is_none());
        app.active_tab = MainTab::Valuation;
        assert_eq!(wanted(&app).unwrap().0, "AAPL");
        app.valuation_asked = Some("AAPL".to_string());
        assert!(wanted(&app).is_none());
        app.active_ticker = Some("MSFT".to_string());
        assert!(wanted(&app).is_some());
    }
}
