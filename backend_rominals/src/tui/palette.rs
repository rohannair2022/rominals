//! The command palette and the help screen, drawn over whatever is open.

use super::controls::normalize_ticker;
use super::explain;
use super::health;
use super::keymap::{self, BINDINGS, Command, Entry, OTHER_KEYS};
use super::risk_view;
use super::state::App;
use super::theme::{self, AMBER, DIM, VALUE, YELLOW};
use super::view::{dim, label, panel, rows, scroll_position, value};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};

/// Longest thing that can be typed in the palette.
const MAX_QUERY: usize = 400;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Popup {
    #[default]
    None,
    Palette {
        query: String,
        selected: usize,
    },
    Help {
        scroll: u16,
    },
    /// The figures on the open tab, one of them explained.
    Explain {
        selected: usize,
    },
    Health,
    Risk {
        scroll: u16,
    },
}

/// What a key pressed over a popup comes to.
pub(crate) enum Outcome {
    /// The popup dealt with it.
    Done,
    Chosen(Box<Entry>),
    /// Not for the popup: handle it as usual.
    Pass,
}

/// Quit keys always pass, so that nothing can trap the user.
pub(crate) fn handle(app: &mut App, key: &KeyEvent) -> Outcome {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    if ctrl && matches!(key.code, KeyCode::Char('c' | 'C' | 'q' | 'Q')) {
        return Outcome::Pass;
    }
    let max = app.scroll_max.get();
    let entries = match &app.popup {
        Popup::Palette { query, .. } => keymap::entries(app, query),
        _ => Vec::new(),
    };
    let figures = match app.popup {
        Popup::Explain { .. } => explain::items(app).len(),
        _ => 0,
    };
    let risk_lines = match app.popup {
        Popup::Risk { .. } => risk_view::lines(app, 74).len().saturating_sub(18) as u16,
        _ => 0,
    };
    match &mut app.popup {
        Popup::None => Outcome::Pass,
        Popup::Risk { scroll } => {
            *scroll = match key.code {
                KeyCode::Up => scroll.saturating_sub(1),
                KeyCode::Down => scroll.saturating_add(1),
                KeyCode::PageUp => scroll.saturating_sub(10),
                KeyCode::PageDown => scroll.saturating_add(10),
                KeyCode::Home => 0,
                _ => {
                    app.popup = Popup::None;
                    return match key.code {
                        KeyCode::Esc | KeyCode::Enter => Outcome::Done,
                        _ => Outcome::Pass,
                    };
                }
            };
            // Not past the end, which depends on the size of the window.
            *scroll = (*scroll).min(risk_lines);
            Outcome::Done
        }
        Popup::Health => {
            app.popup = Popup::None;
            match key.code {
                KeyCode::Esc | KeyCode::Enter => Outcome::Done,
                _ => Outcome::Pass,
            }
        }
        Popup::Explain { selected } => {
            let last = figures.saturating_sub(1);
            *selected = match key.code {
                KeyCode::Up => selected.saturating_sub(1),
                KeyCode::Down => (*selected + 1).min(last),
                KeyCode::PageUp => selected.saturating_sub(8),
                KeyCode::PageDown => (*selected + 8).min(last),
                KeyCode::Home => 0,
                _ => {
                    app.popup = Popup::None;
                    return match key.code {
                        KeyCode::Esc | KeyCode::Enter | KeyCode::Char('=' | ' ') => Outcome::Done,
                        _ => Outcome::Pass,
                    };
                }
            };
            Outcome::Done
        }
        Popup::Help { scroll } => {
            let step = match key.code {
                KeyCode::Up => -1,
                KeyCode::Down => 1,
                KeyCode::PageUp => -8,
                KeyCode::PageDown => 8,
                _ => {
                    app.popup = Popup::None;
                    return match key.code {
                        KeyCode::Esc | KeyCode::Enter | KeyCode::Char('?' | ' ') => Outcome::Done,
                        _ => Outcome::Pass,
                    };
                }
            };
            *scroll = (*scroll).min(max).saturating_add_signed(step).min(max);
            Outcome::Done
        }
        Popup::Palette { query, selected } => {
            let last = entries.len().saturating_sub(1);
            match key.code {
                KeyCode::Esc => app.popup = Popup::None,
                KeyCode::Char('p' | 'P') if ctrl => app.popup = Popup::None,
                KeyCode::Enter => {
                    let chosen = entries.into_iter().nth((*selected).min(last));
                    // A row that only explains a problem can't be chosen.
                    let does = |entry: &Entry| {
                        entry.ticker.is_some()
                            || entry.command.is_some()
                            || entry.change.is_some()
                            || entry.filter.is_some()
                    };
                    if let Some(entry) = chosen.filter(does) {
                        app.popup = Popup::None;
                        return Outcome::Chosen(Box::new(entry));
                    }
                }
                KeyCode::Up | KeyCode::BackTab => *selected = selected.saturating_sub(1),
                KeyCode::Down | KeyCode::Tab => *selected = (*selected + 1).min(last),
                KeyCode::PageUp => *selected = selected.saturating_sub(8),
                KeyCode::PageDown => *selected = (*selected + 8).min(last),
                KeyCode::Home => *selected = 0,
                KeyCode::Backspace => {
                    query.pop();
                    *selected = 0;
                }
                KeyCode::Char(c) if !ctrl && !c.is_control() => {
                    if query.chars().count() < MAX_QUERY {
                        query.push(c);
                    }
                    *selected = 0;
                }
                _ => {}
            }
            Outcome::Done
        }
    }
}

