//! Every command the dashboard has, with its key and its name. The key
//! handler, the command palette, the help screen and the key line all read
//! this one table, so none of them can disagree with what a key does.

use super::state::{App, MainTab};
use crate::api::yahoo::CandleRange;
use crate::holdings::Change;
use crate::journal;
use crate::portfolio::parse_trade;
use crate::screener::{Filter, Scope};
use chrono::Local;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Command {
    /// Opens a tab, or goes back to the overview from it.
    Tab(MainTab),
    Range(CandleRange),
    Refresh,
    NextOverlay,
    NewMovers,
    Watch,
    Back,
    Forward,
    Palette,
    Help,
    Explain,
    Health,
    Risk,
    Export,
    NextTheme,
    Quit,
}

pub(crate) struct Binding {
    pub(crate) command: Command,
    /// As the help shows it. Empty when only the palette has the command.
    pub(crate) key: &'static str,
    press: Option<(char, bool)>,
    pub(crate) name: &'static str,
    /// Names for `<ticker> <function>`, the first being the one shown.
    pub(crate) words: &'static [&'static str],
    /// Shorter name for the key line at the bottom, if it is there.
    pub(crate) short: Option<&'static str>,
}

const fn bind(
    command: Command,
    key: &'static str,
    press: Option<(char, bool)>,
    name: &'static str,
    words: &'static [&'static str],
    short: Option<&'static str>,
) -> Binding {
    Binding {
        command,
        key,
        press,
        name,
        words,
        short,
    }
}

const fn ctrl(key: char) -> Option<(char, bool)> {
    Some((key, true))
}

const fn plain(key: char) -> Option<(char, bool)> {
    Some((key, false))
}

