//! The Portfolio tab: what is held, what it is worth and how it did.

use super::datasets::wrap;
use super::risk_view;
use super::state::App;
use super::theme::{self, AMBER, VALUE, YELLOW};
use super::view::{dim, label, panel, rows, value};
use crate::holdings::{Report, Row, Total};
use crate::portfolio::Rate;
use chrono::{Local, TimeZone};
use ratatui::Frame;
use ratatui::layout::{Constraint, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

const HOW_TO_ADD: &str = "Nothing recorded. Press Ctrl+P and type a trade you have made, such as \
BUY 10 AAPL 190.50 or SELL 5 RY.TO 151 FEE 9.99 2026-12-01. This only writes it down on this \
computer: Rominals can't place orders.";

/// With thousands separators: 1,234,567.89.
pub(super) fn money(amount: f64) -> String {
    let text = format!("{:.2}", amount.abs());
    let (whole, cents) = text.split_once('.').unwrap_or((&text, "00"));
    let mut out = String::new();
    for (index, digit) in whole.chars().enumerate() {
        if index > 0 && (whole.len() - index) % 3 == 0 {
            out.push(',');
        }
        out.push(digit);
    }
    let sign = if amount < 0.0 && text != "0.00" {
        "-"
    } else {
        ""
    };
    format!("{sign}{out}.{cents}")
}

fn signed_money(amount: f64) -> String {
    let text = money(amount);
    if amount > 0.0 && text != "0.00" {
        format!("+{text}")
    } else {
        text
    }
}

fn cell(text: Option<String>, width: usize) -> String {
    format!("{:>width$}", text.unwrap_or_else(|| "n/a".to_string()))
}

fn signed_cell(number: Option<f64>, width: usize, show: fn(f64) -> String) -> Span<'static> {
    match number {
        Some(number) => Span::styled(cell(Some(show(number)), width), theme::signed(number)),
        None => dim(cell(None, width)),
    }
}

fn percent(share: f64) -> String {
    format!("{:+.1}%", share * 100.0)
}

fn count(shares: f64) -> String {
    let text = format!("{shares:.4}");
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// Average cost and value make way on a narrow screen.
fn position_line(row: &Row, wide: bool) -> Line<'static> {
    let position = &row.position;
    let price = row.price.as_ref();
    let now = price.map(|price| price.now);
    let day = price.and_then(|price| price.day_percent);
    let mut spans = vec![
        Span::styled(format!("{:<9}", position.ticker), theme::bold(AMBER)),
        value(cell(Some(count(position.shares)), 10)),
        value(cell(position.average_cost().map(money), 12)),
        value(cell(now.map(money), 12)),
        signed_cell(day, 8, |day| format!("{day:+.1}%")),
        value(cell(now.map(|now| money(now * position.shares)), 14)),
        signed_cell(now.map(|now| position.gain(now)), 14, signed_money),
        signed_cell(now.and_then(|now| position.gain_share(now)), 9, percent),
        value(cell(row.weight.map(|w| format!("{:.1}%", w * 100.0)), 8)),
        dim(format!("  {}", position.currency)),
    ];
    if !wide {
        spans.remove(5);
        spans.remove(2);
    }
    Line::from(spans)
}

fn rate_text(rate: &Rate) -> String {
    match rate.yearly {
        Some(yearly) => format!("{} ({} a year)", percent(rate.total), percent(yearly)),
        None => format!("{} in {} days", percent(rate.total), rate.days),
    }
}

