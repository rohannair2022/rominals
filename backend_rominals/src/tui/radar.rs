//! The Radar tab: commodities and rates, new listings, Congress trades and
//! large layoffs across the whole market.

use super::datasets::{dataset_lines, wrap};
use super::state::App;
use super::theme::{self, DOWN};
use super::view::{dim, panel};
use crate::api::ninjas::{Panels, RADAR_TITLES, enabled};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use std::time::Duration;

/// These numbers change once a day at most, and a load takes 12 calls.
const REFRESH: Duration = Duration::from_secs(3 * 60 * 60);
const RETRY: Duration = Duration::from_secs(60 * 60);

pub(super) fn refresh_after(panels: Option<&Panels>) -> Duration {
    match panels {
        Some(panels) if panels.iter().any(Result::is_err) => RETRY,
        _ => REFRESH,
    }
}

pub(super) fn render_tab(frame: &mut Frame, app: &App, area: Rect) {
    let halves = |area, constraints: [Constraint; 2]| -> [Rect; 2] {
        Layout::vertical(constraints).spacing(1).areas(area)
    };
    let [left, right] =
        Layout::horizontal([Constraint::Percentage(45), Constraint::Percentage(55)])
            .spacing(1)
            .areas(area);
    let [prices, listings] = halves(left, [Constraint::Length(12), Constraint::Min(3)]);
    let [congress, layoffs] = halves(right, [Constraint::Fill(1), Constraint::Fill(1)]);
    for (index, (area, note)) in [
        (prices, "daily prices"),
        (listings, "IPOs"),
        (congress, "House only, told 7 or more days ago"),
        (layoffs, "200 workers or more"),
    ]
    .into_iter()
    .enumerate()
    {
        let title = RADAR_TITLES[index].to_uppercase();
        let note = dim(format!("{note}  API NINJAS "));
        let body = panel(frame, area, &title, Line::from(note));
        let width = usize::from(body.width);
        let lines = match app.radar.as_ref().map(|panels| &panels[index]) {
            Some(Ok(content)) => dataset_lines(RADAR_TITLES[index], content, width),
            Some(Err(error)) => wrap(error, width)
                .into_iter()
                .map(|line| Line::styled(line, theme::fg(DOWN)))
                .collect(),
            None if enabled() => vec![Line::from(dim("Loading..."))],
            None => vec![Line::from(dim("Set ROMINALS_NINJAS_API_KEY to see this."))],
        };
        frame.render_widget(Paragraph::new(lines), body);
    }
}

#[cfg(test)]
mod tests {
    use super::super::state::MainTab;
    use super::super::view::draw_ui;
    use super::*;

    fn screen(app: &App, width: u16, height: u16) -> String {
        let backend = ratatui::backend::TestBackend::new(width, height);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|frame| draw_ui(frame, app)).unwrap();
        terminal.backend().to_string()
    }

    #[test]
    fn each_panel_shows_its_rows_or_its_problem() {
        let app = App {
            active_tab: MainTab::Radar,
            radar: Some([
                Ok(
                    r#"[{"name":"Gold","unit":"$/ounce","price":3646.7,"change":0.78,
                    "low":3425.2,"high":5626.8,"date":"2026-12-24"},
                    {"name":"30-year mortgage","unit":"%","price":7.202,"date":"2026-12-23"}]"#
                        .to_string(),
                ),
                Ok(
                    r#"[{"date":"2026-12-17","ticker":"LIS","name":"LIS Technologies Inc",
                    "status":"listed"}]"#
                        .to_string(),
                ),
                Err("API Ninjas: HTTP 502".to_string()),
                Ok(r#"[{"date":"2026-12-11","employer":"Boeing","state":"WA",
                    "event_type":"layoff","workers":835}]"#
                    .to_string()),
            ]),
            ..App::default()
        };
        let text = screen(&app, 190, 45);
        for part in [
            "3646.70",
            "+0.8%",
            "7.20",
            "LIS Technologies",
            "HTTP 502",
            "Boeing",
            "835",
        ] {
            assert!(text.contains(part), "{part} missing from {text}");
        }
        for (width, height) in [(1, 1), (40, 12), (80, 24), (300, 90)] {
            screen(&app, width, height);
        }
        assert_eq!(refresh_after(app.radar.as_ref()), RETRY);
        assert_eq!(refresh_after(None), REFRESH);
    }
}