pub(crate) const BINDINGS: &[Binding] = &[
    bind(
        Command::Palette,
        "CTRL+P",
        ctrl('p'),
        "Find a command or stock",
        &["FIND", "MENU"],
        Some("Find"),
    ),
    bind(
        Command::Help,
        "?",
        plain('?'),
        "All keys",
        &["HELP", "KEYS"],
        Some("Keys"),
    ),
    bind(
        Command::Explain,
        "=",
        plain('='),
        "What is this number: method, source, age, trust",
        &["EXPLAIN", "WHAT", "SOURCE"],
        Some("Explain"),
    ),
    bind(
        Command::Tab(MainTab::Market),
        "",
        None,
        "Overview: chart, technicals, news and data",
        &["OV", "OVERVIEW", "CHART", "HOME"],
        None,
    ),
    bind(
        Command::Tab(MainTab::Summary),
        "CTRL+T",
        ctrl('t'),
        "AI summary and 12-month estimate",
        &["AI", "SUMMARY", "FORECAST"],
        Some("Overview / AI"),
    ),
    bind(
        Command::Tab(MainTab::Technical),
        "CTRL+S",
        ctrl('s'),
        "Technical analysis: trend, levels, setup",
        &["TA", "TECHNICAL", "LEVELS"],
        Some("Technical"),
    ),
    bind(
        Command::Tab(MainTab::Analysts),
        "CTRL+B",
        ctrl('b'),
        "Analyst ratings and price targets",
        &["ANR", "ANALYSTS", "RATINGS"],
        Some("Analysts"),
    ),
    bind(
        Command::Tab(MainTab::Radar),
        "CTRL+G",
        ctrl('g'),
        "Radar: commodities, rates, Congress, layoffs",
        &["RADAR", "MACRO", "RATES"],
        Some("Radar"),
    ),
    bind(
        Command::Tab(MainTab::Watchlist),
        "CTRL+L",
        ctrl('l'),
        "Watchlist",
        &["WL", "WATCHLIST"],
        Some("Watchlist"),
    ),
    bind(
        Command::Tab(MainTab::Portfolio),
        "CTRL+O",
        ctrl('o'),
        "Portfolio: positions, gains and returns",
        &["PORT", "PORTFOLIO", "POSITIONS"],
        Some("Portfolio"),
    ),
    bind(
        Command::Tab(MainTab::Journal),
        "CTRL+K",
        ctrl('k'),
        "Journal: theses, catalysts and outcomes",
        &["JRNL", "JOURNAL", "THESES"],
        None,
    ),
    bind(
        Command::Tab(MainTab::Valuation),
        "CTRL+U",
        ctrl('u'),
        "Valuation: what the price needs, and three cases",
        &["VAL", "VALUATION", "DCF", "WORTH"],
        None,
    ),
    bind(
        Command::Tab(MainTab::Screener),
        "CTRL+F",
        ctrl('f'),
        "Screener: filter the whole market or the watchlist",
        &["SCREEN", "SCREENER", "FILTER"],
        None,
    ),
    bind(
        Command::Tab(MainTab::Evidence),
        "CTRL+X",
        ctrl('x'),
        "Evidence: how each signal tested",
        &["EVID", "EVIDENCE", "BACKTEST"],
        None,
    ),
    bind(
        Command::Refresh,
        "CTRL+R",
        ctrl('r'),
        "Refresh the stock and its analysis",
        &["REFRESH", "RELOAD"],
        Some("Refresh"),
    ),
    bind(
        Command::Range(CandleRange::Day),
        "CTRL+D",
        ctrl('d'),
        "Chart: one day",
        &["1D", "DAY"],
        None,
    ),
    bind(
        Command::Range(CandleRange::Week),
        "CTRL+W",
        ctrl('w'),
        "Chart: one week",
        &["1W", "WEEK"],
        None,
    ),
    bind(
        Command::Range(CandleRange::Month),
        "CTRL+M",
        ctrl('m'),
        "Chart: one month",
        &["1M", "MONTH"],
        None,
    ),
    bind(
        Command::Range(CandleRange::Year),
        "CTRL+Y",
        ctrl('y'),
        "Chart: one year",
        &["1Y", "YEAR"],
        None,
    ),
    bind(
        Command::Range(CandleRange::All),
        "CTRL+A",
        ctrl('a'),
        "Chart: all prices",
        &["MAX", "ALL"],
        None,
    ),
    bind(
        Command::NextOverlay,
        "CTRL+E",
        ctrl('e'),
        "Chart lines: averages, Bollinger, Kalman, off",
        &["LINES", "INDICATORS"],
        Some("Lines"),
    ),
    bind(
        Command::Export,
        "",
        None,
        "Save this tab's data as CSV and JSON",
        &["EXPORT", "CSV", "JSON"],
        None,
    ),
    bind(
        Command::Risk,
        "",
        None,
        "Risk of your holdings and stress tests",
        &["RISK", "BETA", "STRESS"],
        None,
    ),
    bind(
        Command::Health,
        "",
        None,
        "Health: speed, memory and sources",
        &["HEALTH", "STATUS", "SPEED"],
        None,
    ),
    bind(
        Command::NextTheme,
        "",
        None,
        "Next colours: dark, colour-blind, light, none",
        &["THEME", "COLOURS", "COLORS"],
        None,
    ),
    bind(
        Command::NewMovers,
        "CTRL+N",
        ctrl('n'),
        "New Market Movers stories",
        &["MOVERS", "NEWS"],
        None,
    ),
    bind(
        Command::Watch,
        "+",
        plain('+'),
        "Add the stock to the watchlist",
        &["WATCH", "ADD"],
        None,
    ),
    bind(
        Command::Back,
        "<",
        plain('<'),
        "Previous stock",
        &["BACK"],
        None,
    ),
    bind(
        Command::Forward,
        ">",
        plain('>'),
        "Next stock",
        &["FORWARD"],
        None,
    ),
    bind(
        Command::Quit,
        "CTRL+Q",
        ctrl('q'),
        "Quit",
        &["QUIT", "EXIT"],
        None,
    ),
];

/// Keys that act on whatever is on screen, and so are not commands.
pub(crate) const OTHER_KEYS: &[(&str, &str)] = &[
    ("A-Z 0-9 . - ^", "Type a ticker"),
    ("ENTER", "Load it, or open the selected row"),
    ("SPACE", "After a ticker: choose a function, as in AAPL TA"),
    (
        "TAB  SHIFT+TAB",
        "Next or previous data section; also ← → [ ]",
    ),
    ("1-9  F1-F3", "Jump to a data section"),
    ("↑ ↓ PGUP PGDN HOME", "Scroll or select"),
    (
        "BUY 10 AAPL 190.50",
        "In the palette: write a trade down (or SELL)",
    ),
    (
        "WHATIF BUY 10 AAPL 190",
        "In the palette: what a trade would do to your risk",
    ),
    (
        "SCREEN RSI < 40",
        "In the palette: filter the watchlist (SCREEN ALL clears)",
    ),
    (
        "THESIS AAPL ...",
        "In the palette: write down a view (then CLOSE AAPL)",
    ),
    ("DELETE", "Remove the selected stock, or trade (twice)"),
    ("ESC", "Close this or the palette; otherwise quit"),
    ("CTRL+C", "Quit"),
];

