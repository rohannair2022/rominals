//! Turns each Finnhub dataset's JSON into readable, coloured lines.

use super::state::{MARKET_MOVERS_TITLE, MAX_NEWS_ROWS};
use super::theme;
use crate::api::massive::{SENTIMENT_TITLE, TREND_LINE};
use crate::api::news::{COMPANY_NEWS_TITLE, MARKET_NEWS_TITLE, age};
use crate::api::ninjas::{
    CONGRESS_TITLE, HOLDERS_TITLE, LAYOFFS_TITLE, LISTINGS_TITLE, PRICES_TITLE, SHORT_TITLE,
};
use chrono::{Local, TimeZone};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use serde_json::Value;

const MAX_ROWS: usize = 100;
/// How long a news story keeps its NEW mark after it arrives.
const NEW_FOR_SECONDS: i64 = 5 * 60;

type StyledCell = (String, Style);

struct Column {
    head: &'static str,
    /// 0 takes whatever width is left.
    width: usize,
    right: bool,
}

const fn left(head: &'static str, width: usize) -> Column {
    Column {
        head,
        width,
        right: false,
    }
}

const fn right(head: &'static str, width: usize) -> Column {
    Column {
        head,
        width,
        right: true,
    }
}

/// Short menu name for a dataset title.
pub(super) fn short_title(title: &str) -> &str {
    match title {
        "Stock Profile" => "Profile",
        "Rates & Sectors" => "Macro Data",
        "Market News (General)" => "Market News",
        "Insider Transactions" => "Insider Trades",
        "Insider Sentiment" => "Insider Mood",
        "Financials Reported" => "Financials",
        "Earnings Surprises" => "Earnings",
        "USPTO Patents" => "Patents",
        "Stock Lobbying" => "Lobbying",
        LAYOFFS_TITLE => "Layoffs",
        SHORT_TITLE => "Short Sales",
        CONGRESS_TITLE => "Congress",
        other => other,
    }
}

/// Breaks text into lines of at most `width` characters, between words when
/// possible.
pub(super) fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut used = 0;
    for word in text.split_whitespace() {
        let mut word: Vec<char> = word.chars().collect();
        if used > 0 && used + 1 + word.len() > width {
            lines.push(std::mem::take(&mut line));
            used = 0;
        }
        while word.len() > width {
            let rest = word.split_off(width);
            lines.push(word.into_iter().collect());
            word = rest;
        }
        if used > 0 {
            line.push(' ');
            used += 1;
        }
        used += word.len();
        line.extend(word);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// Model text: `LABEL:` prefixes in amber, the token-count footer dimmed.
pub(super) fn prose_lines(text: &str, width: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for paragraph in text.trim().lines() {
        if paragraph.trim().is_empty() {
            lines.push(Line::default());
            continue;
        }
        let label_len = paragraph
            .find(':')
            .filter(|end| {
                let label = &paragraph[..*end];
                label.chars().any(char::is_alphabetic) && !label.chars().any(char::is_lowercase)
            })
            .map_or(0, |end| end + 1);
        let style = if paragraph.starts_with('[') && paragraph.contains("tokens generated in") {
            theme::fg(theme::DIM)
        } else {
            theme::fg(theme::VALUE)
        };
        if label_len > 0 {
            lines.push(Line::styled(
                paragraph[..label_len - 1].trim().to_string(),
                theme::bold(theme::AMBER),
            ));
        }
        lines.extend(
            wrap(&paragraph[label_len..], width)
                .into_iter()
                .map(|line| Line::styled(line, style)),
        );
    }
    lines
}

fn fit(text: &str, width: usize, right: bool) -> String {
    let count = text.chars().count();
    if count > width {
        let mut cut: String = text.chars().take(width.saturating_sub(1)).collect();
        cut.push('…');
        cut
    } else if right {
        format!("{text:>width$}")
    } else {
        format!("{text:<width$}")
    }
}

fn table(columns: &[Column], rows: Vec<Vec<StyledCell>>, width: usize) -> Vec<Line<'static>> {
    let fixed: usize = columns.iter().map(|column| column.width).sum();
    let flexible = width.saturating_sub(fixed + 2 * (columns.len() - 1)).max(8);
    let build = |cells: Vec<StyledCell>| {
        let mut spans = Vec::new();
        for (index, (column, (text, style))) in columns.iter().zip(cells).enumerate() {
            if index > 0 {
                spans.push(Span::raw("  "));
            }
            let cell_width = if column.width == 0 {
                flexible
            } else {
                column.width
            };
            spans.push(Span::styled(fit(&text, cell_width, column.right), style));
        }
        Line::from(spans)
    };

    let total = rows.len();
    let header = columns
        .iter()
        .map(|column| (column.head.to_string(), theme::fg(theme::AMBER)))
        .collect();
    let mut lines = vec![build(header)];
    lines.extend(rows.into_iter().take(MAX_ROWS).map(build));
    if total > MAX_ROWS {
        lines.push(note(&format!("Showing {MAX_ROWS} of {total}")));
    }
    lines
}

