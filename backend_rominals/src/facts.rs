//! Turns everything the app has loaded about a stock into short facts for the
//! model, each marked good, bad or neutral by the rules below. No network
//! here, and no opinions of the model: it only gets to pick from these facts
//! and put them into words.
//!
//! The limits are rules of thumb. They decide which heading a fact may be
//! used under, not whether the stock is a buy.

use crate::analysts::{Rating, Side};
use crate::api::finnhub::{BACKDROP_TITLE, FinnhubDatasetSnapshot, OUTLOOK_TITLE};
use crate::api::google_news::{COMPANY_TOPIC, Impact, Story, is_about};
use crate::api::news::{COMPANY_NEWS_TITLE, parse_news};
use crate::api::ninjas;
use crate::api::yahoo::{DailyHistory, Meta, percent_change};
use crate::forecast::Forecast;
use crate::guard::{Lean, Scope, Sheet};
use crate::quant::{Outlook, RANGE_DAYS};
use crate::technical::{BENCHMARK, Direction, Facts, Zone};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde_json::Value;

/// How far back insider trades, filings and ratings are counted.
const RECENT_DAYS: i64 = 90;
/// Congress has 45 days to report a trade, and layoffs are planned ahead.
const SLOW_DAYS: i64 = 180;
const MAX_RATINGS: usize = 4;
/// From each of the company's and the market's headlines.
const MAX_HEADLINES: usize = 6;
/// A change in the 10-year yield over 30 days that matters, in points.
const YIELD_MOVE: f64 = 0.1;

/// What a load has found. Anything can be missing.
pub(crate) struct Found<'a> {
    pub(crate) ticker: &'a str,
    pub(crate) today: NaiveDate,
    pub(crate) meta: Option<&'a Meta>,
    pub(crate) technical: Option<&'a Facts>,
    pub(crate) outlook: Option<&'a Outlook>,
    pub(crate) forecast: Option<&'a Forecast>,
    pub(crate) datasets: &'a [FinnhubDatasetSnapshot],
    pub(crate) movers: &'a [Story],
    /// Saved Wall Street ratings of this stock.
    pub(crate) ratings: &'a [Rating],
    /// `ROMINALS_COMP_TICKER` and its prices.
    pub(crate) comparison: Option<(&'a str, &'a DailyHistory)>,
}

struct Builder<'a> {
    found: &'a Found<'a>,
    sheet: Sheet,
}

/// Adds facts about the company or about the market around it.
impl Builder<'_> {
    fn micro(&mut self, lean: Lean, source: &str, text: impl Into<String>) {
        self.sheet.add(Scope::Micro, lean, source, text.into());
    }

    fn market(&mut self, lean: Lean, source: &str, text: impl Into<String>) {
        self.sheet.add(Scope::Macro, lean, source, text.into());
    }

    fn miss(&mut self, what: &str) {
        self.sheet.miss(Scope::Micro, what);
    }

    /// A panel's text, unless it failed.
    fn text(&self, title: &str) -> Option<&str> {
        self.found
            .datasets
            .iter()
            .find(|dataset| dataset.title == title && !dataset.is_error)
            .map(|dataset| dataset.content.as_str())
    }

    fn json(&self, title: &str) -> Option<Value> {
        serde_json::from_str(self.text(title)?).ok()
    }

    /// The rows of a panel, which some endpoints wrap in `data`.
    fn rows(&self, title: &str) -> Option<Vec<Value>> {
        match self.json(title)? {
            Value::Array(rows) => Some(rows),
            mut wrapped => match wrapped["data"].take() {
                Value::Array(rows) => Some(rows),
                _ => None,
            },
        }
    }

    /// Whether `row[key]` is a day within the last `days`.
    fn recent(&self, row: &Value, key: &str, days: i64) -> bool {
        day(&row[key]).is_some_and(|date| {
            (self.found.today - Duration::days(days)..=self.found.today).contains(&date)
        })
    }
}

/// `limits` are the value below which a figure is bad and above which it is
/// good.
fn lean_of(value: f64, (bad, good): (f64, f64)) -> Lean {
    if value >= good {
        Lean::Good
    } else if value <= bad {
        Lean::Bad
    } else {
        Lean::Neutral
    }
}

fn direction(direction: Direction) -> Lean {
    match direction {
        Direction::Up => Lean::Good,
        Direction::Down => Lean::Bad,
        Direction::Mixed => Lean::Neutral,
    }
}

fn day(value: &Value) -> Option<NaiveDate> {
    value.as_str()?.get(..10)?.parse().ok()
}

fn number(value: &Value) -> Option<f64> {
    value.as_f64().or_else(|| value.as_str()?.parse().ok())
}

/// `-1234567890` -> `-$1.23 billion`.
fn money(value: f64) -> String {
    let sign = if value < 0.0 { "-" } else { "" };
    let size = value.abs();
    let (size, unit) = match size {
        size if size >= 1e12 => (size / 1e12, " trillion"),
        size if size >= 1e9 => (size / 1e9, " billion"),
        size if size >= 1e6 => (size / 1e6, " million"),
        size if size >= 1e3 => (size / 1e3, " thousand"),
        size => return format!("{sign}${size:.0}"),
    };
    format!("{sign}${size:.2}{unit}")
}

/// `-3.21` -> `fell 3.2%`: a model turns a bare minus into "dropped -3.2%".
fn moved(percent: f64) -> String {
    let verb = if percent < 0.0 { "fell" } else { "rose" };
    format!("{verb} {:.1}%", percent.abs())
}

