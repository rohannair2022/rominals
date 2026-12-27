//! The Journal tab: each thesis with its catalyst, what would disprove it, and
//! how the price has moved since.

use super::datasets::wrap;
use super::state::App;
use super::theme::{self, AMBER, DIM, VALUE, YELLOW};
use super::view::{dim, label, panel, scroll_position};
use crate::holdings::Report;
use crate::journal::{EXAMPLE, Thesis};
use chrono::{Local, NaiveDate, TimeZone};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

fn day(at: i64) -> Option<NaiveDate> {
    Some(Local.timestamp_opt(at, 0).single()?.date_naive())
}

fn thesis_lines(thesis: &Thesis, report: &Report, width: usize) -> Vec<Line<'static>> {
    let draft = &thesis.draft;
    let now = report.thesis_prices.get(&draft.ticker).copied();
    let written = day(thesis.written_at);
    let mut head = vec![
        Span::styled(format!("{:<9}", draft.ticker), theme::bold(AMBER)),
        Span::styled(
            if thesis.outcome.is_some() {
                "CLOSED  "
            } else {
                "OPEN    "
            },
            theme::bold(if thesis.outcome.is_some() {
                DIM
            } else {
                YELLOW
            }),
        ),
        label(written.map_or_else(String::new, |day| format!("written {day}"))),
    ];
    if let Some(price) = thesis.price {
        head.push(label(format!(" at {price:.2}")));
    }
    match thesis.change(now) {
        Some(change) => {
            head.push(Span::styled(
                format!("  {:+.1}%", change * 100.0),
                theme::signed(change),
            ));
            let end = match &thesis.outcome {
                Some(outcome) => day(outcome.at),
                None => Some(report.today),
            };
            let market = written
                .zip(end)
                .and_then(|(from, to)| report.market_change(from, to));
            head.push(dim(match market {
                Some(market) => format!("  SPY {:+.1}% over the same days", market * 100.0),
                None => "  since".to_string(),
            }));
        }
        None => head.push(dim("  change n/a")),
    }
    let mut lines = vec![Line::from(head)];
    let mut add = |name: &str, text: &str, color| {
        for (index, line) in wrap(text, width.saturating_sub(10)).into_iter().enumerate() {
            let name = if index == 0 { name } else { "" };
            lines.push(Line::from(vec![
                label(format!("  {name:<8}")),
                Span::styled(line, theme::fg(color)),
            ]));
        }
    };
    add("Why", &draft.thesis, VALUE);
    let mut by = draft.catalyst.clone();
    if let Some(date) = draft.catalyst_day {
        let left = (date - report.today).num_days();
        let when = match left {
            _ if thesis.outcome.is_some() => String::new(),
            0 => ", today".to_string(),
            1.. => format!(", in {left} days"),
            _ => format!(", {} days ago: close it or say why not", -left),
        };
        by = format!("{by} {date}{when}");
    }
    add("By", by.trim(), VALUE);
    add("Wrong if", &draft.wrong_if, YELLOW);
    if let Some(outcome) = &thesis.outcome {
        add("Outcome", &outcome.text, VALUE);
    }
    lines.push(Line::default());
    lines
}

pub(super) fn render_tab(frame: &mut Frame, app: &App, area: Rect) {
    let title = "THESIS JOURNAL";
    let hint = "CTRL+P to write or close one ";
    let report = match &app.portfolio {
        Some(Ok(report)) => report,
        other => {
            let body = panel(frame, area, title, dim(hint).into());
            let line = match other {
                Some(Err(problem)) => Line::styled(problem.clone(), theme::fg(theme::DOWN)),
                _ => Line::from(dim("Loading...")),
            };
            frame.render_widget(Paragraph::new(line), body);
            return;
        }
    };
    let width = usize::from(area.width.saturating_sub(2));
    let mut lines: Vec<Line> = Vec::new();
    if report.theses.is_empty() {
        let how = format!(
            "Nothing written yet. Press Ctrl+P and type your view, what should happen by when, \
             and what would prove it wrong: {EXAMPLE}. Later: CLOSE AAPL what happened. \
             A thesis can be closed but not changed, so the record stays honest."
        );
        lines.extend(
            wrap(&how, width)
                .into_iter()
                .map(|line| Line::from(dim(line))),
        );
    }
    for thesis in &report.theses {
        lines.extend(thesis_lines(thesis, report, width));
    }
    let height = area.height.saturating_sub(1);
    let (scroll, position) = scroll_position(app, app.journal_scroll, lines.len(), height);
    let open = report.theses.iter().filter(|t| t.outcome.is_none()).count();
    let body = panel(
        frame,
        area,
        &format!(
            "{title}  {open} OPEN  {} CLOSED",
            report.theses.len() - open
        ),
        dim(format!("{position}{hint}")).into(),
    );
    frame.render_widget(Paragraph::new(lines).scroll((scroll, 0)), body);
}