pub(crate) fn command_for(event: &KeyEvent) -> Option<Command> {
    let KeyCode::Char(typed) = event.code else {
        return None;
    };
    let ctrl = event.modifiers.contains(KeyModifiers::CONTROL);
    BINDINGS
        .iter()
        .find(|binding| binding.press == Some((typed.to_ascii_lowercase(), ctrl)))
        .map(|binding| binding.command)
}

/// What choosing a palette row does.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Entry {
    pub(crate) ticker: Option<String>,
    pub(crate) command: Option<Command>,
    /// Writes a trade or a thesis down.
    pub(crate) change: Option<Change>,
    /// Shows the screener with this filter.
    pub(crate) filter: Option<Filter>,
    pub(crate) label: String,
    pub(crate) key: &'static str,
}

/// How well `query` fits `text`, both in capitals: a whole word beats the start
/// of one, then any part, then the letters in order.
fn score(query: &str, text: &str) -> Option<i32> {
    let words = || text.split(|c: char| !c.is_alphanumeric());
    if words().any(|word| word == query) || text == query {
        return Some(100);
    }
    if words().any(|word| word.starts_with(query)) || text.starts_with(query) {
        return Some(80);
    }
    if text.contains(query) {
        return Some(50);
    }
    let mut rest = text.chars();
    let mut gaps = 0;
    for wanted in query.chars() {
        gaps += rest.by_ref().position(|c| c == wanted)? as i32;
    }
    (query.len() > 2).then(|| (30 - gaps).max(1))
}

fn command_score(query: &str, binding: &Binding) -> Option<i32> {
    // The function names count for more than the description.
    let named = binding.words.iter().filter_map(|word| score(query, word));
    let described = score(query, &binding.name.to_uppercase()).map(|score| score * 9 / 10);
    named.chain(described).max()
}

fn commands(query: &str, ticker: Option<&str>) -> Vec<(i32, Entry)> {
    let mut found: Vec<(i32, Entry)> = BINDINGS
        .iter()
        .filter(|binding| binding.command != Command::Palette)
        .filter(|binding| {
            // With a ticker, only what shows something about a stock.
            ticker.is_none()
                || matches!(
                    binding.command,
                    Command::Tab(
                        MainTab::Market
                            | MainTab::Summary
                            | MainTab::Technical
                            | MainTab::Valuation
                    ) | Command::Range(_)
                        | Command::Watch
                )
        })
        .filter_map(|binding| {
            let score = if query.is_empty() {
                0
            } else {
                command_score(query, binding)?
            };
            let label = match ticker {
                Some(ticker) => format!("{ticker} {:<8} {}", binding.words[0], binding.name),
                None => format!("{:<8} {}", binding.words[0], binding.name),
            };
            Some((
                score,
                Entry {
                    ticker: ticker.map(str::to_string),
                    command: Some(binding.command),
                    change: None,
                    filter: None,
                    label,
                    key: if ticker.is_none() { binding.key } else { "" },
                },
            ))
        })
        .collect();
    found.sort_by_key(|(score, _)| -score); // Stable: ties keep the table's order.
    found
}

fn load(ticker: &str, detail: &str) -> Entry {
    Entry {
        ticker: Some(ticker.to_string()),
        command: None,
        change: None,
        filter: None,
        label: format!("{ticker:<8} {detail}"),
        key: "",
    }
}

