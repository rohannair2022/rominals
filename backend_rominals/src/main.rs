mod alerts;
mod analysts;
mod api;
mod ask;
mod claims;
mod db;
mod env;
mod evalstats;
mod export;
mod exposure;
mod facts;
mod forecast;
mod fundamentals;
mod guard;
mod holdings;
mod journal;
mod market;
mod portfolio;
mod quant;
mod risk;
mod screener;
mod series;
mod technical;
mod tui;
mod valuation;
mod valuation_report;
mod watch;

use std::error::Error;
use std::io;
use tui::controls::normalize_ticker;
use tui::run_tui;

#[derive(Debug, PartialEq, Eq)]
enum Mode {
    /// The full-screen dashboard (the default).
    Dashboard(Option<String>),
    /// Terminal chat with the local model.
    Ask(Option<String>),
    /// Headless news watcher that sends WhatsApp alerts.
    Alerts,
    /// Asks every RSS feed once and prints how it went.
    CheckFeeds,
}

fn usage_message(binary: &str) -> String {
    format!(
        "Usage:\n  {binary} [TICKER]        dashboard (e.g. AAPL, MSFT, KRKNF)\n  {binary} ask [TICKER]    ask questions in the terminal\n  {binary} alerts          send significant news to WhatsApp\n  {binary} check-feeds     test every feed in feeds.txt"
    )
}

fn parse_ticker(raw: &str, binary: &str) -> Result<String, io::Error> {
    normalize_ticker(raw).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "{}\nTicker can only include letters, numbers, '.', '-', and '^'.",
                usage_message(binary)
            ),
        )
    })
}

fn parse_mode_from_args<I>(args: I) -> Result<Mode, io::Error>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let binary = args
        .next()
        .unwrap_or_else(|| "cargo run --release --".to_string());
    let rest: Vec<String> = args.collect();
    let too_many = || io::Error::new(io::ErrorKind::InvalidInput, usage_message(&binary));

    match rest.first().map(|arg| arg.to_ascii_lowercase()).as_deref() {
        Some("ask") => match rest.len() {
            1 => Ok(Mode::Ask(None)),
            2 => Ok(Mode::Ask(Some(parse_ticker(&rest[1], &binary)?))),
            _ => Err(too_many()),
        },
        Some("alerts") => match rest.len() {
            1 => Ok(Mode::Alerts),
            _ => Err(too_many()),
        },
        Some("check-feeds") => match rest.len() {
            1 => Ok(Mode::CheckFeeds),
            _ => Err(too_many()),
        },
        Some("-h" | "--help" | "help") => Err(too_many()),
        Some(_) => match rest.len() {
            1 => Ok(Mode::Dashboard(Some(parse_ticker(&rest[0], &binary)?))),
            _ => Err(too_many()),
        },
        None => Ok(Mode::Dashboard(None)),
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    match parse_mode_from_args(std::env::args())? {
        Mode::Dashboard(ticker) => run_tui(ticker),
        Mode::Ask(ticker) => ask::run_ask(ticker),
        Mode::Alerts => alerts::run_alerts(),
        Mode::CheckFeeds => api::feeds::check_feeds(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        std::iter::once("backend_rominals")
            .chain(list.iter().copied())
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn dashboard_allows_zero_or_one_ticker() {
        assert_eq!(
            parse_mode_from_args(args(&[])).unwrap(),
            Mode::Dashboard(None)
        );
        assert_eq!(
            parse_mode_from_args(args(&["msft"])).unwrap(),
            Mode::Dashboard(Some("MSFT".to_string()))
        );
    }

    #[test]
    fn dashboard_rejects_invalid_or_extra_args() {
        assert!(parse_mode_from_args(args(&["AAPL!"])).is_err());
        assert!(parse_mode_from_args(args(&["AAPL", "EXTRA"])).is_err());
    }

    #[test]
    fn ask_and_alerts_modes_parse() {
        assert_eq!(
            parse_mode_from_args(args(&["ask"])).unwrap(),
            Mode::Ask(None)
        );
        assert_eq!(
            parse_mode_from_args(args(&["ASK", "nvda"])).unwrap(),
            Mode::Ask(Some("NVDA".to_string()))
        );
        assert_eq!(
            parse_mode_from_args(args(&["alerts"])).unwrap(),
            Mode::Alerts
        );
        assert_eq!(
            parse_mode_from_args(args(&["check-feeds"])).unwrap(),
            Mode::CheckFeeds
        );
        assert!(parse_mode_from_args(args(&["alerts", "AAPL"])).is_err());
        assert!(parse_mode_from_args(args(&["ask", "A", "B"])).is_err());
    }

    #[test]
    fn help_and_unknown_shapes_print_the_usage_with_every_mode() {
        for list in [&["-h"][..], &["--help"], &["help"], &["check-feeds", "X"]] {
            let error = parse_mode_from_args(args(list)).unwrap_err().to_string();
            for mode in ["[TICKER]", "ask", "alerts", "check-feeds"] {
                assert!(error.contains(mode), "{list:?}: {error}");
            }
        }
        for ticker in ["^gspc", "btc-usd", "ry.to"] {
            assert_eq!(
                parse_mode_from_args(args(&[ticker])).unwrap(),
                Mode::Dashboard(Some(ticker.to_uppercase()))
            );
        }
        assert!(parse_mode_from_args(args(&["ask", "A!"])).is_err());
    }
}