fn note(text: &str) -> Line<'static> {
    Line::styled(text.to_string(), theme::fg(theme::DIM))
}

fn text(row: &Value, key: &str) -> String {
    match &row[key] {
        Value::String(value) if !value.trim().is_empty() => value.trim().to_string(),
        Value::Number(value) => value.to_string(),
        _ => "-".to_string(),
    }
}

/// `2026-12-21 00:00:00` -> `2026-12-21`.
fn date(row: &Value, key: &str) -> String {
    text(row, key).chars().take(10).collect()
}

fn plain(value: String) -> StyledCell {
    (value, theme::fg(theme::VALUE))
}

fn dimmed(value: String) -> StyledCell {
    (value, theme::fg(theme::DIM))
}

fn decimal(row: &Value, key: &str) -> StyledCell {
    plain(
        row[key]
            .as_f64()
            .map_or("-".to_string(), |value| format!("{value:.2}")),
    )
}

fn signed(value: Option<f64>, format: impl Fn(f64) -> String) -> StyledCell {
    match value {
        Some(value) => (format(value), theme::signed(value)),
        None => dimmed("-".to_string()),
    }
}

/// `1234567.0` -> `1.23M`.
pub(super) fn compact(value: f64) -> String {
    let size = value.abs();
    if size >= 1e12 {
        format!("{:.2}T", value / 1e12)
    } else if size >= 1e9 {
        format!("{:.2}B", value / 1e9)
    } else if size >= 1e6 {
        format!("{:.2}M", value / 1e6)
    } else if size >= 1e4 {
        format!("{:.1}K", value / 1e3)
    } else if value.fract() == 0.0 {
        format!("{value:.0}")
    } else {
        format!("{value:.2}")
    }
}

fn amount(row: &Value, key: &str) -> StyledCell {
    row[key]
        .as_f64()
        .map_or_else(|| dimmed("-".to_string()), |value| plain(compact(value)))
}

fn local_time(row: &Value) -> String {
    row["datetime"]
        .as_i64()
        .and_then(|seconds| Local.timestamp_opt(seconds, 0).single())
        .map_or("-".to_string(), |time| {
            time.format("%m/%d %H:%M").to_string()
        })
}

/// Newest first; rows without a time go last.
fn newest_first(rows: &mut [Value]) {
    rows.sort_by_key(|row| std::cmp::Reverse(row["datetime"].as_i64().unwrap_or(0)));
}

/// Each story's effect on the stock as its text was read, and a count above.
fn sentiment_lines(rows: &[Value], width: usize) -> Vec<Line<'static>> {
    const INDENT: usize = 10;
    let count = |rows: &[&Value]| {
        ["positive", "neutral", "negative"]
            .map(|view| rows.iter().filter(|row| row["sentiment"] == view).count())
    };
    let (opinion, other): (Vec<&Value>, Vec<&Value>) =
        rows.iter().partition(|row| row["opinion"] == true);
    let oldest = rows.last().map(local_time).unwrap_or_default();
    let mut lines = vec![note(&format!(
        "{} stories since {}",
        rows.len(),
        oldest.trim()
    ))];
    for (name, stories) in [("News", other), ("Opinion sites", opinion)] {
        let [good, neutral, bad] = count(&stories);
        lines.push(Line::from(vec![
            Span::styled(format!("{name:<15}"), theme::bold(theme::AMBER)),
            Span::styled(format!("{good} positive"), theme::fg(theme::UP)),
            Span::raw("  "),
            Span::styled(format!("{neutral} neutral"), theme::fg(theme::VALUE)),
            Span::raw("  "),
            Span::styled(format!("{bad} negative"), theme::fg(theme::DOWN)),
        ]));
    }
    lines.push(Line::default());
    for row in rows.iter().take(MAX_ROWS) {
        let (lead, color) = match row["sentiment"].as_str() {
            Some("positive") => ("POSITIVE", theme::UP),
            Some("negative") => ("NEGATIVE", theme::DOWN),
            _ => ("NEUTRAL", theme::DIM),
        };
        let mut indented = |text: &str, style, lead: &str| {
            for (index, part) in wrap(text, width.saturating_sub(INDENT))
                .into_iter()
                .enumerate()
            {
                let lead = if index == 0 { lead } else { "" };
                lines.push(Line::from(vec![
                    Span::styled(format!("{lead:<INDENT$}"), theme::fg(color)),
                    Span::styled(part, style),
                ]));
            }
        };
        indented(&text(row, "headline"), theme::fg(theme::VALUE), lead);
        let opinion = if row["opinion"] == true {
            ", opinion"
        } else {
            ""
        };
        let source = format!(
            "{}{opinion}  {}",
            text(row, "source"),
            local_time(row).trim()
        );
        indented(&source, theme::fg(theme::AMBER), "");
        if let Some(reason) = row["reason"].as_str() {
            indented(reason, theme::fg(theme::DIM), "");
        }
    }
    lines.push(Line::default());
    for line in wrap(
        "A model at Massive read these. Opinion sites are the ones Rominals keeps out of its          other news. The AI summary and the alerts don't use this panel.",
        width,
    ) {
        lines.push(note(&line));
    }
    lines
}