/// Clears a framed window in the middle of the screen, or most of a small one,
/// and gives the area inside the frame.
fn window(frame: &mut Frame, width: u16, height: u16) -> Rect {
    let area = frame.area();
    let (width, height) = (width.min(area.width), height.min(area.height));
    let area = Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 3,
        width,
        height,
    };
    let border = Block::bordered()
        .border_style(theme::fg(AMBER))
        .style(theme::fg(VALUE).bg(theme::BACKGROUND));
    let inside = border.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(border, area);
    inside
}

pub(super) fn render(frame: &mut Frame, app: &App) {
    match &app.popup {
        Popup::None => {}
        Popup::Palette { query, selected } => render_palette(frame, app, query, *selected),
        Popup::Help { scroll } => render_help(frame, app, *scroll),
        Popup::Risk { scroll } => {
            let lines = risk_view::lines(app, 74);
            let area = window(frame, 78, lines.len() as u16 + 3);
            let help = dim("↑↓ scroll  ESC close ").into();
            let body = panel(frame, area, "RISK OF YOUR HOLDINGS", help);
            let most = (lines.len() as u16).saturating_sub(body.height);
            let text = Paragraph::new(lines).scroll(((*scroll).min(most), 0));
            frame.render_widget(text, body);
        }
        Popup::Health => {
            let area = window(frame, 78, 20);
            let body = panel(frame, area, "HEALTH", dim("ESC close ").into());
            health::render(frame, app, body);
        }
        Popup::Explain { selected } => {
            let area = window(frame, 78, 34);
            let close = dim("↑↓ choose  ESC close ").into();
            let body = panel(frame, area, "WHAT IS THIS NUMBER", close);
            explain::render(frame, app, body, *selected);
        }
    }
}

fn render_palette(frame: &mut Frame, app: &App, query: &str, selected: usize) {
    let area = window(frame, 78, 22);
    let body = panel(
        frame,
        area,
        "FIND",
        dim("↑↓ choose  ENTER go  ESC close ").into(),
    );
    let [input, list] = rows(body, [Constraint::Length(2), Constraint::Min(0)]);
    // The end of a long line, where the typing is.
    let room = usize::from(input.width).saturating_sub(4);
    let hidden = query.chars().count().saturating_sub(room);
    let shown: String = query.chars().skip(hidden).collect();
    let mut typed = vec![
        label("> "),
        Span::styled(shown, theme::bold(YELLOW)),
        Span::styled("█", theme::fg(YELLOW)),
    ];
    if query.is_empty() {
        typed.push(dim(
            " a stock, a function, both (AAPL TA), or a trade: BUY 10 AAPL 190",
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(typed)), input);

    let entries = keymap::entries(app, query);
    if entries.is_empty() {
        frame.render_widget(Paragraph::new(dim("Nothing matches.")), list);
        return;
    }
    let selected = selected.min(entries.len() - 1);
    let height = usize::from(list.height).max(1);
    let first = (selected + 1).saturating_sub(height);
    let lines: Vec<Line> = entries
        .iter()
        .enumerate()
        .skip(first)
        .take(height)
        .map(|(index, entry)| {
            let room = usize::from(list.width).saturating_sub(entry.key.chars().count() + 1);
            let text: String = entry.label.chars().take(room).collect();
            if index == selected {
                Line::styled(format!("{text:<room$} {}", entry.key), theme::block(AMBER))
            } else {
                Line::from(vec![value(format!("{text:<room$} ")), label(entry.key)])
            }
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), list);
}

fn help_lines() -> Vec<Line<'static>> {
    let row = |key: &str, name: &str, word: &str| {
        Line::from(vec![
            Span::styled(format!("{key:<20}"), theme::bold(YELLOW)),
            Span::styled(format!("{name:<48}"), theme::fg(VALUE)),
            Span::styled(word.to_string(), theme::fg(DIM)),
        ])
    };
    let mut lines = vec![Line::from(label("COMMANDS"))];
    lines.extend(
        BINDINGS
            .iter()
            .map(|binding| row(binding.key, binding.name, binding.words[0])),
    );
    lines.push(Line::default());
    lines.push(Line::from(label("ON EVERY SCREEN")));
    lines.extend(OTHER_KEYS.iter().map(|(key, name)| row(key, name, "")));
    lines
}

fn render_help(frame: &mut Frame, app: &App, scroll: u16) {
    let lines = help_lines();
    let area = window(frame, 80, lines.len() as u16 + 3);
    let (scroll, hint) = scroll_position(app, scroll, lines.len(), area.height.saturating_sub(1));
    let body = panel(frame, area, "KEYS", dim(format!("{hint}ESC close ")).into());
    frame.render_widget(Paragraph::new(lines).scroll((scroll, 0)), body);
}

/// Opens the palette with a ticker already typed, for `AAPL TA`.
pub(crate) fn open_with(app: &mut App) {
    let query = match normalize_ticker(&app.input) {
        Some(ticker) => format!("{ticker} "),
        None => String::new(),
    };
    app.input.clear();
    app.popup = Popup::Palette { query, selected: 0 };
}

/// The key line's commands, in the table's order.
pub(super) fn key_line_commands() -> impl Iterator<Item = (&'static str, &'static str)> {
    BINDINGS
        .iter()
        .filter(|binding| binding.command != Command::Quit)
        .filter_map(|binding| Some((binding.key, binding.short?)))
}
