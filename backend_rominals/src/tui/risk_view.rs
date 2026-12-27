//! The risk of the holdings, and what a trade that was only tried would do to it.

use super::datasets::wrap;
use super::state::App;
use super::theme::{self, AMBER, VALUE, YELLOW};
use super::view::{dim, label, value};
use crate::exposure::{Exposure, WhatIf};
use ratatui::text::{Line, Span};

fn percent(share: f64) -> String {
    format!("{:.1}%", share * 100.0)
}

fn after_line(name: &str, before: Option<String>, after: String) -> Line<'static> {
    let before = before.unwrap_or_else(|| "n/a".to_string());
    Line::from(vec![
        label(format!("{name:<22}")),
        value(format!("{before:>9}")),
        dim("  to "),
        value(format!("{after:>9}")),
    ])
}

fn what_if_lines(tried: &WhatIf, now: Option<&Exposure>, width: usize) -> Vec<Line<'static>> {
    let trade = &tried.trade;
    let side = if trade.shares > 0.0 { "BUY" } else { "SELL" };
    let mut lines = vec![Line::from(vec![
        Span::styled(
            format!(
                "IF YOU {side} {} {} AT {} {}",
                trade.shares.abs(),
                trade.ticker,
                trade.price,
                trade.currency
            ),
            theme::bold(YELLOW),
        ),
        dim("  not recorded, no order"),
    ])];
    let after = match &tried.after {
        Ok(after) => after,
        Err(problem) => {
            let problem = wrap(problem, width).into_iter();
            lines.extend(problem.map(|line| Line::styled(line, theme::fg(YELLOW))));
            lines.push(Line::default());
            return lines;
        }
    };
    let weight = |of: &Exposure| {
        let found = of.holdings.iter().find(|(name, _)| *name == trade.ticker);
        percent(found.map_or(0.0, |(_, weight)| *weight))
    };
    let row = |name: &str, show: &dyn Fn(&Exposure) -> String| {
        after_line(name, now.map(show), show(after))
    };
    lines.extend([
        row(&format!("{} is", trade.ticker), &weight),
        row("Moves in a year", &|of| percent(of.measured.volatility)),
        row("Beta to SPY", &|of| format!("{:.2}", of.measured.beta.beta)),
        row("Average bad day", &|of| {
            percent(-of.measured.tail.expected_shortfall)
        }),
        Line::from(dim("Bought with new money; a sale's money is taken out.")),
        Line::default(),
    ]);
    lines
}

/// Everything about the risk, for a panel `width` columns wide.
pub(super) fn lines(app: &App, width: usize) -> Vec<Line<'static>> {
    let Some(Ok(report)) = &app.portfolio else {
        return vec![Line::from(dim("Open the Portfolio tab first"))];
    };
    let now = report.exposure.as_ref();
    let mut lines = app
        .what_if
        .as_ref()
        .map_or_else(Vec::new, |tried| what_if_lines(tried, now.ok(), width));
    let found = match now {
        Ok(found) => found,
        Err(problem) => {
            lines.extend(
                wrap(&format!("No risk figures: {problem}"), width)
                    .into_iter()
                    .map(|line| Line::from(dim(line))),
            );
            return lines;
        }
    };
    let measured = &found.measured;
    let row = |name: &str, text: String, note: String| {
        Line::from(vec![
            label(format!("{name:<22}")),
            value(format!("{text:>9}")),
            dim(format!("  {note}")),
        ])
    };
    lines.push(row(
        "Moves in a year",
        percent(measured.volatility),
        "one standard deviation".to_string(),
    ));
    lines.push(row(
        "Beta to SPY",
        format!("{:.2}", measured.beta.beta),
        format!(
            "± {:.2}, explains {:.0}%",
            measured.beta.error * 1.96,
            measured.beta.r_squared * 100.0
        ),
    ));
    lines.push(row(
        "Bad day, 1 in 20",
        percent(-measured.tail.value_at_risk),
        format!(
            "or worse; {} on average",
            percent(-measured.tail.expected_shortfall)
        ),
    ));
    if let Some(fall) = &measured.drawdown {
        lines.push(row(
            "Deepest fall",
            percent(-fall.depth),
            match fall.recovered {
                Some(day) => format!("low {}, back {day}", fall.bottom),
                None => format!("low {}, not back yet", fall.bottom),
            },
        ));
    }
    if let Some((a, b, together)) = found.closest_pair() {
        lines.push(row(
            "Move together most",
            format!("{together:.2}"),
            format!("{a} and {b}"),
        ));
    }
    lines.push(Line::default());
    lines.push(Line::from(label(format!(
        "{:<22}{:>9}{:>11}",
        "HOLDING", "WEIGHT", "OF RISK"
    ))));
    let mut parts: Vec<_> = found.holdings.iter().zip(&measured.risk_shares).collect();
    parts.sort_by(|a, b| b.1.total_cmp(a.1));
    for ((ticker, weight), share) in parts {
        // More risk than its size suggests.
        let color = if *share > weight * 1.25 {
            YELLOW
        } else {
            VALUE
        };
        lines.push(Line::from(vec![
            Span::styled(format!("{ticker:<22}"), theme::bold(AMBER)),
            value(format!("{:>9}", percent(*weight))),
            Span::styled(format!("{:>11}", percent(*share)), theme::fg(color)),
        ]));
    }
    lines.push(Line::default());
    lines.push(Line::from(label("WHAT WOULD IT LOSE IF")));
    for stress in &found.stresses {
        let give = stress
            .give_or_take
            .map_or_else(String::new, |give| format!(" ± {:.1}", give * 100.0));
        lines.push(Line::from(vec![
            Span::styled(
                format!("{:>+7.1}%", stress.change * 100.0),
                theme::signed(stress.change),
            ),
            dim(format!("{give:<7}")),
            value(format!(" {}", stress.name)),
        ]));
    }
    let mut note = format!(
        "Today's weights over {} shared days, {} to {}, in US dollars, without dividends or cash. \
         The past year only: worse can happen.",
        measured.days, found.from, found.to
    );
    if !found.too_young.is_empty() {
        note += &format!(
            " The 2022 fall can't be replayed: no prices for {}.",
            found.too_young.join(", ")
        );
    }
    lines.extend(
        wrap(&note, width)
            .into_iter()
            .map(|line| Line::from(dim(line))),
    );
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_trade_that_was_tried_is_shown_as_not_recorded() {
        let mut app = App::default();
        app.set_portfolio(Ok(crate::holdings::tests::risky_sample()));
        let text = |app: &App| {
            let lines = lines(app, 70);
            assert!(lines.iter().all(|line| line.width() <= 76));
            lines
                .iter()
                .map(|line| format!("{line}\n"))
                .collect::<String>()
        };
        let shown = text(&app);
        assert!(shown.contains("IF YOU BUY 40 AAPL") && shown.contains("not recorded"));
        assert!(shown.contains("OF RISK") && shown.contains("can't be replayed"));
        assert_eq!(app.trades().len(), 3);
        // Kept when the prices refresh, dropped when the book changes.
        let mut refreshed = crate::holdings::tests::risky_sample();
        refreshed.what_if = None;
        app.set_portfolio(Ok(refreshed.clone()));
        assert!(text(&app).contains("IF YOU"));
        refreshed.trades.pop();
        app.set_portfolio(Ok(refreshed));
        assert!(!text(&app).contains("IF YOU"));
    }
}