/// The row for `SCREEN RSI < 40 MONTH > 5`; `SCREEN ALL` drops the filter, and
/// `SCREEN MARKET ...` looks at every US stock.
fn screen_row(query: &str, now: Scope) -> Option<Entry> {
    let line = query.strip_prefix("SCREEN ")?.trim();
    let read = match line {
        "ALL" => Ok(Filter::default()),
        line => Filter::parse(line),
    };
    let (filter, label) = match read {
        Ok(filter) => {
            let place = match filter.scope.unwrap_or(now) {
                Scope::Watchlist => "the watchlist",
                Scope::Market => "the whole market",
            };
            let label = if filter.is_empty() {
                format!("Screen {place}: show every stock")
            } else {
                format!("Screen {place}: {}", filter.text())
            };
            (Some(filter), label)
        }
        Err(problem) => (None, problem),
    };
    Some(Entry {
        ticker: None,
        command: None,
        change: None,
        filter,
        label,
        key: "",
    })
}

/// The row for `BUY 10 AAPL 190.50`, or what is still wrong with it.
fn trade_row(query: &str) -> Option<Entry> {
    let (query, only_try) = match query.strip_prefix("WHATIF ") {
        Some(rest) => (rest.trim_start(), true),
        None => (query, false),
    };
    let first = query.split(' ').next()?;
    if !["BUY", "BOUGHT", "SELL", "SOLD"].contains(&first) || first == query {
        return None;
    }
    let (change, label) = match parse_trade(query, Local::now().date_naive()) {
        Ok(trade) if only_try => {
            let label = format!(
                "Only try: {} {} at {} {}, nothing is written down",
                trade.shares, trade.ticker, trade.price, trade.currency
            );
            (Some(Change::Try(trade)), label)
        }
        Ok(trade) => {
            let side = if trade.shares > 0.0 { "bought" } else { "sold" };
            let mut label = format!(
                "Write down: {side} {} {} at {} {}",
                trade.shares.abs(),
                trade.ticker,
                trade.price,
                trade.currency
            );
            if trade.fee > 0.0 {
                label += &format!(", fee {}", trade.fee);
            }
            label += &format!(", {} (no order is placed)", trade.day);
            (Some(Change::Record(trade)), label)
        }
        Err(problem) => (None, problem),
    };
    Some(Entry {
        ticker: None,
        command: None,
        change,
        filter: None,
        label,
        key: "",
    })
}

/// The same for `THESIS AAPL ...` and `CLOSE AAPL ...`, in the user's own
/// capitals.
fn journal_row(typed: &str) -> Option<Entry> {
    let (word, _) = typed.trim_start().split_once(' ')?;
    let read = match word.to_uppercase().as_str() {
        "THESIS" => journal::parse_thesis(typed).map(|draft| {
            let label = format!("Write down this thesis on {}", draft.ticker);
            (Change::Write(draft), label)
        }),
        "CLOSE" => journal::parse_close(typed).map(|(ticker, outcome)| {
            let label = format!("Close the thesis on {ticker}: {outcome}");
            (Change::Close { ticker, outcome }, label)
        }),
        _ => return None,
    };
    let (change, label) = match read {
        Ok((change, label)) => (Some(change), label),
        Err(problem) => (None, problem),
    };
    Some(Entry {
        ticker: None,
        command: None,
        change,
        filter: None,
        label,
        key: "",
    })
}

