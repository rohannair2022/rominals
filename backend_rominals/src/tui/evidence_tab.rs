//! The Evidence tab: how much each signal on the other screens has been shown
//! to be worth, from replaying it on past prices.

use super::datasets::wrap;
use super::state::App;
use super::theme::{self, AMBER, DIM, UP, VALUE, YELLOW};
use super::view::{dim, panel, scroll_position};
use crate::evalstats::{Grade, Signal, TRIALS, evidence_for};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

const INTRO: &str = "Each signal was replayed on 63 US stocks from 2015 to 2026: bought at the \
next open, dividends included, and compared with buying on any day. The errors allow for stocks \
moving together, and ± is the 95% interval. All of them still trade today, so failed \
companies are missing. NO EDGE means the difference was too small to tell from luck, not that it is \
exactly zero.";

/// What each signal is called on screen.
const SIGNALS: [(Signal, &str); 10] = [
    (Signal::Range, "5-day price range"),
    (Signal::WeekLow, "Technical setup, with stop and target"),
    (Signal::BiasStrong, "CHART STRONG"),
    (Signal::BiasWeak, "CHART WEAK"),
    (Signal::VerdictGood, "TA verdict GOOD, daily candles"),
    (Signal::VerdictBad, "TA verdict BAD, daily candles"),
    (Signal::Entry, "TA entry setup, daily candles"),
    (Signal::Oversold, "RSI 30 or less"),
    (Signal::Overbought, "RSI 70 or more"),
    (Signal::Intraday, "Verdict and entry setup, day chart"),
];

fn color(grade: Grade) -> Color {
    match grade {
        Grade::Supported => UP,
        Grade::Weak => YELLOW,
        Grade::NoEdge => VALUE,
        Grade::Untested => DIM,
    }
}

/// The grade, to stand beside a signal: small, but always there.
pub(super) fn tag(signal: Signal) -> Span<'static> {
    let grade = evidence_for(signal).grade;
    Span::styled(format!("  {}", grade.label()), theme::fg(DIM))
}

/// Notes that say something about this signal alone. What they all share is in
/// the introduction.
fn note(signal: Signal) -> &'static str {
    let note = evidence_for(signal).note;
    match signal {
        Signal::Range | Signal::Intraday => note,
        _ => note.split_once("; ").map_or(
            "",
            |(first, _)| {
                if first.starts_with("63") { "" } else { first }
            },
        ),
    }
}

fn lines(width: usize) -> Vec<Line<'static>> {
    let intro = format!(
        "{INTRO} {TRIALS} things were tried, and luck alone would take about {} past a 95% test.",
        TRIALS / 20 + 1
    );
    let mut lines: Vec<Line> = wrap(&intro, width)
        .into_iter()
        .map(|line| Line::from(dim(line)))
        .collect();
    lines.push(Line::default());
    for (signal, name) in SIGNALS {
        let found = evidence_for(signal);
        lines.push(Line::from(vec![
            Span::styled(
                format!("{:<11}", found.grade.label()),
                theme::bold(color(found.grade)),
            ),
            Span::styled(name, theme::bold(AMBER)),
        ]));
        let mut text = String::new();
        if found.sample > 0 {
            // The 95% interval.
            let error = found.error * 1.96;
            text = match signal {
                Signal::Range => format!("{:.1} ± {error:.1}", found.effect),
                _ => format!("{:+.2} ± {error:.2}", found.effect),
            };
            text += &format!("{}, {} cases. ", found.unit_text(), found.sample);
        }
        text += note(signal);
        for line in wrap(&text, width.saturating_sub(11)) {
            lines.push(Line::from(vec![
                Span::raw(" ".repeat(11)),
                Span::styled(line, theme::fg(VALUE)),
            ]));
        }
    }
    lines
}

pub(super) fn render_tab(frame: &mut Frame, app: &App, area: Rect) {
    let lines = lines(area.width.saturating_sub(2).into());
    let height = area.height.saturating_sub(1);
    let (scroll, hint) = scroll_position(app, app.evidence_scroll, lines.len(), height);
    let body = panel(
        frame,
        area,
        "EVIDENCE BEHIND THE SIGNALS",
        dim(format!("{hint}measured December 2026 ")).into(),
    );
    frame.render_widget(Paragraph::new(lines).scroll((scroll, 0)), body);
}
