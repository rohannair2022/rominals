//! Colours for the dashboard: a black trading-terminal look with amber
//! labels and white values. Every colour the UI uses is defined here.

use ratatui::style::{Color, Modifier, Style};

pub(super) const BACKGROUND: Color = Color::Rgb(0, 0, 0);
pub(super) const AMBER: Color = Color::Rgb(255, 153, 0);
pub(super) const VALUE: Color = Color::Rgb(240, 240, 240);
pub(super) const DIM: Color = Color::Rgb(135, 125, 110);
pub(super) const UP: Color = Color::Rgb(0, 214, 90);
pub(super) const DOWN: Color = Color::Rgb(255, 70, 60);
pub(super) const YELLOW: Color = Color::Rgb(255, 221, 51);
pub(super) const CYAN: Color = Color::Rgb(80, 200, 255);
pub(super) const MAGENTA: Color = Color::Rgb(225, 120, 255);
pub(super) const MENU_BAR: Color = Color::Rgb(140, 14, 20);
pub(super) const PANEL_BAR: Color = Color::Rgb(44, 44, 48);

pub(super) fn fg(color: Color) -> Style {
    Style::default().fg(color)
}

pub(super) fn bold(color: Color) -> Style {
    fg(color).add_modifier(Modifier::BOLD)
}

/// Black text on a coloured block, for the ticker, keys and selections.
pub(super) fn block(color: Color) -> Style {
    Style::default()
        .fg(BACKGROUND)
        .bg(color)
        .add_modifier(Modifier::BOLD)
}

/// Green for gains, red for losses, white for no change.
pub(super) fn signed(value: f64) -> Style {
    if value > 0.0 {
        fg(UP)
    } else if value < 0.0 {
        fg(DOWN)
    } else {
        fg(VALUE)
    }
}