/// The palette's rows for what has been typed, best first.
pub(crate) fn entries(app: &App, typed: &str) -> Vec<Entry> {
    let query = typed.trim().to_uppercase();
    if let Some(row) = trade_row(&query)
        .or_else(|| screen_row(&query, app.screen_scope))
        .or_else(|| journal_row(typed))
    {
        return vec![row];
    }
    let known = |ticker: &str| {
        app.trail.iter().any(|seen| seen == ticker) || app.watchlist.iter().any(|t| t == ticker)
    };
    if query.is_empty() {
        let mut recent: Vec<&String> = Vec::new();
        for ticker in app.trail.iter().rev() {
            if !recent.contains(&ticker) && recent.len() < 5 {
                recent.push(ticker);
            }
        }
        return recent
            .into_iter()
            .map(|ticker| load(ticker, "Recent stock"))
            .chain(commands("", None).into_iter().map(|(_, entry)| entry))
            .collect();
    }
    let mut rows = commands(&query, None);
    match query.split_once(' ') {
        Some((first, rest)) => {
            if let Some(ticker) = super::controls::normalize_ticker(first) {
                // `AI SUMMARY` is a command, not a stock called AI.
                let whole = rows.first().is_some_and(|(score, _)| *score >= 50);
                let bonus = if whole && !known(&ticker) { -200 } else { 200 };
                rows.extend(
                    commands(rest.trim(), Some(&ticker))
                        .into_iter()
                        .map(|(score, entry)| (score + bonus, entry)),
                );
            }
        }
        None if typed.ends_with(' ') => {
            if let Some(ticker) = super::controls::normalize_ticker(&query) {
                rows = vec![(1, load(&ticker, "Load this stock"))];
                rows.extend(commands("", Some(&ticker)));
            }
        }
        None => {
            if let Some(ticker) = super::controls::normalize_ticker(&query) {
                let score = if known(&ticker) { 300 } else { 75 };
                rows.push((score, load(&ticker, "Load this stock")));
            }
        }
    }
    rows.sort_by_key(|(score, _)| -score);
    rows.into_iter().map(|(_, entry)| entry).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn first(app: &App, typed: &str) -> (Option<String>, Option<Command>) {
        let entry = entries(app, typed).into_iter().next().expect(typed);
        (entry.ticker, entry.command)
    }

    #[test]
    fn no_key_or_function_name_is_used_twice() {
        let mut keys = HashSet::new();
        let mut words = HashSet::new();
        for binding in BINDINGS {
            assert!(!binding.words.is_empty());
            if let Some(press) = binding.press {
                assert!(keys.insert(press), "{} twice", binding.key);
                let shown = if press.1 {
                    format!("CTRL+{}", press.0.to_ascii_uppercase())
                } else {
                    press.0.to_string()
                };
                assert_eq!(binding.key, shown);
                // A plain key must not take a letter away from typing tickers.
                assert!(press.1 || !(press.0.is_ascii_alphanumeric() || ".-^[]".contains(press.0)));
            }
            for word in binding.words {
                assert!(words.insert(*word), "{word} twice");
            }
        }
    }

    #[test]
    fn every_function_name_finds_its_own_command() {
        let app = App::default();
        for binding in BINDINGS {
            if binding.command == Command::Palette {
                continue;
            }
            for word in binding.words {
                assert_eq!(first(&app, word), (None, Some(binding.command)), "{word}");
            }
        }
    }

    #[test]
    fn a_ticker_and_a_function_go_together() {
        let app = App::default();
        let stock = |ticker: &str, command| (Some(ticker.to_string()), command);
        assert_eq!(first(&app, "nvda"), stock("NVDA", None));
        assert_eq!(
            first(&app, "nvda ta"),
            stock("NVDA", Some(Command::Tab(MainTab::Technical)))
        );
        assert_eq!(
            first(&app, "brk-b tech"),
            stock("BRK-B", Some(Command::Tab(MainTab::Technical)))
        );
        assert_eq!(
            first(&app, "ry.to 1y"),
            stock("RY.TO", Some(Command::Range(CandleRange::Year)))
        );
        assert_eq!(first(&app, "aapl "), stock("AAPL", None));
        assert_eq!(
            first(&app, "ai summary"),
            (None, Some(Command::Tab(MainTab::Summary)))
        );
        // C3.ai's ticker is AI: once it is followed, it wins.
        let mut follower = App::default();
        follower.watch("AI");
        assert_eq!(first(&follower, "ai"), stock("AI", None));
        assert_eq!(
            first(&follower, "ai ta"),
            stock("AI", Some(Command::Tab(MainTab::Technical)))
        );
    }

    #[test]
    fn loose_letters_and_nonsense_are_handled() {
        let app = App::default();
        // It could be a ticker, so that comes first and the match next.
        let rows = entries(&app, "cong");
        assert_eq!(rows[0].ticker.as_deref(), Some("CONG"));
        assert_eq!(rows[1].command, Some(Command::Tab(MainTab::Radar)));
        assert!(entries(&app, "!!!").is_empty());
        assert!(entries(&app, "zzqx %%").is_empty());
        assert_eq!(entries(&app, "").len(), BINDINGS.len() - 1);
        for typed in ["é", "日本 ta", "   ", "a  b   c", "\u{0}"] {
            entries(&app, typed);
        }
    }
}