/// A short sales report: words, then one row for each date.
fn short_lines(content: &str, width: usize) -> Vec<Line<'static>> {
    let Some((words, reports)) = content.split_once(TREND_LINE) else {
        return prose_lines(content, width);
    };
    let rows: Vec<Vec<&str>> = reports
        .lines()
        .map(|line| line.split('\t').collect::<Vec<_>>())
        .filter(|cells| cells.len() == 3)
        .collect();
    let shares = |row: &[&str]| row[1].parse::<f64>().unwrap_or(0.0);
    let most = rows.iter().map(|row| shares(row)).fold(0.0, f64::max);
    let cells = rows.iter().enumerate().map(|(index, row)| {
        let now = shares(row);
        let before = rows.get(index + 1).map(|row| shares(row));
        let change = before
            .filter(|before| *before > 0.0)
            .map(|before| (now / before - 1.0) * 100.0);
        let bar = if most > 0.0 { now / most * 12.0 } else { 0.0 };
        vec![
            dimmed(row[0].to_string()),
            plain(compact(now)),
            signed(change, |change| format!("{change:+.1}%")),
            plain(
                row[2]
                    .parse()
                    .map_or("-".to_string(), |days: f64| format!("{days:.1}")),
            ),
            ("█".repeat(bar.round() as usize), theme::fg(theme::AMBER)),
        ]
    });
    let cells = cells.collect();
    let mut lines = prose_lines(words, width);
    lines.push(Line::default());
    lines.extend(table(
        &[
            left("REPORT", 10),
            right("SHARES", 9),
            right("CHANGE", 8),
            right("DAYS", 5),
            left("", 12),
        ],
        cells,
        width,
    ));
    lines
}

fn new_badge() -> Span<'static> {
    Span::styled(" NEW ", theme::block(theme::UP))
}

fn news_lines(rows: &[Value], width: usize) -> Vec<Line<'static>> {
    const INDENT: usize = 13;
    let now = Local::now().timestamp();
    let mut lines = Vec::new();
    for row in rows.iter().take(MAX_NEWS_ROWS) {
        let when = local_time(row);
        for (index, part) in wrap(&text(row, "headline"), width.saturating_sub(INDENT))
            .into_iter()
            .enumerate()
        {
            let lead = if index == 0 { when.as_str() } else { "" };
            lines.push(Line::from(vec![
                Span::styled(format!("{lead:<INDENT$}"), theme::fg(theme::AMBER)),
                Span::styled(part, theme::fg(theme::VALUE)),
            ]));
        }
        let age = age(row["datetime"].as_i64().unwrap_or(0), now);
        let age = match row["undated"] == true {
            _ if age.is_empty() => age,
            true => format!("  first seen {age}"),
            false => format!("  {age}"),
        };
        let mut source = note(&format!("{:INDENT$}{}{age}", "", text(row, "source")));
        let added = row["added"].as_i64().unwrap_or(0);
        if now - added < NEW_FOR_SECONDS {
            source.spans.push(Span::raw("  "));
            source.spans.push(new_badge());
        }
        lines.push(source);
    }
    lines
}

