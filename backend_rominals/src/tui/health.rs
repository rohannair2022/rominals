//! How the program itself is doing: drawing time, memory, and what each source
//! last said.

use super::state::App;
use super::theme::{self, DOWN, UP, VALUE, YELLOW};
use super::view::label;
use std::time::{Duration, Instant};

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

/// Drawing longer than this can be felt.
const SLOW: Duration = Duration::from_millis(50);

/// The last times it took to draw a screen.
pub(crate) struct Health {
    started: Instant,
    /// From the start to the first screen.
    pub(super) first_frame: Option<Duration>,
    frames: Vec<Duration>,
    next: usize,
}

impl Default for Health {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            first_frame: None,
            frames: Vec::new(),
            next: 0,
        }
    }
}

impl Health {
    const KEPT: usize = 256;

    pub(super) fn drew(&mut self, took: Duration) {
        self.first_frame.get_or_insert(self.started.elapsed());
        if self.frames.len() < Self::KEPT {
            self.frames.push(took);
        } else {
            self.frames[self.next] = took;
        }
        self.next = (self.next + 1) % Self::KEPT;
    }

    /// The middle and the slowest twentieth of the last frames.
    pub(super) fn frame_times(&self) -> Option<(Duration, Duration)> {
        let mut sorted = self.frames.clone();
        sorted.sort();
        let at = |share: f64| {
            sorted
                .get(((sorted.len() - 1) as f64 * share) as usize)
                .copied()
        };
        if sorted.is_empty() {
            return None;
        }
        Some((at(0.5)?, at(0.95)?))
    }
}

/// Memory the program holds, in bytes; `None` where it can't be asked.
#[cfg(windows)]
pub(super) fn memory() -> Option<u64> {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let mut counters = PROCESS_MEMORY_COUNTERS {
        cb: size,
        ..Default::default()
    };
    // SAFETY: `counters` is valid for writes of `size` bytes and its handle is
    // this process's own, which needs no closing.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) };
    (ok != 0).then_some(counters.WorkingSetSize as u64)
}

#[cfg(not(windows))]
pub(super) fn memory() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = text.lines().find(|line| line.starts_with("VmRSS:"))?;
    let kilobytes: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kilobytes * 1024)
}

pub(super) fn render(frame: &mut Frame, app: &App, area: Rect) {
    let millis = |time: Duration| format!("{:.1} ms", time.as_secs_f64() * 1000.0);
    let missing = || "n/a".to_string();
    let row = |name: &str, text: String, color| {
        Line::from(vec![
            label(format!("{name:<22}")),
            Span::styled(text, theme::fg(color)),
        ])
    };
    let health = &app.health;
    let running = health.started.elapsed().as_secs();
    let mut lines = vec![
        row(
            "Running for",
            format!("{} h {} min", running / 3600, running / 60 % 60),
            VALUE,
        ),
        row(
            "First screen after",
            health.first_frame.map_or_else(missing, millis),
            VALUE,
        ),
    ];
    let times = health.frame_times();
    lines.push(row(
        "Drawing, usual",
        times.map_or_else(missing, |(middle, _)| millis(middle)),
        VALUE,
    ));
    lines.push(row(
        "Drawing, slowest 5%",
        times.map_or_else(missing, |(_, slow)| millis(slow)),
        match times {
            Some((_, slow)) if slow > SLOW => YELLOW,
            _ => VALUE,
        },
    ));
    lines.push(row(
        "Memory",
        memory().map_or_else(missing, |bytes| format!("{} MB", bytes >> 20)),
        VALUE,
    ));
    lines.push(Line::default());
    let failed: Vec<&str> = app
        .finnhub_datasets
        .iter()
        .filter(|dataset| dataset.is_error)
        .map(|dataset| dataset.title.as_str())
        .collect();
    let loaded = app
        .finnhub_datasets
        .iter()
        .filter(|dataset| dataset.content.is_some() && !dataset.is_error)
        .count();
    lines.push(row(
        "Yahoo quote",
        if app.quote.is_some() {
            "loaded"
        } else {
            "none yet"
        }
        .to_string(),
        if app.quote.is_some() { UP } else { VALUE },
    ));
    lines.push(row("Data panels loaded", loaded.to_string(), VALUE));
    lines.push(row(
        "Data panels failed",
        if failed.is_empty() {
            "0".to_string()
        } else {
            format!("{}: {}", failed.len(), failed.join(", "))
        },
        if failed.is_empty() { VALUE } else { DOWN },
    ));
    for (name, left) in [
        ("FMP calls left", app.fmp_calls_left),
        ("API Ninjas calls left this month", app.ninjas_calls_left),
    ] {
        let text = left.map_or("no key".to_string(), |left| left.to_string());
        lines.push(row(name, text, VALUE));
    }
    lines.push(match &app.alerts {
        Some(Ok(status)) => row("Alerts", status.clone(), UP),
        Some(Err(problem)) => row("Alerts", format!("waiting: {problem}"), YELLOW),
        None => row("Alerts", "off".to_string(), VALUE),
    });
    for problem in &app.setting_problems {
        lines.push(row("Setting", problem.clone(), YELLOW));
    }
    if let Some(error) = &app.error {
        lines.push(row("Last error", error.clone(), DOWN));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_times_come_from_the_last_frames_only() {
        let mut health = Health::default();
        assert_eq!(health.frame_times(), None);
        health.drew(Duration::from_secs(9));
        for millis in 0..Health::KEPT as u64 {
            health.drew(Duration::from_millis(millis % 100));
        }
        let (middle, slow) = health.frame_times().unwrap();
        assert!(middle < slow && slow < Duration::from_millis(100));
        assert_eq!(health.frames.len(), Health::KEPT);
        assert!(health.first_frame.is_some());
        assert!(memory().is_none_or(|bytes| bytes > 1 << 20));
    }
}