/// The first number after `label:` in a panel's text.
fn after(text: &str, label: &str) -> Option<f64> {
    let line = text
        .lines()
        .find_map(|line| line.trim().strip_prefix(label)?.strip_prefix(':'))?;
    line.trim()
        .split(|letter: char| !matches!(letter, '0'..='9' | '.' | '-' | '+'))
        .next()?
        .parse()
        .ok()
}

fn line_after<'a>(text: &'a str, label: &str) -> Option<&'a str> {
    text.lines()
        .find_map(|line| line.trim().strip_prefix(label)?.strip_prefix(':'))
        .map(str::trim)
}

pub(crate) fn sheet(found: &Found) -> Sheet {
    let mut builder = Builder {
        found,
        sheet: Sheet::default(),
    };
    builder.price();
    builder.chart();
    builder.forecast();
    builder.outlook();
    builder.surprises();
    builder.annual_report();
    builder.wall_street();
    builder.insiders();
    builder.short_interest();
    builder.congress();
    builder.holders();
    builder.layoffs();
    builder.company_files();
    builder.backdrop();
    builder.headlines();
    builder.sheet
}

impl Builder<'_> {
    fn price(&mut self) {
        let Some(meta) = self.found.meta else {
            return self.miss("live price");
        };
        if let Some(price) = meta.regular_market_price {
            let change = percent_change(Some(price), meta.chart_previous_close);
            let today = change.map_or(String::new(), |change| {
                format!(", {change:+.2}% since the close before")
            });
            self.micro(
                lean_of(change.unwrap_or(0.0), (-2.0, 2.0)),
                "price",
                format!("The share price is {price:.2}{today}"),
            );
        }
        if let (Some(price), Some(low), Some(high)) = (
            meta.regular_market_price,
            meta.fifty_two_week_low,
            meta.fifty_two_week_high,
        ) && high > low
            && low > 0.0
        {
            self.micro(
                Lean::Neutral,
                "price",
                format!(
                    "The 52-week range is {low:.2} to {high:.2}; the price is {:.0}% below the high \
                     and {:.0}% above the low",
                    ((1.0 - price / high) * 100.0).max(0.0),
                    ((price / low - 1.0) * 100.0).max(0.0)
                ),
            );
        }
    }

    fn chart(&mut self) {
        let Some(facts) = self.found.technical else {
            return self.miss("chart analysis");
        };
        let trend = match facts.trend {
            Direction::Up => "up",
            Direction::Down => "down",
            Direction::Mixed => "unclear",
        };
        self.micro(
            direction(facts.trend),
            "chart",
            format!("The chart trend is {trend}"),
        );
        for (days, average) in facts.averages {
            if let Some(average) = average
                && days >= 50
            {
                let above = facts.close >= average;
                self.micro(
                    // Right at the average says nothing either way.
                    lean_of((facts.close / average - 1.0) * 100.0, (-1.0, 1.0)),
                    "chart",
                    format!(
                        "The last close of {:.2} is {} the {days}-day average of {average:.2}",
                        facts.close,
                        if above { "above" } else { "below" }
                    ),
                );
            }
        }
        if let Some(change) = facts.quarter {
            self.micro(
                lean_of(change.stock - change.benchmark, (-3.0, 3.0)),
                "chart",
                format!(
                    "Over 3 months the shares {}, while the US market ({BENCHMARK}) {}",
                    moved(change.stock),
                    moved(change.benchmark)
                ),
            );
        }
        if let (Some((name, prices)), Some(change)) = (self.found.comparison, facts.quarter)
            && let Some(other) = quarter_change(prices)
        {
            self.micro(
                lean_of(change.stock - other, (-3.0, 3.0)),
                "chart",
                format!(
                    "Over 3 months the shares {}, while {name} {}",
                    moved(change.stock),
                    moved(other)
                ),
            );
        }
        if let Some(rsi) = facts.rsi {
            let (lean, meaning) = match rsi {
                rsi if rsi >= 70.0 => (Lean::Bad, "overbought: it has risen very fast"),
                rsi if rsi <= 30.0 => (Lean::Neutral, "oversold: it has fallen very fast"),
                _ => (Lean::Neutral, "neither overbought nor oversold"),
            };
            self.micro(lean, "chart", format!("The RSI is {rsi:.1}, {meaning}"));
        }
        let mut level = |name: &str, zones: &[Zone]| {
            if let Some(zone) = zones.first() {
                self.micro(
                    Lean::Neutral,
                    "chart",
                    format!("The nearest {name} is {:.2} to {:.2}", zone.low, zone.high),
                );
            }
        };
        level("support", &facts.supports);
        level("resistance", &facts.resistances);
        self.micro(
            Lean::Neutral,
            "earnings",
            format!("Next earnings report: {}", facts.earnings),
        );
        if let Some(outlook) = self.found.outlook {
            self.micro(
                Lean::Neutral,
                "price history",
                format!(
                    "A usual daily move is now about {:.1}% up or down{}; simulated prices {RANGE_DAYS} \
                     trading days ahead are mostly between {:.2} and {:.2}",
                    outlook.usual_move,
                    outlook.regime.map_or(String::new(), |regime| format!(
                        ", a {} phase",
                        regime.name().to_lowercase()
                    )),
                    outlook.range.0,
                    outlook.range.1
                ),
            );
        }
    }

    fn forecast(&mut self) {
        let price = self.found.meta.and_then(|meta| meta.regular_market_price);
        let (Some(forecast), Some(price)) = (self.found.forecast, price) else {
            return self.miss("price targets");
        };
        let gap = |target: f64| (target / price - 1.0) * 100.0;
        let words = |target: f64| {
            let gap = gap(target);
            let side = if gap >= 0.0 { "above" } else { "below" };
            format!("{:.0}% {side} the price", gap.abs())
        };
        match &forecast.target {
            Ok(target) => self.micro(
                lean_of(gap(target.average), (-5.0, 10.0)),
                "analysts",
                format!(
                    "Analysts' average 12-month target is {:.2}, {}; the targets go from {:.2} to {:.2}",
                    target.average,
                    words(target.average),
                    target.low,
                    target.high
                ),
            ),
            Err(_) => self.miss("analysts' price target"),
        }
        if let Some(estimate) = &forecast.estimate
            && let Some((low, high)) = estimate.range
        {
            // Not validated, so it must not count for or against the stock.
            self.micro(
                Lean::Neutral,
                "app's estimate",
                format!(
                    "The app's own 12-month estimate is {} and goes from {low:.2} to {high:.2}, with {}",
                    forecast.validation.label(),
                    estimate.why
                ),
            );
        }
        if let Some(ratings) = forecast.ratings {
            let all = (ratings.buy + ratings.hold + ratings.sell) as f64;
            let share = |count: i64| count as f64 / all;
            let lean = if share(ratings.sell) >= 0.2 {
                Lean::Bad
            } else if share(ratings.buy) >= 0.6 {
                Lean::Good
            } else {
                Lean::Neutral
            };
            self.micro(
                lean,
                "analysts",
                format!(
                    "Analysts' ratings: {} buy, {} hold, {} sell",
                    ratings.buy, ratings.hold, ratings.sell
                ),
            );
        }
    }

    /// Valuation and growth, from the text of the Outlook panel.
    fn outlook(&mut self) {
        let Some(text) = self.text(OUTLOOK_TITLE).map(str::to_string) else {
            return self.miss("valuation and growth");
        };
        let pe = after(&text, "Price / earnings");
        let next = after(&text, "Price / next year's earnings");
        if let Some(value) = pe {
            let lean = match value {
                value if value >= 35.0 => Lean::Bad,
                value if value <= 15.0 => Lean::Good,
                _ => Lean::Neutral,
            };
            let word = match lean {
                Lean::Bad => ", which is expensive",
                Lean::Good => ", which is cheap",
                Lean::Neutral => "",
            };
            let next = next.map_or(String::new(), |next| {
                format!(", and {next:.2} times next year's expected earnings")
            });
            self.micro(
                lean,
                "valuation",
                format!("The price is {value:.2} times earnings{word}{next}"),
            );
        } else if let Some(next) = next {
            self.micro(
                if next >= 35.0 {
                    Lean::Bad
                } else {
                    Lean::Neutral
                },
                "valuation",
                format!("The price is {next:.2} times next year's expected earnings"),
            );
        }
        if let Some(value) = after(&text, "Price / sales") {
            self.micro(
                if value >= 10.0 {
                    Lean::Bad
                } else {
                    Lean::Neutral
                },
                "valuation",
                format!("The price is {value:.2} times sales"),
            );
        }
        if let Some(value) = after(&text, "Enterprise value / EBITDA") {
            self.micro(
                if value >= 25.0 {
                    Lean::Bad
                } else {
                    Lean::Neutral
                },
                "valuation",
                format!("Enterprise value is {value:.2} times EBITDA"),
            );
        }
        if let Some(value) = after(&text, "Revenue growth, year on year") {
            let verb = if value < 0.0 { "fell" } else { "grew" };
            self.micro(
                lean_of(value, (0.0, 10.0)),
                "growth",
                format!("Revenue {verb} {:.2}% in the last 12 months", value.abs()),
            );
        }
        if let Some(value) = after(&text, "Net margin") {
            let text = if value < 0.0 {
                format!("The company loses money: its net margin is {value:.2}%")
            } else {
                format!("The company keeps {value:.2}% of its sales as profit (net margin)")
            };
            self.micro(lean_of(value, (0.0, 15.0)), "margins", text);
        }
        if let Some(value) = after(&text, "Gross margin") {
            self.micro(
                lean_of(value, (15.0, 50.0)),
                "margins",
                format!("The gross margin is {value:.2}%"),
            );
        }
        if let Some(value) = after(&text, "Debt / equity") {
            let (lean, word) = match value {
                value if value >= 2.0 => (Lean::Bad, "high debt"),
                value if (0.0..=0.5).contains(&value) => (Lean::Good, "low debt"),
                _ => (Lean::Neutral, "moderate debt"),
            };
            self.micro(
                lean,
                "balance sheet",
                format!("Debt is {value:.2} times equity, {word}"),
            );
        }
    }

    fn surprises(&mut self) {
        let Some(mut rows) = self.rows("Earnings Surprises") else {
            return self.miss("past earnings");
        };
        rows.retain(|row| row["surprisePercent"].is_number());
        rows.sort_by(|left, right| right["period"].as_str().cmp(&left["period"].as_str()));
        rows.truncate(4);
        let Some(latest) = rows.first() else {
            return self.miss("past earnings");
        };
        let percent = |row: &Value| row["surprisePercent"].as_f64().unwrap_or(0.0);
        let beats = rows.iter().filter(|row| percent(row) > 0.0).count();
        let last = percent(latest);
        let side = if last >= 0.0 { "above" } else { "below" };
        // Against an estimate near zero the percentage means nothing.
        let size = if last.abs() <= 100.0 {
            format!("{:.1}% {side}", last.abs())
        } else {
            format!("far {side}")
        };
        let text = format!(
            "Earnings beat estimates in {beats} of the last {} quarters; the latest was {size}",
            rows.len()
        );
        let lean = match (beats * 4 / rows.len(), last >= 0.0) {
            (3.., true) => Lean::Good,
            (0..=1, _) | (_, false) => Lean::Bad,
            _ => Lean::Neutral,
        };
        self.micro(lean, "earnings", text);
    }

    /// From the company's last annual report to the SEC.
    fn annual_report(&mut self) {
        let Some(report) = self
            .rows("Financials Reported")
            .and_then(|rows| rows.into_iter().next())
        else {
            return self.miss("annual report");
        };
        let value = |part: &str, names: &[&str]| {
            let rows = report["report"][part].as_array()?;
            names.iter().find_map(|name| {
                rows.iter().find(|row| {
                    row["concept"]
                        .as_str()
                        .is_some_and(|concept| concept.rsplit('_').next() == Some(name))
                })?["value"]
                    .as_f64()
            })
        };
        let year = report["year"].as_i64().unwrap_or_default();
        let operating = value("cf", &["NetCashProvidedByUsedInOperatingActivities"]);
        let spent = value(
            "cf",
            &[
                "PaymentsToAcquirePropertyPlantAndEquipment",
                "PaymentsToAcquireProductiveAssets",
            ],
        );
        if let (Some(operating), Some(spent)) = (operating, spent) {
            let free = operating - spent.abs();
            self.micro(
                lean_of(free, (0.0, 1.0)),
                "annual report",
                format!(
                    "Free cash flow was {} in fiscal {year}: {} from operations less {} of investment",
                    money(free),
                    money(operating),
                    money(spent.abs())
                ),
            );
        } else if let Some(operating) = operating {
            self.micro(
                lean_of(operating, (0.0, 1.0)),
                "annual report",
                format!(
                    "Operations brought in {} of cash in fiscal {year}",
                    money(operating)
                ),
            );
        }
        let cash = value("bs", &["CashAndCashEquivalentsAtCarryingValue"]);
        let debt: Vec<f64> = [
            "LongTermDebtNoncurrent",
            "LongTermDebtCurrent",
            "DebtCurrent",
            "ShortTermBorrowings",
            "CommercialPaper",
        ]
        .iter()
        .filter_map(|name| value("bs", &[name]))
        .collect();
        if let Some(cash) = cash
            && !debt.is_empty()
        {
            self.micro(
                Lean::Neutral,
                "annual report",
                format!(
                    "At the end of fiscal {year} it had {} of cash, not counting securities, and {} of debt",
                    money(cash),
                    money(debt.iter().sum())
                ),
            );
        }
    }

    /// The upgrades, downgrades and other ratings the app has saved.
    fn wall_street(&mut self) {
        let since = (Utc::now() - Duration::days(RECENT_DAYS)).timestamp();
        let mut ratings: Vec<&Rating> = self
            .found
            .ratings
            .iter()
            .filter(|rating| rating.at >= since && rating.firm.is_some() && rating.grade.is_some())
            .collect();
        ratings.sort_by_key(|rating| std::cmp::Reverse(rating.at));
        for rating in ratings.into_iter().take(MAX_RATINGS) {
            let lean = match (rating.action.as_deref(), rating.side()) {
                (Some("upgrade"), _) | (_, Some(Side::Buy)) => Lean::Good,
                (Some("downgrade"), _) | (_, Some(Side::Sell)) => Lean::Bad,
                _ => Lean::Neutral,
            };
            let target = rating
                .target
                .map_or(String::new(), |target| format!(", target {target:.2}"));
            let text = format!(
                "{} on {}: {}{target}",
                rating.firm.as_deref().unwrap_or_default(),
                short_day(rating.at),
                rating.what()
            );
            self.micro(lean, "Wall Street ratings", text);
        }
    }

    /// Trades at the market price only: awards, options and taxes say little.
    fn insiders(&mut self) {
        let Some(rows) = self.rows("Insider Transactions") else {
            return self.miss("insider trades");
        };
        let total = |code: &str| {
            rows.iter()
                .filter(|row| {
                    row["transactionCode"] == code
                        && row["isDerivative"] != true
                        && self.recent(row, "transactionDate", RECENT_DAYS)
                })
                .filter_map(|row| {
                    Some(row["change"].as_f64()?.abs() * row["transactionPrice"].as_f64()?)
                })
                .fold((0, 0.0), |(count, sum), value| (count + 1, sum + value))
        };
        let (buys, bought) = total("P");
        let (sales, sold) = total("S");
        let (lean, text) = match (buys, sales) {
            (0, 0) => (
                Lean::Neutral,
                format!("Insiders reported no market trades in {RECENT_DAYS} days"),
            ),
            (0, _) => (
                if sold >= 1e7 {
                    Lean::Bad
                } else {
                    Lean::Neutral
                },
                format!(
                    "Insiders sold {} of shares in {RECENT_DAYS} days and bought none; such sales are \
                     often planned long before",
                    money(sold)
                ),
            ),
            _ => (
                if bought > sold {
                    Lean::Good
                } else {
                    Lean::Neutral
                },
                format!(
                    "Insiders bought {} and sold {} of shares in {RECENT_DAYS} days",
                    money(bought),
                    money(sold)
                ),
            ),
        };
        self.micro(lean, "insiders", text);
    }

    fn short_interest(&mut self) {
        let Some(text) = self.text(ninjas::SHORT_TITLE).map(str::to_string) else {
            return self.miss("short interest");
        };
        let Some(percent) = line_after(&text, "SHORT INTEREST").and_then(|line| {
            let (before, _) = line.split_once("% of all shares")?;
            before.rsplit(' ').next()?.parse::<f64>().ok()
        }) else {
            return;
        };
        let change = after(&text, "Change from the report before")
            .map_or(String::new(), |change| {
                format!(", {change:+.1}% from the report before")
            });
        self.micro(
            if percent >= 10.0 {
                Lean::Bad
            } else {
                Lean::Neutral
            },
            "short interest",
            format!("{percent:.1}% of all shares are sold short{change}"),
        );
    }

    fn congress(&mut self) {
        let Some(rows) = self.rows(ninjas::CONGRESS_TITLE) else {
            return self.miss("trades by members of Congress");
        };
        let count = |word: &str| {
            rows.iter()
                .filter(|row| {
                    self.recent(row, "transaction_date", SLOW_DAYS)
                        && row["transaction_type"]
                            .as_str()
                            .is_some_and(|kind| kind.to_lowercase().contains(word))
                })
                .count()
        };
        let (bought, sold) = (count("purchase"), count("sale"));
        if bought + sold > 0 {
            self.micro(
                Lean::Neutral,
                "Congress trades",
                format!(
                    "Members of Congress reported {bought} purchases and {sold} sales in {SLOW_DAYS} days"
                ),
            );
        }
    }

    fn holders(&mut self) {
        let Some(rows) = self.rows(ninjas::HOLDERS_TITLE) else {
            return self.miss("big holders");
        };
        let mut holders: Vec<(&str, f64)> = rows
            .iter()
            .filter_map(|row| Some((row["manager_name"].as_str()?, number(&row["market_value"])?)))
            .collect();
        holders.sort_by(|left, right| right.1.total_cmp(&left.1));
        let names: Vec<&str> = holders.iter().take(3).map(|(name, _)| *name).collect();
        if !names.is_empty() {
            self.micro(
                Lean::Neutral,
                "big holders",
                format!("Among the biggest reported holders: {}", names.join(", ")),
            );
        }
    }

    fn layoffs(&mut self) {
        let Some(rows) = self.rows(ninjas::LAYOFFS_TITLE) else {
            return self.miss("layoff notices");
        };
        let recent: Vec<&Value> = rows
            .iter()
            .filter(|row| self.recent(row, "date", SLOW_DAYS))
            .collect();
        let workers: f64 = recent
            .iter()
            .filter_map(|row| number(&row["workers"]))
            .sum();
        if workers > 0.0 {
            self.micro(
                Lean::Bad,
                "layoff notices",
                format!(
                    "{} layoff notices in {SLOW_DAYS} days cover {workers:.0} workers",
                    recent.len()
                ),
            );
        }
    }

    /// What it is, and what it filed.
    fn company_files(&mut self) {
        if let Some(profile) = self.json("Stock Profile")
            && let Some(industry) = profile["finnhubIndustry"].as_str()
        {
            let size = profile["marketCapitalization"]
                .as_f64()
                .map_or(String::new(), |millions| {
                    format!(", worth {}", money(millions * 1e6))
                });
            let peers: Vec<String> = self
                .json("Peers")
                .and_then(|peers| serde_json::from_value(peers).ok())
                .unwrap_or_default();
            let own = profile["ticker"].as_str().unwrap_or_default();
            let peers: Vec<&str> = peers
                .iter()
                .map(String::as_str)
                .filter(|peer| *peer != own)
                .take(4)
                .collect();
            let peers = if peers.is_empty() {
                String::new()
            } else {
                format!("; similar companies: {}", peers.join(", "))
            };
            self.micro(
                Lean::Neutral,
                "profile",
                format!("Industry: {industry}{size}{peers}"),
            );
        }
        let count = |title: &str, key: &str, wanted: &dyn Fn(&Value) -> bool| {
            let rows = self.rows(title)?;
            let found = rows
                .iter()
                .filter(|row| wanted(row) && self.recent(row, key, RECENT_DAYS));
            Some(found.count()).filter(|count| *count > 0)
        };
        let filings = count("SEC Filings", "filedDate", &|row| row["form"] == "8-K");
        let patents = count("USPTO Patents", "filingDate", &|_| true);
        if let Some(count) = filings {
            self.micro(
                Lean::Neutral,
                "SEC filings",
                format!("It filed {count} reports of important events (8-K) in {RECENT_DAYS} days"),
            );
        }
        if let Some(count) = patents {
            self.micro(
                Lean::Neutral,
                "patents",
                format!("{count} of its patent applications were filed in {RECENT_DAYS} days"),
            );
        }
        let lobbying: f64 = self
            .rows("Stock Lobbying")
            .into_iter()
            .flatten()
            .filter_map(|row| number(&row["income"]).or_else(|| number(&row["expenses"])))
            .sum();
        if lobbying > 0.0 {
            self.micro(
                Lean::Neutral,
                "lobbying",
                format!(
                    "Lobbying reports of the last year add up to {}",
                    money(lobbying)
                ),
            );
        }
        let spending: f64 = self
            .rows("USA Spending")
            .into_iter()
            .flatten()
            .filter_map(|row| number(&row["totalValue"]))
            .sum();
        if spending > 0.0 {
            self.micro(
                Lean::Neutral,
                "government contracts",
                format!(
                    "Listed US government contracts add up to {}",
                    money(spending)
                ),
            );
        }
    }

    /// Rates, the economy and the sectors, from the text of that panel.
    fn backdrop(&mut self) {
        let Some(text) = self.text(BACKDROP_TITLE).map(str::to_string) else {
            return self
                .sheet
                .miss(Scope::Macro, "interest rates, inflation, jobs and sectors");
        };
        if let Some(line) = line_after(&text, "10-year")
            && let Some(level) = after(&text, "10-year")
            && let Some(change) = line
                .rsplit(", ")
                .next()
                .and_then(|part| part.split(' ').next()?.parse::<f64>().ok())
        {
            let (lean, meaning) = if change >= YIELD_MOVE {
                (Lean::Bad, ", which makes future profits worth less")
            } else if change <= -YIELD_MOVE {
                (Lean::Good, ", which makes future profits worth more")
            } else {
                (Lean::Neutral, "")
            };
            self.market(
                lean,
                "Treasury yields",
                format!(
                    "The 10-year Treasury yield is {level:.2}%, {change:+.2} points in 30 days{meaning}"
                ),
            );
        }
        if let Some(gap) = after(&text, "10-year minus 2-year") {
            let (lean, meaning) = if gap < 0.0 {
                (
                    Lean::Bad,
                    "below 2-year yields, often seen before recessions",
                )
            } else {
                (Lean::Neutral, "above 2-year yields, the normal order")
            };
            self.market(
                lean,
                "Treasury yields",
                format!("10-year yields are {:.2} points {meaning}", gap.abs()),
            );
        }
        for (label, name, unit) in [
            ("Fed funds rate", "The Fed's interest rate", "%"),
            ("Unemployment", "Unemployment", "%"),
        ] {
            let Some(line) = line_after(&text, label) else {
                continue;
            };
            let values: Vec<f64> = line
                .split(", ")
                .filter_map(|part| part.split([' ', '%']).next()?.parse().ok())
                .collect();
            let [now, before] = values[..] else {
                continue;
            };
            let change = now - before;
            let lean = if change.abs() < 1e-9 {
                Lean::Neutral
            } else if change > 0.0 {
                Lean::Bad
            } else {
                Lean::Good
            };
            let moved = match lean {
                Lean::Neutral => "unchanged from".to_string(),
                Lean::Bad => "up from".to_string(),
                Lean::Good => "down from".to_string(),
            };
            self.market(
                lean,
                "economy",
                format!("{name} was {now}{unit} in the latest month, {moved} {before}{unit}"),
            );
        }
        self.prices(&text);
        self.sectors(&text);
    }

    /// Inflation, from the two latest values of the price index.
    fn prices(&mut self, text: &str) {
        let values: Vec<f64> = line_after(text, "Consumer prices (CPI index)")
            .into_iter()
            .flat_map(|line| line.split(", "))
            .filter_map(|part| part.split(' ').next()?.parse().ok())
            .collect();
        let [now, before] = values[..] else {
            return;
        };
        let change = (now / before - 1.0) * 100.0;
        let lean = match change {
            change if change >= 0.35 => Lean::Bad,
            change if change <= 0.2 => Lean::Good,
            _ => Lean::Neutral,
        };
        self.market(
            lean,
            "economy",
            format!("Consumer prices {} in the latest month", moved(change)),
        );
    }

    fn sectors(&mut self, text: &str) {
        let sectors: Vec<(&str, f64)> = text
            .lines()
            .skip_while(|line| !line.starts_with("SECTORS"))
            .skip(1)
            .filter_map(|line| {
                let (name, change) = line.split_once(": ")?;
                Some((name, change.trim_end_matches('%').parse().ok()?))
            })
            .collect();
        let industry = self
            .json("Stock Profile")
            .and_then(|profile| profile["finnhubIndustry"].as_str().map(str::to_string));
        let own = industry.as_deref().and_then(sector_of);
        if let Some((name, change)) = sectors.iter().find(|(name, _)| Some(*name) == own) {
            let place = sectors.iter().filter(|(_, other)| other > change).count() + 1;
            self.market(
                lean_of(*change, (-0.5, 0.5)),
                "sectors",
                format!(
                    "Its sector, {name}, {} on the last trading day, number {place} of {} sectors",
                    moved(*change),
                    sectors.len()
                ),
            );
        }
        let rising = sectors.iter().filter(|(_, change)| *change > 0.0).count();
        if !sectors.is_empty() {
            self.market(
                lean_of(rising as f64 / sectors.len() as f64, (0.3, 0.7)),
                "sectors",
                format!(
                    "{rising} of {} sectors rose on the last trading day",
                    sectors.len()
                ),
            );
        }
    }

    /// The headlines with the judgement of the news check, or without one the
    /// latest about the company.
    fn headlines(&mut self) {
        let found = self.found;
        let judged: Vec<&Story> = found
            .movers
            .iter()
            .filter(|story| story.impact != Impact::Unrated)
            .collect();
        if judged.is_empty() {
            self.sheet.miss(Scope::Macro, "judged market headlines");
            self.miss("judged company headlines");
            let mut news = self
                .json(COMPANY_NEWS_TITLE)
                .map(|news| parse_news(&news))
                .unwrap_or_default();
            news.sort_by_key(|item| std::cmp::Reverse(item.datetime));
            for item in news.iter().take(MAX_HEADLINES) {
                self.micro(
                    Lean::Neutral,
                    &format!("news: {}", item.source),
                    format!(
                        "Headline of {}, not judged: \"{}\"",
                        short_day(item.datetime),
                        item.headline
                    ),
                );
            }
            return;
        }
        let name = found
            .meta
            .and_then(|meta| meta.long_name.as_deref().or(meta.short_name.as_deref()));
        for company in [true, false] {
            let stories = judged
                .iter()
                .filter(|story| {
                    let own = story.topic == COMPANY_TOPIC
                        || is_about(&story.headline, found.ticker, name);
                    own == company
                })
                .take(MAX_HEADLINES);
            for story in stories {
                let lean = match story.impact {
                    Impact::Up => Lean::Good,
                    Impact::Down => Lean::Bad,
                    Impact::Mixed | Impact::Unrated => Lean::Neutral,
                };
                let effect = match lean {
                    Lean::Good => "judged good for the stock",
                    Lean::Bad => "judged bad for the stock",
                    Lean::Neutral => "effect on the stock unclear",
                };
                let why = if story.reason.is_empty() {
                    String::new()
                } else {
                    format!(", {}", story.reason)
                };
                self.sheet.add(
                    if company { Scope::Micro } else { Scope::Macro },
                    lean,
                    &format!("news: {}", story.source),
                    format!(
                        "Headline of {}: \"{}\"; {effect}{why}",
                        short_day(story.datetime),
                        story.headline
                    ),
                );
            }
        }
        let count = |impact| judged.iter().filter(|story| story.impact == impact).count();
        let (good, bad, unclear) = (count(Impact::Up), count(Impact::Down), count(Impact::Mixed));
        let lean = if good >= 2 * bad.max(1) && good >= 3 {
            Lean::Good
        } else if bad >= 2 * good.max(1) && bad >= 3 {
            Lean::Bad
        } else {
            Lean::Neutral
        };
        self.micro(
            lean,
            "news count",
            format!(
                "The {} headlines that matter most, by effect on the stock: {good} good, {bad} bad, \
                 {unclear} unclear",
                judged.len()
            ),
        );
    }
}