/// Google News stories with the model's view of each.
fn mover_lines(rows: &[Value], width: usize) -> Vec<Line<'static>> {
    const INDENT: usize = 13;
    let judged = rows.iter().any(|row| row["impact"] != "unrated");
    let mut lines = vec![
        note(if judged {
            "Arrows and reasons are the AI's guess from headlines alone."
        } else {
            "Not yet judged by the AI."
        }),
        Line::default(),
    ];
    for row in rows {
        let (arrow, color) = match row["impact"].as_str() {
            Some("up") => ("▲ ", theme::UP),
            Some("down") => ("▼ ", theme::DOWN),
            Some("mixed") => ("● ", theme::YELLOW),
            _ => ("", theme::DIM),
        };
        let mut line = Line::from(vec![
            Span::styled(
                format!("{:<INDENT$}", local_time(row)),
                theme::fg(theme::AMBER),
            ),
            Span::styled(arrow, theme::bold(color)),
            Span::styled(text(row, "topic"), theme::bold(color)),
            Span::styled(format!("  {}", text(row, "source")), theme::fg(theme::DIM)),
        ]);
        if row["new"] == true {
            line.spans.push(Span::raw("  "));
            line.spans.push(new_badge());
        }
        lines.push(line);
        let body = width.saturating_sub(INDENT);
        for (key, color) in [("headline", theme::VALUE), ("reason", theme::DIM)] {
            for part in wrap(row[key].as_str().unwrap_or_default(), body) {
                lines.push(Line::styled(
                    format!("{:INDENT$}{part}", ""),
                    theme::fg(color),
                ));
            }
        }
    }
    lines
}

fn profile_lines(profile: &Value, width: usize) -> Vec<Line<'static>> {
    // Finnhub reports these two in millions.
    let millions = |key: &str| {
        profile[key]
            .as_f64()
            .map_or("-".to_string(), |value| compact(value * 1e6))
    };
    [
        ("NAME", text(profile, "name")),
        ("TICKER", text(profile, "ticker")),
        ("EXCHANGE", text(profile, "exchange")),
        ("INDUSTRY", text(profile, "finnhubIndustry")),
        ("COUNTRY", text(profile, "country")),
        ("CURRENCY", text(profile, "currency")),
        ("MARKET CAP", millions("marketCapitalization")),
        ("SHARES OUT", millions("shareOutstanding")),
        ("IPO DATE", text(profile, "ipo")),
        ("PHONE", text(profile, "phone")),
        ("WEBSITE", text(profile, "weburl")),
    ]
    .into_iter()
    .map(|(label, value)| {
        Line::from(vec![
            Span::styled(format!("{label:<13}"), theme::fg(theme::AMBER)),
            Span::styled(
                fit(&value, width.saturating_sub(13), false),
                theme::fg(theme::VALUE),
            ),
        ])
    })
    .collect()
}

/// Some filings carry the raw XBRL tag instead of a label:
/// `us-gaap_GrossProfit` -> `Gross Profit`.
fn item_label(label: &str) -> String {
    let Some((_, tag)) = label.split_once('_').filter(|_| !label.contains(' ')) else {
        return label.to_string();
    };
    let mut name = String::new();
    let mut after_lowercase = false;
    for letter in tag.chars() {
        if letter.is_uppercase() && after_lowercase {
            name.push(' ');
        }
        after_lowercase = letter.is_lowercase();
        name.push(letter);
    }
    name
}

fn financial_lines(filing: &Value, width: usize) -> Vec<Line<'static>> {
    let mut lines = vec![note(&format!(
        "{} for {} to {}, filed {}",
        text(filing, "form"),
        date(filing, "startDate"),
        date(filing, "endDate"),
        date(filing, "filedDate")
    ))];
    for (key, name) in [
        ("ic", "INCOME STATEMENT"),
        ("bs", "BALANCE SHEET"),
        ("cf", "CASH FLOW"),
    ] {
        let Some(items) = filing["report"][key].as_array() else {
            continue;
        };
        lines.push(Line::default());
        lines.push(Line::styled(name, theme::bold(theme::AMBER)));
        for item in items {
            let value = match item["value"].as_f64() {
                Some(value) if value < 0.0 => (compact(value), theme::fg(theme::DOWN)),
                Some(value) => plain(compact(value)),
                None => dimmed("-".to_string()),
            };
            lines.push(Line::from(vec![
                Span::styled(
                    fit(
                        &item_label(&text(item, "label")),
                        width.saturating_sub(12),
                        false,
                    ),
                    theme::fg(theme::VALUE),
                ),
                Span::styled(format!("{:>12}", value.0), value.1),
            ]));
        }
    }
    lines
}

