//! Colours for the dashboard: a black trading-terminal look with amber
//! labels and white values. Every colour the UI uses is defined here.

use ratatui::buffer::Buffer;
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
/// The price chart has its own softer green and red, and dark ones for the
/// volume behind its candles.
pub(super) const CANDLE_UP: Color = Color::Rgb(8, 153, 129);
pub(super) const CANDLE_DOWN: Color = Color::Rgb(242, 54, 69);
pub(super) const VOLUME_UP: Color = Color::Rgb(6, 78, 67);
pub(super) const VOLUME_DOWN: Color = Color::Rgb(122, 30, 38);
pub(super) const GRID: Color = Color::Rgb(56, 56, 62);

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

/// Everything is drawn in the colours above; another theme changes them in the
/// finished frame, so no screen can miss one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Theme {
    #[default]
    Dark,
    /// Blue for gains and orange for losses, which red-green colour blindness
    /// leaves apart.
    ColourBlind,
    Light,
    /// The terminal's own two colours.
    NoColour,
}

const THEMES: [(Theme, &str); 4] = [
    (Theme::Dark, "dark"),
    (Theme::ColourBlind, "colour-blind"),
    (Theme::Light, "light"),
    (Theme::NoColour, "none"),
];

impl Theme {
    pub(crate) fn next(self) -> Self {
        let at = THEMES.iter().position(|(theme, _)| *theme == self);
        THEMES[(at.unwrap_or(0) + 1) % THEMES.len()].0
    }

    /// From ROMINALS_THEME, or NO_COLOR (no-color.org) without it.
    pub(crate) fn from_settings(name: Option<&str>, no_color: bool) -> Result<Self, String> {
        let Some(name) = name else {
            return Ok(if no_color { Self::NoColour } else { Self::Dark });
        };
        let wanted = name.to_lowercase().replace("color", "colour");
        THEMES
            .iter()
            .find(|(_, name)| *name == wanted)
            .map(|(theme, _)| *theme)
            .ok_or_else(|| {
                let names = THEMES.map(|(_, name)| name).join(", ");
                format!("ROMINALS_THEME is {name}, which is not one of: {names}")
            })
    }

    fn color(self, color: Color) -> Color {
        let rgb = Color::Rgb;
        match (self, color) {
            (Self::Dark | Self::NoColour, color) => color,
            (Self::ColourBlind, UP | CANDLE_UP) => rgb(90, 175, 255),
            (Self::ColourBlind, DOWN | CANDLE_DOWN) => rgb(255, 135, 0),
            (Self::ColourBlind, VOLUME_UP) => rgb(35, 75, 115),
            (Self::ColourBlind, VOLUME_DOWN) => rgb(115, 60, 0),
            // Labels move away from the orange of losses.
            (Self::ColourBlind, AMBER) => rgb(200, 190, 150),
            (Self::ColourBlind, CYAN) => rgb(120, 235, 215),
            (Self::ColourBlind, MENU_BAR) => rgb(40, 50, 90),
            (Self::ColourBlind, color) => color,
            (Self::Light, BACKGROUND) => rgb(255, 255, 255),
            (Self::Light, AMBER) => rgb(140, 72, 0),
            (Self::Light, VALUE) => rgb(20, 20, 20),
            (Self::Light, DIM) => rgb(95, 95, 95),
            (Self::Light, UP | CANDLE_UP) => rgb(0, 105, 45),
            (Self::Light, DOWN | CANDLE_DOWN) => rgb(180, 20, 20),
            (Self::Light, VOLUME_UP) => rgb(170, 220, 205),
            (Self::Light, VOLUME_DOWN) => rgb(250, 195, 195),
            (Self::Light, GRID) => rgb(200, 200, 206),
            (Self::Light, YELLOW) => rgb(110, 80, 0),
            (Self::Light, CYAN) => rgb(0, 85, 140),
            (Self::Light, MAGENTA) => rgb(125, 25, 145),
            (Self::Light, MENU_BAR) => rgb(238, 222, 205),
            (Self::Light, PANEL_BAR) => rgb(226, 226, 230),
            (Self::Light, color) => color,
        }
    }

    pub(super) fn apply(self, buffer: &mut Buffer) {
        if self == Self::Dark {
            return;
        }
        for cell in &mut buffer.content {
            if self != Self::NoColour {
                cell.fg = self.color(cell.fg);
                cell.bg = self.color(cell.bg);
                continue;
            }
            // Rising candles are hatched and falling ones solid; volume is
            // lighter than both. The grid would be as bright as the prices.
            let volume = matches!(cell.bg, VOLUME_UP | VOLUME_DOWN);
            if cell.fg == CANDLE_UP && cell.symbol() == "█" {
                cell.set_symbol("▒");
            } else if (volume && cell.symbol() == " ") || matches!(cell.fg, VOLUME_UP | VOLUME_DOWN)
            {
                cell.set_symbol("░");
            } else if cell.fg == GRID {
                cell.set_symbol(" ");
            }
            let bar = matches!(cell.bg, MENU_BAR | PANEL_BAR);
            let block = !bar && !volume && !matches!(cell.bg, BACKGROUND | Color::Reset);
            if bar {
                cell.modifier |= Modifier::UNDERLINED;
            }
            if block {
                cell.modifier |= Modifier::REVERSED;
            }
            cell.fg = Color::Reset;
            cell.bg = Color::Reset;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WCAG's contrast ratio.
    fn contrast(a: Color, b: Color) -> f64 {
        let light = |color| {
            let Color::Rgb(r, g, b) = color else {
                panic!("{color:?}")
            };
            let part = |value: u8| {
                let value = f64::from(value) / 255.0;
                if value <= 0.04045 {
                    value / 12.92
                } else {
                    ((value + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * part(r) + 0.7152 * part(g) + 0.0722 * part(b)
        };
        let (a, b) = (light(a), light(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn every_colour_can_be_read_on_its_background() {
        for theme in [Theme::Dark, Theme::ColourBlind, Theme::Light] {
            let on = |text, back| contrast(theme.color(text), theme.color(back));
            for text in [
                AMBER,
                VALUE,
                DIM,
                UP,
                DOWN,
                YELLOW,
                CYAN,
                MAGENTA,
                CANDLE_UP,
                CANDLE_DOWN,
            ] {
                let found = on(text, BACKGROUND);
                assert!(found >= 4.5, "{theme:?} {text:?} {found:.1}");
            }
            for text in [AMBER, VALUE] {
                assert!(on(text, PANEL_BAR) >= 4.5, "{theme:?} {text:?}");
            }
            assert!(on(VALUE, MENU_BAR) >= 4.5, "{theme:?}");
        }
    }

    #[test]
    fn settings_choose_a_theme_or_say_what_is_wrong() {
        let from = Theme::from_settings;
        assert_eq!(from(None, false), Ok(Theme::Dark));
        assert_eq!(from(None, true), Ok(Theme::NoColour));
        assert_eq!(from(Some("Light"), true), Ok(Theme::Light));
        assert_eq!(from(Some("color-blind"), false), Ok(Theme::ColourBlind));
        assert!(from(Some("pink"), false).unwrap_err().contains("light"));
        let mut theme = Theme::Dark;
        for _ in 0..THEMES.len() {
            theme = theme.next();
        }
        assert_eq!(theme, Theme::Dark);
    }
}