fn short_day(time: i64) -> String {
    DateTime::<Utc>::from_timestamp(time, 0)
        .map(|time| time.format("%b %-d").to_string())
        .unwrap_or_default()
}

/// The change over the last 63 trading days, in percent.
fn quarter_change(prices: &DailyHistory) -> Option<f64> {
    let last = prices.bars.last()?.candle.close;
    let first = prices.bars.iter().rev().nth(63)?.candle.close;
    percent_change(Some(last), Some(first))
}

/// Finnhub's industry as one of FMP's sectors, where that is clear.
fn sector_of(industry: &str) -> Option<&'static str> {
    Some(match industry {
        "Technology" | "Semiconductors" | "Electrical Equipment" | "Communications" => "Technology",
        "Banking" | "Financial Services" | "Insurance" => "Financial Services",
        "Media" | "Telecommunication" => "Communication Services",
        "Pharmaceuticals" | "Biotechnology" | "Health Care" | "Life Sciences Tools & Services" => {
            "Healthcare"
        }
        "Energy" => "Energy",
        "Utilities" => "Utilities",
        "Real Estate" => "Real Estate",
        "Automobiles"
        | "Retail"
        | "Hotels, Restaurants & Leisure"
        | "Textiles, Apparel & Luxury Goods" => "Consumer Cyclical",
        "Beverages" | "Food Products" | "Tobacco" | "Consumer products" => "Consumer Defensive",
        "Aerospace & Defense"
        | "Airlines"
        | "Machinery"
        | "Logistics & Transportation"
        | "Road & Rail" => "Industrials",
        "Chemicals" | "Metals & Mining" | "Packaging" => "Basic Materials",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn panel(title: &str, content: String) -> FinnhubDatasetSnapshot {
        FinnhubDatasetSnapshot {
            title: title.to_string(),
            content,
            is_error: false,
        }
    }

    fn story(topic: &str, headline: &str, impact: Impact, reason: &str) -> Story {
        Story {
            topic: topic.to_string(),
            datetime: 1_798_300_000,
            headline: headline.to_string(),
            source: "Reuters".to_string(),
            url: String::new(),
            impact,
            reason: reason.to_string(),
        }
    }

    fn found<'a>(datasets: &'a [FinnhubDatasetSnapshot], movers: &'a [Story]) -> Found<'a> {
        Found {
            ticker: "AAPL",
            today: "2026-12-27".parse().unwrap(),
            meta: None,
            technical: None,
            outlook: None,
            forecast: None,
            datasets,
            movers,
            ratings: &[],
            comparison: None,
        }
    }

    /// The fact that has `part` in it.
    fn fact(sheet: &Sheet, part: &str) -> (Scope, Lean, String) {
        let fact = sheet
            .facts
            .iter()
            .find(|fact| fact.text.contains(part))
            .unwrap_or_else(|| panic!("no fact with {part}: {:#?}", sheet.facts));
        (fact.scope, fact.lean, fact.text.clone())
    }

    #[test]
    fn panels_become_short_facts_that_are_good_or_bad() {
        let trade = |code: &str, date: &str, derivative: bool| {
            json!({"transactionCode": code, "transactionDate": date, "change": -100_000,
                   "transactionPrice": 200.0, "isDerivative": derivative})
        };
        let row = |concept: &str, value: f64| json!({"concept": concept, "value": value});
        let panels = [
            panel(
                OUTLOOK_TITLE,
                "VALUATION AND GROWTH: last 12 months\nPrice / earnings: 38.01\n\
                 Revenue growth, year on year: -26.62%\nNet margin: 27.60%\nDebt / equity: 0.71"
                    .to_string(),
            ),
            panel(
                "Earnings Surprises",
                json!([
                    {"period": "2026-06-30", "surprisePercent": -0.9},
                    {"period": "2026-09-30", "surprisePercent": 3.64},
                    {"period": "2026-03-31", "surprisePercent": 1.1},
                    {"period": "2025-12-31", "surprisePercent": 4.2},
                ])
                .to_string(),
            ),
            panel(
                "Insider Transactions",
                json!({"data": [
                    trade("S", "2026-12-22", false),
                    trade("S", "2026-01-05", false),
                    trade("S", "2026-12-22", true),
                    trade("M", "2026-12-22", false),
                ]})
                .to_string(),
            ),
            panel(
                "Financials Reported",
                json!({"data": [{"year": 2026, "report": {
                    "cf": [
                        row("us-gaap_NetCashProvidedByUsedInOperatingActivities", 145.097e9),
                        row("us-gaap_PaymentsToAcquirePropertyPlantAndEquipment", 9.041e9),
                    ],
                    "bs": [],
                }}]})
                .to_string(),
            ),
        ];
        let sheet = sheet(&found(&panels, &[]));
        let check = |part: &str, lean| {
            let (scope, found, text) = fact(&sheet, part);
            assert_eq!((scope, found), (Scope::Micro, lean), "{text}");
            text
        };
        check("38.01 times earnings, which is expensive", Lean::Bad);
        check("Revenue fell 26.62%", Lean::Bad);
        check("keeps 27.60%", Lean::Good);
        check("0.71 times equity, moderate", Lean::Neutral);
        check(
            "3 of the last 4 quarters; the latest was 3.6% above",
            Lean::Good,
        );
        // Only the one recent sale at the market price counts.
        check("Insiders sold $20.00 million", Lean::Bad);
        check(
            "Free cash flow was $136.06 billion in fiscal 2026",
            Lean::Good,
        );
        // What did not load is said, not guessed.
        let missing: Vec<&str> = sheet
            .missing
            .iter()
            .map(|(_, what)| what.as_str())
            .collect();
        assert!(missing.contains(&"live price") && missing.contains(&"short interest"));
        assert!(!missing.contains(&"past earnings"));
    }

    #[test]
    fn the_backdrop_becomes_market_facts() {
        let panels = [
            panel(
                BACKDROP_TITLE,
                "TREASURY YIELDS, 2026-12-24:\n\
                 10-year: 5.04%, +0.01 points in a day, +0.13 points in 30 days\n\
                 10-year minus 2-year: -0.19 points\n\nECONOMY, LATEST MONTH:\n\
                 Consumer prices (CPI index): 339.000 in Nov 2026, 337.476 in Oct 2026\n\
                 Fed funds rate: 3.88% in Nov 2026, 3.88% in Oct 2026\n\
                 Unemployment: 4% in Nov 2026, 4.1% in Oct 2026\n\n\
                 SECTORS, AVERAGE NASDAQ STOCK ON 2026-12-24:\nEnergy: +1.08%\nTechnology: -0.75%"
                    .to_string(),
            ),
            panel(
                "Stock Profile",
                json!({"finnhubIndustry": "Semiconductors"}).to_string(),
            ),
        ];
        let sheet = sheet(&found(&panels, &[]));
        for (part, lean) in [
            (
                "yield is 5.04%, +0.13 points in 30 days, which makes",
                Lean::Bad,
            ),
            ("0.19 points below 2-year", Lean::Bad),
            ("Consumer prices rose 0.5%", Lean::Bad),
            (
                "interest rate was 3.88% in the latest month, unchanged",
                Lean::Neutral,
            ),
            (
                "Unemployment was 4% in the latest month, down from 4.1%",
                Lean::Good,
            ),
            (
                "Its sector, Technology, fell 0.8% on the last trading day, number 2 of 2",
                Lean::Bad,
            ),
        ] {
            let (scope, found, text) = fact(&sheet, part);
            assert_eq!((scope, found), (Scope::Macro, lean), "{text}");
        }
    }

    #[test]
    fn headlines_keep_the_judgement_they_were_given() {
        let movers = [
            story(
                "COMPANY",
                "iPhone sales fall",
                Impact::Down,
                "it sells less",
            ),
            story("AI CHIPS", "AAPL orders more chips", Impact::Up, ""),
            story("FED", "Fed holds rates", Impact::Mixed, "rates stay"),
        ];
        let sheet = sheet(&found(&[], &movers));
        let (scope, lean, text) = fact(&sheet, "iPhone sales fall");
        assert_eq!((scope, lean), (Scope::Micro, Lean::Bad));
        assert!(text.ends_with("judged bad for the stock, it sells less"));
        // About the company, though another search found it.
        assert_eq!(fact(&sheet, "orders more chips").0, Scope::Micro);
        assert_eq!(fact(&sheet, "Fed holds").0, Scope::Macro);
        assert!(
            fact(&sheet, "that matter most")
                .2
                .ends_with("1 good, 1 bad, 1 unclear")
        );
    }

    #[test]
    fn headlines_that_were_not_judged_say_so_and_take_no_side() {
        let news = json!([{"headline": "Apple sued", "source": "CNBC", "datetime": 1_798_300_000,
                           "summary": "", "url": "", "id": 1}]);
        let panels = [panel(COMPANY_NEWS_TITLE, news.to_string())];
        let unrated = [story("COMPANY", "Apple soars", Impact::Unrated, "")];
        let sheet = sheet(&found(&panels, &unrated));
        let (_, lean, text) = fact(&sheet, "Apple sued");
        assert_eq!(lean, Lean::Neutral);
        assert!(text.contains("not judged"));
        assert!(!sheet.facts.iter().any(|fact| fact.text.contains("soars")));
    }
}