fn total_lines(total: &Total, width: usize) -> Vec<Line<'static>> {
    let gain = total
        .value
        .zip(total.cost)
        .map(|(value, cost)| value - cost);
    let rate = |rate: Option<&Rate>| match rate {
        Some(rate) => Span::styled(rate_text(rate), theme::signed(rate.total)),
        None => dim("n/a"),
    };
    let ahead = total
        .time_weighted
        .zip(total.market)
        .map(|(own, market)| own.total - market);
    let mut lines = vec![
        Line::from(vec![
            Span::styled(format!("IN {:<5}", total.currency), theme::bold(AMBER)),
            value(cell(total.value.map(money), 21)),
        ]),
        Line::from(vec![
            label(format!("{:<15}", "Not yet taken")),
            signed_cell(gain, 14, signed_money),
        ]),
        Line::from(vec![
            label(format!("{:<15}", "Taken")),
            signed_cell(total.realised, 14, signed_money),
        ]),
        Line::from(vec![
            label(format!("{:<15}", "Time-weighted")),
            rate(total.time_weighted.as_ref()),
        ]),
        Line::from(vec![
            label(format!("{:<15}", "SPY, same days")),
            match total.market {
                Some(market) => Span::styled(percent(market), theme::signed(market)),
                None => dim("n/a"),
            },
            match ahead {
                Some(ahead) => value(format!("  you {:+.1}", ahead * 100.0)),
                None => dim(""),
            },
        ]),
        Line::from(vec![
            label(format!("{:<15}", "Money-weighted")),
            match &total.money_weighted {
                Ok(money) => rate(Some(money)),
                Err(why) => dim(format!("n/a: {why}")),
            },
        ]),
    ];
    for line in &mut lines {
        if line.width() > width {
            *line = Line::from(value(
                line.to_string().chars().take(width).collect::<String>(),
            ));
        }
    }
    lines
}

fn notes(report: &Report, width: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut add = |text: String, color| {
        lines.extend(
            wrap(&text, width)
                .into_iter()
                .map(|line| Line::styled(line, theme::fg(color))),
        );
    };
    for problem in &report.problems {
        add(format!("! {problem}"), YELLOW);
    }
    if let Some(spread) = &report.concentration {
        add(
            format!(
                "Largest: {} at {:.0}%. As spread out as {:.1} equal positions.",
                spread.largest,
                spread.largest_share * 100.0,
                spread.effective
            ),
            VALUE,
        );
    }
    lines
}