/// Where a price is between its 52-week low and high.
fn range_bar(row: &Value) -> StyledCell {
    const CELLS: usize = 12;
    let (Some(price), Some(low), Some(high)) = (
        row["price"].as_f64(),
        row["low"].as_f64(),
        row["high"].as_f64(),
    ) else {
        return dimmed(String::new());
    };
    if high <= low {
        return dimmed(String::new());
    }
    let position = ((price - low) / (high - low)).clamp(0.0, 1.0);
    let marker = (position * (CELLS - 1) as f64).round() as usize;
    let bar = (0..CELLS).map(|cell| if cell == marker { '●' } else { '─' });
    (bar.collect(), theme::fg(theme::YELLOW))
}

fn trade_side(kind: &str) -> StyledCell {
    match kind {
        "purchase" => ("BUY".to_string(), theme::fg(theme::UP)),
        "sale" => ("SELL".to_string(), theme::fg(theme::DOWN)),
        "sale_partial" => ("SELL PT".to_string(), theme::fg(theme::DOWN)),
        other => plain(other.to_uppercase()),
    }
}

/// `$1,001 - $15,000` -> `1K-15K`.
fn short_amount(amount: &str) -> String {
    let parts: Vec<String> = amount
        .split('-')
        .map(|part| {
            let digits: String = part.chars().filter(char::is_ascii_digit).collect();
            digits.parse::<f64>().map_or_else(
                |_| part.trim().to_string(),
                |dollars| match dollars {
                    dollars if dollars >= 1e6 => format!("{:.0}M", dollars / 1e6),
                    dollars => format!("{:.0}K", dollars / 1e3),
                },
            )
        })
        .collect();
    parts.join("-")
}

fn transaction_type(code: &str) -> String {
    match code {
        "P" => "BUY",
        "S" => "SELL",
        "G" => "GIFT",
        "A" => "AWARD",
        "M" => "OPTION",
        "F" => "TAX",
        other => other,
    }
    .to_string()
}

pub(super) fn dataset_lines(title: &str, content: &str, width: usize) -> Vec<Line<'static>> {
    let Ok(payload) = serde_json::from_str::<Value>(content) else {
        return if title == SHORT_TITLE {
            short_lines(content, width)
        } else {
            prose_lines(content, width)
        };
    };
    if title == "Stock Profile" && payload["name"].is_string() {
        return profile_lines(&payload, width);
    }
    let mut rows = payload
        .as_array()
        .or_else(|| payload["data"].as_array())
        .cloned()
        .unwrap_or_default();
    if rows.is_empty() {
        return vec![note(if title == MARKET_MOVERS_TITLE {
            "No market-moving headlines in the last 48 hours."
        } else {
            "No records for this period."
        })];
    }
    if [MARKET_MOVERS_TITLE, MARKET_NEWS_TITLE, COMPANY_NEWS_TITLE].contains(&title) {
        newest_first(&mut rows);
    }
    let cells = |build: &dyn Fn(&Value) -> Vec<StyledCell>| rows.iter().map(build).collect();

    match title {
        MARKET_MOVERS_TITLE => mover_lines(&rows, width),
        SENTIMENT_TITLE => sentiment_lines(&rows, width),
        MARKET_NEWS_TITLE | COMPANY_NEWS_TITLE => news_lines(&rows, width),
        "Financials Reported" => financial_lines(&rows[0], width),
        "Peers" => {
            let tickers: Vec<&str> = rows.iter().filter_map(Value::as_str).collect();
            tickers
                .chunks((width / 10).max(1))
                .map(|chunk| {
                    let line: String = chunk.iter().map(|ticker| format!("{ticker:<10}")).collect();
                    Line::styled(line, theme::bold(theme::VALUE))
                })
                .collect()
        }
        "Insider Transactions" => table(
            &[
                left("DATE", 10),
                left("INSIDER", 0),
                left("TYPE", 6),
                right("SHARES", 9),
                right("PRICE", 8),
            ],
            cells(&|row| {
                vec![
                    dimmed(date(row, "transactionDate")),
                    plain(text(row, "name")),
                    plain(transaction_type(&text(row, "transactionCode"))),
                    signed(row["change"].as_f64(), |value| {
                        let sign = if value > 0.0 { "+" } else { "" };
                        format!("{sign}{}", compact(value))
                    }),
                    match row["transactionPrice"].as_f64() {
                        Some(price) if price > 0.0 => plain(format!("{price:.2}")),
                        _ => dimmed("-".to_string()),
                    },
                ]
            }),
            width,
        ),
        CONGRESS_TITLE => {
            let mut lines = table(
                &[
                    left("TRADED", 6),
                    left("TOLD", 5),
                    left("MEMBER", 0),
                    left("PARTY", 5),
                    left("TICKER", 6),
                    left("TYPE", 7),
                    right("DOLLARS", 9),
                ],
                cells(&|row| {
                    vec![
                        dimmed(date(row, "transaction_date").chars().skip(5).collect()),
                        dimmed(date(row, "disclosure_date").chars().skip(5).collect()),
                        plain(text(row, "member")),
                        plain(text(row, "party")),
                        (text(row, "ticker"), theme::bold(theme::YELLOW)),
                        trade_side(&text(row, "transaction_type")),
                        plain(short_amount(&text(row, "amount"))),
                    ]
                }),
                width,
            );
            lines.push(Line::default());
            lines.push(note("By House members and their families."));
            lines
        }
        HOLDERS_TITLE => {
            let mut lines = table(
                &[
                    left("HOLDER", 0),
                    right("SHARES", 9),
                    right("VALUE $", 9),
                    right("OF FUND", 8),
                ],
                cells(&|row| {
                    vec![
                        plain(text(row, "manager_name")),
                        amount(row, "shares"),
                        amount(row, "market_value"),
                        plain(
                            row["percent_of_portfolio"]
                                .as_f64()
                                .map_or("-".to_string(), |share| format!("{share:.2}%")),
                        ),
                    ]
                }),
                width,
            );
            lines.push(Line::default());
            let period = text(&rows[0], "period");
            lines.push(note(&format!("Held on {period}, from 13F filings.")));
            lines
        }
        LAYOFFS_TITLE => table(
            &[
                left("DATE", 10),
                left("EMPLOYER", 0),
                left("STATE", 5),
                left("TYPE", 9),
                right("WORKERS", 7),
            ],
            cells(&|row| {
                vec![
                    dimmed(date(row, "date")),
                    plain(text(row, "employer")),
                    plain(text(row, "state")),
                    dimmed(text(row, "event_type")),
                    amount(row, "workers"),
                ]
            }),
            width,
        ),
        PRICES_TITLE => table(
            &[
                left("NAME", 0),
                right("PRICE", 9),
                left("UNIT", 8),
                right("DAY", 7),
                left("52 WEEKS", 12),
                left("AS OF", 10),
            ],
            cells(&|row| {
                vec![
                    plain(text(row, "name")),
                    decimal(row, "price"),
                    dimmed(text(row, "unit")),
                    signed(row["change"].as_f64(), |value| format!("{value:+.1}%")),
                    range_bar(row),
                    dimmed(date(row, "date")),
                ]
            }),
            width,
        ),
        LISTINGS_TITLE => table(
            &[
                left("DATE", 10),
                left("STATUS", 7),
                left("TICKER", 6),
                left("COMPANY", 0),
                left("INDUSTRY", 24),
            ],
            cells(&|row| {
                let listed = row["status"] != "filed";
                let color = if listed { theme::UP } else { theme::DIM };
                vec![
                    dimmed(date(row, "date")),
                    (text(row, "status"), theme::fg(color)),
                    (text(row, "ticker"), theme::bold(theme::YELLOW)),
                    plain(text(row, "name")),
                    dimmed(text(row, "industry")),
                ]
            }),
            width,
        ),
        "Insider Sentiment" => {
            let mut months = rows.clone();
            months.sort_by_key(|row| {
                std::cmp::Reverse((row["year"].as_i64(), row["month"].as_i64()))
            });
            let rows = months
                .iter()
                .map(|row| {
                    let month = row["month"].as_i64().unwrap_or(0);
                    vec![
                        plain(format!("{}-{month:02}", text(row, "year"))),
                        signed(row["mspr"].as_f64(), |value| format!("{value:+.1}")),
                        signed(row["change"].as_f64(), |value| format!("{value:+.0}")),
                    ]
                })
                .collect();
            let mut lines = table(
                &[left("MONTH", 8), right("MSPR", 8), right("NET SHARES", 12)],
                rows,
                width,
            );
            lines.push(Line::default());
            lines.push(note("MSPR runs from -100 (all selling) to +100."));
            lines
        }
        "SEC Filings" => table(
            &[
                left("FILED", 10),
                left("FORM", 12),
                left("ACCESSION NO.", 0),
            ],
            cells(&|row| {
                vec![
                    dimmed(date(row, "filedDate")),
                    (text(row, "form"), theme::bold(theme::VALUE)),
                    dimmed(text(row, "accessNumber")),
                ]
            }),
            width,
        ),
        "Earnings Surprises" => table(
            &[
                left("PERIOD", 10),
                right("EST EPS", 9),
                right("ACTUAL", 9),
                right("SURPRISE", 10),
            ],
            cells(&|row| {
                vec![
                    plain(date(row, "period")),
                    decimal(row, "estimate"),
                    decimal(row, "actual"),
                    signed(row["surprisePercent"].as_f64(), |value| {
                        format!("{value:+.1}%")
                    }),
                ]
            }),
            width,
        ),
        "USPTO Patents" => table(
            &[
                left("FILED", 10),
                left("NUMBER", 16),
                left("DESCRIPTION", 0),
            ],
            cells(&|row| {
                vec![
                    dimmed(date(row, "filingDate")),
                    plain(text(row, "patentNumber")),
                    plain(text(row, "description")),
                ]
            }),
            width,
        ),
        "Stock Lobbying" => table(
            &[
                left("PERIOD", 8),
                right("INCOME", 9),
                right("EXPENSES", 9),
                left("DESCRIPTION", 0),
            ],
            cells(&|row| {
                vec![
                    plain(format!("{} {}", text(row, "year"), text(row, "period"))),
                    amount(row, "income"),
                    amount(row, "expenses"),
                    plain(text(row, "description")),
                ]
            }),
            width,
        ),
        "USA Spending" => table(
            &[left("DATE", 10), right("VALUE", 9), left("AWARD", 0)],
            cells(&|row| {
                vec![
                    dimmed(date(row, "actionDate")),
                    amount(row, "totalValue"),
                    plain(text(row, "awardDescription")),
                ]
            }),
            width,
        ),
        _ => prose_lines(content, width),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_sales_get_a_row_for_each_report() {
        let text = format!(
            "SHORT INTEREST: 4.00 million shares\n{TREND_LINE}\n\
             2026-12-15\t4000000\t1.4\n2026-11-30\t1000000\t"
        );
        let shown = shown(SHORT_TITLE, &text);
        for part in ["4.00 million", "REPORT", "+300.0%", "1.4", "████████████"]
        {
            assert!(shown.contains(part), "{part} missing from {shown}");
        }
        assert!(!shown.contains(TREND_LINE));
    }

    #[test]
    fn sentiment_counts_news_and_opinion_apart() {
        let row = |sentiment: &str, opinion: bool| {
            serde_json::json!({"datetime": 1_798_662_602, "headline": "A headline",
                "source": "Somewhere", "sentiment": sentiment, "reason": "because",
                "opinion": opinion})
        };
        let rows = [
            row("positive", true),
            row("positive", true),
            row("negative", false),
        ];
        let shown = shown(SENTIMENT_TITLE, &serde_json::json!(rows).to_string());
        for part in [
            "3 stories since",
            "News           0 positive  0 neutral  1 negative",
            "Opinion sites  2 positive  0 neutral  0 negative",
            "NEGATIVE  A headline",
            "Somewhere, opinion",
        ] {
            assert!(shown.contains(part), "{part} missing from {shown}");
        }
    }

    fn shown(title: &str, content: &str) -> String {
        dataset_lines(title, content, 60)
            .iter()
            .map(Line::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn wrap_breaks_between_words_and_splits_long_ones() {
        assert_eq!(wrap("one two three", 7), ["one two", "three"]);
        assert_eq!(wrap("abcdefgh ij", 5), ["abcde", "fgh", "ij"]);
        assert!(wrap("  ", 5).is_empty());
    }

    #[test]
    fn insider_sentiment_renders_latest_first() {
        let text = shown(
            "Insider Sentiment",
            r#"{"data":[{"year":2024,"month":2,"mspr":1.2,"change":10},{"year":2024,"month":3,"mspr":-1.1,"change":-20}]}"#,
        );
        assert!(text.find("2024-03").unwrap() < text.find("2024-02").unwrap());
        assert!(text.contains("-1.1"));
    }

    #[test]
    fn insider_trades_show_type_shares_and_price() {
        let text = shown(
            "Insider Transactions",
            r#"{"data":[{"name":"Murry Stefan J.","change":-4000,"transactionDate":"2026-12-10","transactionCode":"S","transactionPrice":36.87}]}"#,
        );
        for part in ["2026-12-10", "Murry Stefan J.", "SELL", "-4000", "36.87"] {
            assert!(text.contains(part), "{part} missing from {text}");
        }
    }

    #[test]
    fn financials_show_each_statement() {
        let text = shown(
            "Financials Reported",
            r#"{"data":[{"form":"10-K","startDate":"2025-01-01 00:00:00","endDate":"2025-12-31 00:00:00","filedDate":"2026-02-26 00:00:00","report":{"bs":[{"label":"Cash","value":206140000.0}],"ic":[{"label":"Net loss","value":-1500000}]}}]}"#,
        );
        assert!(text.contains("10-K for 2025-01-01 to 2025-12-31"));
        assert!(text.contains("206.14M") && text.contains("-1.50M"));
    }

    #[test]
    fn item_label_spells_out_raw_tags_only() {
        assert_eq!(item_label("us-gaap_GrossProfit"), "Gross Profit");
        assert_eq!(item_label("Cost of goods sold"), "Cost of goods sold");
    }

    #[test]
    fn market_movers_show_topic_direction_and_reason() {
        let text = shown(
            "Market Movers",
            r#"[{"topic":"EXPORT CURBS","datetime":1797981189,"headline":"Congress passes chip bill","source":"Reuters","url":"","impact":"down","reason":"Limits China sales"}]"#,
        );
        for part in [
            "▼ EXPORT CURBS",
            "Reuters",
            "Congress passes chip bill",
            "Limits China sales",
            "AI's guess",
        ] {
            assert!(text.contains(part), "{part} missing from {text}");
        }
        assert!(shown("Market Movers", "[]").contains("last 48 hours"));
    }

    #[test]
    fn news_is_listed_newest_first_whatever_order_it_arrives_in() {
        for title in [MARKET_MOVERS_TITLE, MARKET_NEWS_TITLE, COMPANY_NEWS_TITLE] {
            let text = shown(
                title,
                r#"[{"datetime":200,"headline":"middle"},{"headline":"undated"},{"datetime":100,"headline":"oldest"},{"datetime":300,"headline":"latest"}]"#,
            );
            let order = ["latest", "middle", "oldest", "undated"].map(|part| text.find(part));
            assert!(
                order.iter().all(Option::is_some) && order.is_sorted(),
                "{text}"
            );
        }
    }

    #[test]
    fn congress_trades_and_holders_are_listed() {
        let text = shown(
            CONGRESS_TITLE,
            r#"[{"transaction_date":"2026-11-27","disclosure_date":"2026-12-16","member":"David Kustoff","party":"R","state":"TN","ticker":"NFLX","transaction_type":"sale","amount":"$100,001 - $250,000"}]"#,
        );
        for part in ["11-27   12-16", "David", "NFLX", "SELL", "100K-250K"] {
            assert!(text.contains(part), "{part} missing from {text}");
        }
        assert_eq!(short_amount("$500,001 - $1,000,000"), "500K-1M");
        assert_eq!(short_amount("-"), "-");
        let text = shown(
            HOLDERS_TITLE,
            r#"[{"manager_name":"STATE STREET","shares":1025075347,"market_value":234355573846,"percent_of_portfolio":6.82,"period":"2026-09-30"}]"#,
        );
        assert!(text.contains("1.03B") && text.contains("6.82%") && text.contains("2026-09-30"));
    }

    #[test]
    fn empty_unknown_and_non_json_datasets_stay_readable() {
        assert!(shown("USA Spending", r#"{"data":[]}"#).contains("No records"));
        assert!(shown("Peers", r#"["CIEN","VSAT"]"#).contains("CIEN"));
        assert_eq!(shown("Company News", "Error: 403"), "Error: 403");
        assert!(shown("Company News", r#"[{"id":1}]"#).contains('-'));
    }

    #[test]
    fn prose_puts_labels_on_their_own_line() {
        let lines = prose_lines("BOTTOM LINE: steady growth\nNote: mixed", 40);
        let text: Vec<String> = lines.iter().map(Line::to_string).collect();
        assert_eq!(text, ["BOTTOM LINE", "steady growth", "Note: mixed"]);
    }
}