pub(super) fn render_tab(frame: &mut Frame, app: &App, area: Rect) {
    let report = match &app.portfolio {
        Some(Ok(report)) => report,
        other => {
            let body = panel(frame, area, "PORTFOLIO", Line::default());
            let line = match other {
                Some(Err(problem)) => Line::styled(problem.clone(), theme::fg(theme::DOWN)),
                _ => Line::from(dim("Loading...")),
            };
            frame.render_widget(Paragraph::new(line), body);
            return;
        }
    };
    let time = Local.timestamp_opt(report.at, 0).single();
    let time = time.map_or_else(String::new, |time| time.format("%H:%M:%S").to_string());
    if report.trades.is_empty() {
        let body = panel(frame, area, "PORTFOLIO", dim("CTRL+P to add ").into());
        let lines: Vec<Line> = wrap(HOW_TO_ADD, body.width.into())
            .into_iter()
            .map(|line| Line::from(dim(line)))
            .collect();
        frame.render_widget(Paragraph::new(lines), body);
        return;
    }

    let wide = area.width >= 106;
    let halves = area.width >= 78;
    let list = report.rows.len() as u16 + 2;
    let [top, middle, bottom] = rows(
        area,
        [
            Constraint::Length(list.clamp(3, (area.height / 2).max(3))),
            Constraint::Length(if halves { 7 } else { 14 }),
            Constraint::Min(0),
        ],
    );
    let body = panel(
        frame,
        top,
        &format!("PORTFOLIO  {} HELD", report.rows.len()),
        dim(format!("YAHOO {time}  may be delayed ")).into(),
    );
    let heads = if wide {
        format!(
            "{:<9}{:>10}{:>12}{:>12}{:>8}{:>14}{:>14}{:>9}{:>8}",
            "TICKER", "SHARES", "AVG COST", "PRICE", "TODAY", "VALUE", "GAIN", "GAIN %", "WEIGHT"
        )
    } else {
        format!(
            "{:<9}{:>10}{:>12}{:>8}{:>14}{:>9}{:>8}",
            "TICKER", "SHARES", "PRICE", "TODAY", "GAIN", "GAIN %", "WEIGHT"
        )
    };
    let mut lines = vec![Line::from(label(heads))];
    lines.extend(report.rows.iter().map(|row| position_line(row, wide)));
    if usize::from(body.height) < lines.len() && body.height > 1 {
        let hidden = lines.len() - usize::from(body.height) + 1;
        lines.truncate(usize::from(body.height) - 1);
        lines.push(Line::from(dim(format!(
            "{hidden} more: make the window taller"
        ))));
    }
    frame.render_widget(Paragraph::new(lines), body);

    let to = report
        .returns_to
        .map_or_else(String::new, |day| format!("returns to {day}, "));
    let body = panel(
        frame,
        middle,
        "TOTALS",
        dim(format!("{to}dividends left out on both sides ")).into(),
    );
    let halves: [Rect; 2] = if halves {
        ratatui::layout::Layout::horizontal([Constraint::Fill(1), Constraint::Fill(1)])
            .spacing(2)
            .areas(body)
    } else {
        rows(body, [Constraint::Length(7), Constraint::Min(0)])
    };
    for (total, half) in report.totals.iter().zip(halves) {
        frame.render_widget(Paragraph::new(total_lines(total, half.width.into())), half);
    }

    // With room for it, the risk is beside the trades; else it is one word away.
    let bottom = if wide && bottom.height >= 12 {
        let [left, right] =
            ratatui::layout::Layout::horizontal([Constraint::Fill(1), Constraint::Fill(1)])
                .spacing(1)
                .areas(bottom);
        let body = panel(
            frame,
            right,
            "RISK",
            dim("CTRL+P RISK for all of it ").into(),
        );
        let lines = risk_view::lines(app, body.width.into());
        frame.render_widget(Paragraph::new(lines), body);
        left
    } else {
        bottom
    };
    let body = panel(
        frame,
        bottom,
        "TRADES RECORDED",
        dim("↑↓ choose  DEL twice removes  CTRL+P adds ").into(),
    );
    let mut lines = notes(report, body.width.into());
    let room = usize::from(body.height).saturating_sub(lines.len()).max(1);
    let first = (app.trade_selected + 1).saturating_sub(room);
    for (index, trade) in report.trades.iter().enumerate().skip(first).take(room) {
        let side = if trade.shares > 0.0 { "BUY " } else { "SELL" };
        let mut text = format!(
            "{}  {side} {:>10}  {:<9} at {:>12} {}",
            trade.day,
            count(trade.shares.abs()),
            trade.ticker,
            money(trade.price),
            trade.currency
        );
        if trade.fee > 0.0 {
            text += &format!("  fee {}", money(trade.fee));
        }
        if app.trade_to_remove == Some(trade.id) {
            // In front, where a narrow panel can't cut it off.
            text = format!("DEL again to remove  {text}");
        }
        let style = if index == app.trade_selected {
            theme::fg(VALUE).bg(theme::PANEL_BAR)
        } else {
            theme::fg(VALUE)
        };
        lines.push(Line::styled(text, style));
    }
    frame.render_widget(Paragraph::new(lines), body);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn money_is_grouped_and_never_minus_zero() {
        for (amount, text) in [
            (0.0, "0.00"),
            (-0.001, "0.00"),
            (999.995, "1,000.00"),
            (1234567.891, "1,234,567.89"),
            (-1000.0, "-1,000.00"),
        ] {
            assert_eq!(money(amount), text);
        }
        assert_eq!(signed_money(5.0), "+5.00");
        assert_eq!(signed_money(0.001), "0.00");
        assert_eq!(count(10.0), "10");
        assert_eq!(count(0.12345), "0.1235");
        assert_eq!(count(100.5), "100.5");
    }
}
