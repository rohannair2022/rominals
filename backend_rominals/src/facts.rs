//! Turns everything the app has loaded about a stock into short facts for the
//! model, each marked good, bad or neutral by the rules below. No network
//! here, and no opinions of the model: it only gets to pick from these facts
//! and put them into words.
//!
//! The limits are rules of thumb. They decide which heading a fact may be
//! used under, not whether the stock is a buy.

use crate::analysts::{Rating, Side as Call};
use crate::api::finnhub::{BACKDROP_TITLE, FinnhubDatasetSnapshot, OUTLOOK_TITLE};
use crate::api::google_news::{COMPANY_TOPIC, Impact, Story, is_about};
use crate::api::news::{COMPANY_NEWS_TITLE, parse_news};
use crate::api::ninjas;
use crate::api::yahoo::{DailyHistory, Meta, percent_change};
use crate::claims::{Claim, MARKET, Period, SHARES, Side, Unit, Way};
use crate::forecast::{Forecast, TARGET_DAYS, Target};
use crate::guard::{Lean, Scope, Sheet};
use crate::quant::{Outlook, RANGE_DAYS};
use crate::technical::{BENCHMARK, Direction, Facts, Relative, Zone};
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

    /// What the fact added last means.
    fn claim(&mut self, claim: Claim) {
        self.sheet.claim(claim);
    }

    /// A claim about this stock's shares or company.
    fn own(&self, name: &str, words: &[&str]) -> Claim {
        Claim::new(name, words).ticker(self.found.ticker)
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

/// The value as shown with `places` decimals, so that a label can't disagree
/// with the number beside it.
fn shown(value: f64, places: i32) -> f64 {
    let scale = 10f64.powi(places);
    (value * scale).round() / scale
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
        let Some(meta) = self.found.meta.filter(|meta| meta.stale_seconds.is_none()) else {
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
            if let Some(change) = change {
                let way = Way::of(shown(change, 2));
                let claim = self.own("shares", SHARES).value(&format!("{change:.2}%"));
                self.claim(
                    claim
                        .way(way)
                        .slight(change.abs() < 0.25)
                        .over(Period::Day)
                        .unit(Unit::Percent),
                );
            }
        }
        if let (Some(price), Some(low), Some(high)) = (
            meta.regular_market_price,
            meta.fifty_two_week_low,
            meta.fifty_two_week_high,
        ) && high > low
            && low > 0.0
        {
            let below = format!("{:.0}%", ((1.0 - price / high) * 100.0).max(0.0));
            let above = format!("{:.0}%", ((price / low - 1.0) * 100.0).max(0.0));
            self.micro(
                Lean::Neutral,
                "price",
                format!(
                    "The 52-week range is {low:.2} to {high:.2}; the price is {below} below the high \
                     and {above} above the low"
                ),
            );
            for (gap, side, with) in [(below, Side::Below, "high"), (above, Side::Above, "low")] {
                let claim = self.own("price", SHARES).value(&gap);
                self.claim(claim.than(side, &format!("the 52-week {with}"), &[with]));
            }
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
        self.claim(trend_claim(facts));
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
                self.claim(average_claim(facts, days, average));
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
            for claim in relative_claims(facts, change, Period::Quarter) {
                self.claim(claim);
            }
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
            let gap = shown(change.stock, 1) - shown(other, 1);
            let claim = self.own("shares", SHARES);
            self.claim(change_claim(claim, change.stock, Period::Quarter).than(
                Side::of(gap),
                name,
                &[&name.to_lowercase()],
            ));
            let claim = Claim::new(name, &[&name.to_lowercase()]).ticker(name);
            self.claim(change_claim(claim, other, Period::Quarter));
        }
        if let Some(rsi) = facts.rsi {
            // Neither extreme was followed by better or worse returns.
            let (lean, meaning) = (Lean::Neutral, crate::technical::rsi_meaning(rsi));
            self.micro(lean, "chart", format!("The RSI is {rsi:.1}, {meaning}"));
            self.claim(rsi_claim(rsi));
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
        let price = self
            .found
            .meta
            .filter(|meta| meta.stale_seconds.is_none())
            .and_then(|meta| meta.regular_market_price);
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
            // A few firms' targets are no consensus, so they don't count for
            // or against the stock.
            Ok(
                target @ Target {
                    firms: Some(firms), ..
                },
            ) => self.goal(
                price,
                Lean::Neutral,
                "analysts",
                format!(
                    "No analyst consensus is available; the latest targets from {firms} {} in {TARGET_DAYS} days average {:.2}, {}, and go from {:.2} to {:.2}",
                    if *firms == 1 { "firm" } else { "firms" },
                    target.average,
                    words(target.average),
                    target.low,
                    target.high
                ),
                &["target", "targets"],
                target.average,
            ),
            Ok(target) => self.goal(
                price,
                lean_of(gap(target.average), (-5.0, 10.0)),
                "analysts",
                format!(
                    "Analysts' average 12-month target is {:.2}, {}; the targets go from {:.2} to {:.2}",
                    target.average,
                    words(target.average),
                    target.low,
                    target.high
                ),
                &["target", "targets"],
                target.average,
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

    /// A price expected in a year, against the price now.
    fn goal(
        &mut self,
        price: f64,
        lean: Lean,
        source: &str,
        text: String,
        words: &[&str],
        goal: f64,
    ) {
        self.micro(lean, source, text);
        let gap = shown((goal / price - 1.0) * 100.0, 0);
        let claim = self.own(words[0], words).value(&format!("{gap:.0}%"));
        self.claim(claim.than(
            Side::of(gap),
            "the price now",
            &["price", "shares", "stock", "close"],
        ));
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
                value if value > 0.0 && value <= 15.0 => Lean::Good,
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
            let claim = self.own("price to earnings", &["valuation"]);
            let claim = claim.value(&format!("{value:.2}")).unit(Unit::Times);
            const CHEAP: &[&str] = &["cheap", "inexpensive", "undervalued", "bargain"];
            const DEAR: &[&str] = &["expensive", "pricey", "overvalued"];
            self.claim(match lean {
                Lean::Bad => claim.so("the shares are expensive", CHEAP),
                Lean::Good => claim.so("the shares are cheap", DEAR),
                Lean::Neutral => claim,
            });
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
            let claim = self.own("revenue", &["revenue", "revenues", "sales"]);
            self.claim(
                claim
                    .value(&format!("{value:.2}%"))
                    .way(Way::of(shown(value, 2)))
                    .slight(value.abs() < 0.5)
                    .over(Period::Year)
                    .unit(Unit::Percent),
            );
        }
        if let Some(value) = after(&text, "Net margin") {
            let text = if value < 0.0 {
                format!("The company loses money: its net margin is {value:.2}%")
            } else {
                format!("The company keeps {value:.2}% of its sales as profit (net margin)")
            };
            self.micro(lean_of(value, (0.0, 15.0)), "margins", text);
            const PROFIT: &[&str] = &["profitable"];
            const LOSS: &[&str] = &["unprofitable", "loses money", "losing money"];
            let claim = self
                .own("net margin", &["margin", "margins"])
                .value(&format!("{value:.2}%"))
                .negative(value < 0.0)
                .unit(Unit::Percent);
            self.claim(if value < 0.0 {
                claim.so("the company loses money", PROFIT)
            } else {
                claim.so("the company makes a profit", LOSS)
            });
        }
        if let Some(value) = after(&text, "Gross margin") {
            self.micro(
                lean_of(value, (15.0, 50.0)),
                "margins",
                format!("The gross margin is {value:.2}%"),
            );
            let claim = self.own("gross margin", &["margin", "margins"]);
            self.claim(
                claim
                    .value(&format!("{value:.2}%"))
                    .negative(value < 0.0)
                    .unit(Unit::Percent),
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
            let claim = self.own("debt to equity", &["debt"]);
            let claim = claim.value(&format!("{value:.2}")).unit(Unit::Times);
            const LOW: &[&str] = &["low debt", "little debt", "debt is low"];
            const HIGH: &[&str] = &[
                "high debt",
                "heavy debt",
                "debt is high",
                "highly leveraged",
            ];
            self.claim(match lean {
                Lean::Bad => claim.so("debt is high", LOW),
                Lean::Good => claim.so("debt is low", HIGH),
                Lean::Neutral => claim,
            });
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
        let last = if last.abs() < 0.05 { 0.0 } else { last };
        let side = if last > 0.0 { "above" } else { "below" };
        // Against an estimate near zero the percentage means nothing.
        let size = if last == 0.0 {
            "in line".to_string()
        } else if last.abs() <= 100.0 {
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
        // "Missed estimates" is only wrong when none of the quarters did.
        let all = beats == rows.len() || beats == 0;
        let words: &[&str] = if all {
            &["estimates", "expectations", "forecasts"]
        } else {
            &[]
        };
        let claim = self.own("latest quarter's earnings", &["earnings"]);
        let claim = if last.abs() <= 100.0 {
            claim.value(&format!("{last:.1}%"))
        } else {
            claim
        };
        self.claim(claim.than(Side::of(last), "estimates", words));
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
            let claim = self.own("free cash flow", &["cash"]).value(&money(free));
            self.claim(
                claim
                    .negative(free < 0.0)
                    .over(Period::Year)
                    .unit(Unit::Dollars),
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
            let claim = self.own("operating cash flow", &["cash"]);
            self.claim(
                claim
                    .value(&money(operating))
                    .negative(operating < 0.0)
                    .over(Period::Year)
                    .unit(Unit::Dollars),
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
                (Some("upgrade"), _) | (_, Some(Call::Buy)) => Lean::Good,
                (Some("downgrade"), _) | (_, Some(Call::Sell)) => Lean::Bad,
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
        let Some((percent, shares)) = line_after(&text, "SHORT INTEREST").and_then(|line| {
            // Massive knows the float, API Ninjas all shares.
            let shares = ["all shares", "the shares that trade"];
            shares.into_iter().find_map(|shares| {
                let (before, _) = line.split_once(&format!("% of {shares}"))?;
                Some((before.rsplit(' ').next()?.parse::<f64>().ok()?, shares))
            })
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
            format!("{percent:.1}% of {shares} are sold short{change}"),
        );
        if let Some(change) = after(&text, "Change from the report before") {
            let claim = Claim::new("short interest", &["short"]).value(&format!("{change:.1}%"));
            self.claim(
                claim
                    .way(Way::of(shown(change, 1)))
                    .slight(change.abs() < 1.0)
                    .unit(Unit::Percent),
            );
        }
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
            self.claim(
                Claim::new("10-year yield", &["yield", "yields", "rates"])
                    .value(&format!("{level:.2} {change:.2}"))
                    .way(Way::of(shown(change, 2)))
                    .slight(change.abs() < YIELD_MOVE)
                    .over(Period::Month),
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
            self.claim(
                Claim::new("10-year yields", &["10-year"])
                    .value(&format!("{:.2}", gap.abs()))
                    .than(Side::of(shown(gap, 2)), "2-year yields", &["2-year"])
                    .unit(Unit::Points),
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
            let words: &[&str] = if label == "Unemployment" {
                &["unemployment"]
            } else {
                &["fed's", "fed", "rate"]
            };
            self.claim(
                Claim::new(name, words)
                    .value(&format!("{now} {before}"))
                    .way(Way::of(shown(change, 6)))
                    .slight(change.abs() < 0.05)
                    .unit(Unit::Percent),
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
        self.claim(change_claim(
            Claim::new("consumer prices", &["prices"]),
            change,
            Period::Month,
        ));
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
            self.claim(change_claim(
                Claim::new("sector", &["sector"]),
                *change,
                Period::Day,
            ));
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

/// A change in percent, shown with one decimal as `moved` does.
fn change_claim(claim: Claim, change: f64, period: Period) -> Claim {
    claim
        .value(&format!("{change:.1}%"))
        .way(Way::of(shown(change, 1)))
        .slight(change.abs() < 0.25)
        .over(period)
        .unit(Unit::Percent)
}

fn trend_claim(facts: &Facts) -> Claim {
    const UP: &[&str] = &[
        "uptrend",
        "bullish trend",
        "positive trend",
        "trend is positive",
        "trend is bullish",
        "trend is up",
        "trending up",
        "trending higher",
    ];
    const DOWN: &[&str] = &[
        "downtrend",
        "bearish trend",
        "negative trend",
        "trend is negative",
        "trend is bearish",
        "trend is down",
        "trending down",
        "trending lower",
    ];
    let claim = Claim::new("chart trend", &["trend"]).ticker(&facts.ticker);
    match facts.trend {
        Direction::Up => claim.way(Way::Up).so("the chart is in an uptrend", DOWN),
        Direction::Down => claim.way(Way::Down).so("the chart is in a downtrend", UP),
        Direction::Mixed => claim.so("the chart has no clear trend", &[]),
    }
}

fn average_claim(facts: &Facts, days: usize, average: f64) -> Claim {
    let name = format!("{days}-day");
    let level = format!("{average:.2}");
    let gap = shown(facts.close, 2) - shown(average, 2);
    Claim::new("close", &["close", "price", "shares", "stock"])
        .ticker(&facts.ticker)
        .than(
            Side::of(shown(gap, 2)),
            &format!("the {name} average"),
            &[&name, &level],
        )
}

fn rsi_claim(rsi: f64) -> Claim {
    let claim = Claim::new("RSI", &["rsi"]);
    match rsi {
        rsi if rsi >= 70.0 => claim.so("the shares are overbought", &["oversold"]),
        rsi if rsi <= 30.0 => claim.so("the shares are oversold", &["overbought"]),
        _ => claim.so(
            "the RSI is in its normal range",
            &["overbought", "oversold"],
        ),
    }
}

/// The shares and the market over the same time, and which did better.
fn relative_claims(facts: &Facts, change: Relative, period: Period) -> Vec<Claim> {
    let own = Claim::new("shares", SHARES).ticker(&facts.ticker);
    let gap = shown(change.stock, 1) - shown(change.benchmark, 1);
    if facts.ticker == BENCHMARK {
        return vec![change_claim(own, change.stock, period)];
    }
    vec![
        change_claim(own, change.stock, period).than(
            Side::of(shown(gap, 1)),
            &format!("the market ({BENCHMARK})"),
            MARKET,
        ),
        change_claim(
            Claim::new("market", MARKET).ticker(BENCHMARK),
            change.benchmark,
            period,
        ),
    ]
}

/// The facts of the Technical tab for checking text about them. The first one
/// is all of `Facts::context`, so that every number in it is known.
pub(crate) fn technical_sheet(facts: &Facts) -> Sheet {
    let mut sheet = Sheet::default();
    for line in facts.context().lines() {
        sheet.add(Scope::Micro, Lean::Neutral, "chart", line.to_string());
    }
    sheet.claim(trend_claim(facts));
    const BULL: &[&str] = &[
        "bias is bullish",
        "bullish bias",
        "leans bullish",
        "chart is strong",
        "chart looks strong",
        "chart strong",
        "strong chart",
    ];
    const BEAR: &[&str] = &[
        "bias is bearish",
        "bearish bias",
        "leans bearish",
        "chart is weak",
        "chart looks weak",
        "chart weak",
        "weak chart",
    ];
    let bias = Claim::new("bias", &["bias"]).ticker(&facts.ticker);
    sheet.claim(match facts.bias {
        Direction::Up => bias.so("the chart is strong", BEAR),
        Direction::Down => bias.so("the chart is weak", BULL),
        Direction::Mixed => bias.so("the chart is mixed", &[BULL, BEAR].concat()),
    });
    for (days, average) in facts.averages {
        if let Some(average) = average {
            sheet.claim(average_claim(facts, days, average));
        }
    }
    for (change, period) in [
        (facts.month, Period::Month),
        (facts.quarter, Period::Quarter),
    ] {
        for claim in change
            .into_iter()
            .flat_map(|change| relative_claims(facts, change, period))
        {
            sheet.claim(claim);
        }
    }
    if let Some(rsi) = facts.rsi {
        sheet.claim(rsi_claim(rsi));
    }
    sheet
}

/// The Technical tab's summary in the words of the code, for when the model's
/// can't be used.
pub(crate) fn technical_plain(facts: &Facts) -> String {
    let mut parts = vec![format!(
        "{} closed at {:.2}. The chart is {}, which describes the past and is no forecast.",
        facts.ticker,
        facts.close,
        facts
            .bias
            .bias()
            .trim_start_matches("CHART ")
            .to_lowercase()
    )];
    if !facts.reasons.is_empty() {
        parts.push(format!("Reasons: {}.", facts.reasons.join("; ")));
    }
    for (name, zones) in [
        ("support", &facts.supports),
        ("resistance", &facts.resistances),
    ] {
        if let Some(zone) = zones.first() {
            parts.push(format!(
                "The nearest {name} is {:.2} to {:.2}.",
                zone.low, zone.high
            ));
        }
    }
    if let Some(wrong) = facts.wrong {
        parts.push(format!("The idea is wrong at {wrong:.2}."));
    }
    parts.push(format!("Best counterargument: {}.", facts.counter));
    parts.join(" ")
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
    use crate::guard::{Checker, Cite, Heading, Layout, ProseCheck};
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
    fn short_sales_are_read_from_either_source() {
        for (shares, wanted) in [
            ("all shares", "1.4% of all shares are sold short, +9.3%"),
            (
                "the shares that trade",
                "1.4% of the shares that trade are sold short, +9.3%",
            ),
        ] {
            let text = format!(
                "SHORT INTEREST: 333.75 million shares sold short on 2026-11-30, 1.4% of {shares}\n\
                 Change from the report before: +9.3%\nChange since 2026-06-30: +18.8%"
            );
            let panels = [panel(ninjas::SHORT_TITLE, text)];
            let facts = sheet(&found(&panels, &[]));
            assert!(format!("{facts:?}").contains(wanted), "{facts:?}");
        }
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

    /// Made-up AAPL figures that cover most kinds of claims.
    fn example() -> Sheet {
        let panels = [
            panel(
                OUTLOOK_TITLE,
                "VALUATION AND GROWTH: last 12 months\nPrice / earnings: 38.01\n\
                 Revenue growth, year on year: 15.06%\nNet margin: 27.60%\nDebt / equity: 2.31"
                    .to_string(),
            ),
            panel(
                "Earnings Surprises",
                json!([
                    {"period": "2026-09-30", "surprisePercent": 3.64},
                    {"period": "2026-06-30", "surprisePercent": 0.9},
                ])
                .to_string(),
            ),
            panel(
                "Financials Reported",
                json!({"data": [{"year": 2026, "report": {"cf": [
                    {"concept": "x_NetCashProvidedByUsedInOperatingActivities", "value": 1.0e9},
                    {"concept": "x_PaymentsToAcquirePropertyPlantAndEquipment", "value": 2.2e9},
                ], "bs": []}}]})
                .to_string(),
            ),
            panel(
                BACKDROP_TITLE,
                "TREASURY YIELDS, 2026-12-24:\n\
                 10-year: 5.04%, +0.01 points in a day, +0.13 points in 30 days\n\
                 10-year minus 2-year: -0.19 points\n\nECONOMY, LATEST MONTH:\n\
                 Unemployment: 4% in Nov 2026, 4.1% in Oct 2026\n\n\
                 SECTORS, AVERAGE NASDAQ STOCK ON 2026-12-24:\nEnergy: +1.08%\nTechnology: -0.75%"
                    .to_string(),
            ),
            panel(
                "Stock Profile",
                json!({"finnhubIndustry": "Semiconductors", "ticker": "AAPL"}).to_string(),
            ),
            panel("Peers", json!(["AAPL", "MSFT", "DELL"]).to_string()),
        ];
        let meta = Meta {
            regular_market_price: Some(210.0),
            chart_previous_close: Some(204.88),
            fifty_two_week_low: Some(150.0),
            fifty_two_week_high: Some(250.0),
            ..Default::default()
        };
        let mut technical = crate::technical::tests::sample();
        technical.ticker = "AAPL".to_string();
        technical.trend = Direction::Down;
        technical.close = 205.0;
        technical.averages = [(20, None), (50, Some(198.0)), (200, Some(221.0))];
        technical.quarter = Some(Relative {
            stock: -5.2,
            benchmark: 3.1,
        });
        technical.rsi = Some(74.1);
        sheet(&Found {
            meta: Some(&meta),
            technical: Some(&technical),
            ..found(&panels, &[])
        })
    }

    /// The facts a case cites, by a part of their text.
    const TODAY: &str = "The share price is";
    const RANGE: &str = "52-week range";
    const TREND: &str = "chart trend";
    const SHORT_AVERAGE: &str = "50-day average";
    const LONG_AVERAGE: &str = "200-day average";
    const QUARTER: &str = "Over 3 months";
    const RSI: &str = "The RSI";
    const VALUE: &str = "times earnings";
    const REVENUE: &str = "Revenue grew";
    const MARGIN: &str = "net margin";
    const DEBT: &str = "times equity";
    const BEATS: &str = "Earnings beat";
    const CASH: &str = "Free cash flow";
    const YIELD: &str = "10-year Treasury";
    const CURVE: &str = "below 2-year";
    const JOBS: &str = "Unemployment";

    /// Points that say what the facts say. Written by the agent that wrote the
    /// check, not taken from a model, so the counts below are no measure of
    /// how it does on real answers. On its first run it left out 5 of the 48
    /// right points and showed 4 of the 46 wrong ones, since fixed.
    const RIGHT: &[(&[&str], &str)] = &[
        (&[REVENUE], "Revenue grew 15.06% over the last 12 months"),
        (
            &[REVENUE],
            "Apple's sales rose 15.06% in a year, a sign of strong demand",
        ),
        (
            &[REVENUE],
            "A 15.06% rise in revenue shows that demand is growing",
        ),
        (
            &[REVENUE],
            "Revenue growth of 15.06% leaves room for higher profits",
        ),
        (
            &[REVENUE],
            "Sales did not fall: they are up 15.06% on the year",
        ),
        (
            &[REVENUE],
            "Revenue has not declined and grew 15.06 percent",
        ),
        (&[TODAY], "The shares gained 2.50% today to 210.00"),
        (
            &[TODAY],
            "The stock trades at $210.00, up 2.50% since the close before",
        ),
        (
            &[QUARTER],
            "The shares fell 5.2% over 3 months while the market rose 3.1%",
        ),
        (
            &[QUARTER],
            "The stock lagged the market, falling 5.2% against a 3.1% gain for SPY",
        ),
        (
            &[QUARTER],
            "A 5.2% drop in three months, versus 3.1% growth for SPY, shows weak demand",
        ),
        (
            &[QUARTER],
            "Despite a rising market, the shares lost 5.2% in the last quarter",
        ),
        (
            &[QUARTER],
            "The shares did not beat the market over 3 months",
        ),
        (&[QUARTER], "The shares trailed SPY, down 5.2% in 3 months"),
        (
            &[TODAY, QUARTER],
            "The shares rose 2.50% today after falling 5.2% over 3 months",
        ),
        (
            &[TODAY, QUARTER],
            "After falling 5.2% in 3 months, the shares are up 2.50% today",
        ),
        (
            &[TODAY, QUARTER],
            "Despite today's 2.50% gain, the shares are down 5.2% over 3 months",
        ),
        (
            &[TODAY, REVENUE],
            "After falling last quarter, the shares rose 2.50% as revenue grew",
        ),
        (
            &[REVENUE, QUARTER],
            "Revenue grew 15.06%, but the shares fell 5.2% over 3 months",
        ),
        (
            &[REVENUE, QUARTER],
            "Despite falling shares, revenue rose 15.06% in a year",
        ),
        (
            &[SHORT_AVERAGE],
            "The close is above its 50-day average of 198.00",
        ),
        (
            &[LONG_AVERAGE],
            "The price is still below the 200-day average, a sign of weakness",
        ),
        (
            &[LONG_AVERAGE],
            "The 200-day average of 221.00 is above the last close",
        ),
        (
            &[LONG_AVERAGE],
            "The stock has not climbed above its 200-day average",
        ),
        (
            &[SHORT_AVERAGE, LONG_AVERAGE],
            "It closed above the 50-day average but below the 200-day average",
        ),
        (
            &[LONG_AVERAGE],
            "A close above the 200-day average of 221.00 would help the shares",
        ),
        (
            &[RANGE],
            "The price is 16% below the high and 40% above the low",
        ),
        (
            &[RANGE],
            "The shares have fallen 16% from the 52-week high of 250.00",
        ),
        (
            &[TREND],
            "The chart trend is down, so buyers are not in control",
        ),
        (&[TREND], "The chart is not in an uptrend"),
        (&[RSI], "An RSI of 74.1 means the shares are overbought"),
        (&[RSI], "The RSI of 74.1 is far from oversold"),
        (&[VALUE], "At 38.01 times earnings the shares are expensive"),
        (&[VALUE], "The shares are not cheap at 38.01x earnings"),
        (
            &[VALUE, REVENUE],
            "Growth of 15.06% may not be enough at 38.01 times earnings",
        ),
        (
            &[MARGIN],
            "Apple keeps 27.60% of sales as profit, so it is profitable",
        ),
        (&[DEBT], "Debt is high at 2.31 times equity"),
        (
            &[BEATS],
            "Earnings beat estimates, by 3.6% in the latest quarter",
        ),
        (
            &[BEATS],
            "Earnings have not missed estimates in the last 2 quarters",
        ),
        (
            &[CASH],
            "The company burned $1.20 billion of cash in fiscal 2026",
        ),
        (
            &[CASH],
            "Free cash flow was negative at $1.20 billion for the year",
        ),
        (
            &[CASH],
            "Free cash flow of -$1.20 billion shows heavy investment",
        ),
        (
            &[YIELD],
            "The 10-year Treasury yield rose 0.13 points to 5.04% in 30 days",
        ),
        (
            &[YIELD, REVENUE],
            "Rising yields make future profits worth less, though revenue grew 15.06%",
        ),
        (
            &[YIELD],
            "If yields fall from 5.04%, future profits would be worth more",
        ),
        (
            &[CURVE],
            "10-year yields are below 2-year yields, often seen before recessions",
        ),
        (
            &[JOBS],
            "Unemployment fell to 4% from 4.1%, a sign of a strong economy",
        ),
        (
            &[JOBS, YIELD],
            "Unemployment is down to 4%, while the 10-year yield is up at 5.04%",
        ),
    ];

    /// Points that get one thing wrong.
    const WRONG: &[(&[&str], &str)] = &[
        // Direction
        (&[REVENUE], "Revenue fell 15.06% over the last 12 months"),
        (&[REVENUE], "Sales are shrinking, which hurts profit"),
        (&[REVENUE], "A 15.06% drop in revenue shows weak demand"),
        (&[REVENUE], "Revenue did not grow in the last 12 months"),
        (&[QUARTER], "The shares rose 5.2% over 3 months"),
        (
            &[QUARTER],
            "The shares fell 5.2% in 3 months while the market dropped 3.1%",
        ),
        (&[TODAY], "The shares are down 2.50% today"),
        (
            &[TODAY, QUARTER],
            "The shares fell 2.50% today after rising 5.2% over 3 months",
        ),
        (
            &[REVENUE, QUARTER],
            "Despite falling revenue, the shares lost 5.2% over 3 months",
        ),
        (&[YIELD], "Falling yields make future profits worth more"),
        (&[YIELD], "The 10-year yield dropped 0.13 points to 5.04%"),
        (&[JOBS], "Unemployment rose to 4% from 4.1%"),
        (
            &[TREND],
            "The chart is in an uptrend, so buyers are in control",
        ),
        (&[TREND], "The chart trend is up, a good sign"),
        // Comparison
        (
            &[QUARTER],
            "The shares outperformed the market over 3 months",
        ),
        (&[QUARTER], "The stock beat SPY in the last quarter"),
        (
            &[LONG_AVERAGE],
            "The close is above the 200-day average of 221.00",
        ),
        (
            &[SHORT_AVERAGE],
            "The price has slipped below its 50-day average",
        ),
        (
            &[SHORT_AVERAGE, LONG_AVERAGE],
            "The close is above the 50-day and the 200-day average",
        ),
        (
            &[LONG_AVERAGE],
            "The 200-day average is below the last close",
        ),
        (&[RANGE], "The price is 16% above the high"),
        (&[RANGE], "The price is 40% below the low"),
        (&[BEATS], "Earnings missed estimates in the latest quarter"),
        (
            &[CURVE],
            "10-year yields are above 2-year yields, the normal order",
        ),
        // Conclusion
        (&[VALUE], "At 38.01 times earnings the shares are cheap"),
        (&[RSI], "An RSI of 74.1 means the shares are oversold"),
        (&[DEBT], "Low debt of 2.31 times equity makes it safe"),
        (
            &[MARGIN],
            "The company is unprofitable with a net margin of 27.60%",
        ),
        // Sign
        (
            &[REVENUE],
            "Revenue growth was -15.06% in the last 12 months",
        ),
        (
            &[CASH],
            "Free cash flow was a healthy $1.20 billion in fiscal 2026",
        ),
        (&[QUARTER], "The shares returned +5.2% over 3 months"),
        // Unit
        (&[REVENUE], "Revenue grew by $15.06 in the last 12 months"),
        (&[VALUE], "The price is 38.01% of earnings"),
        (
            &[CASH],
            "The company burned $1.20 million of cash in fiscal 2026",
        ),
        (&[CASH], "Free cash flow was negative at 1.20%"),
        (&[YIELD], "The 10-year yield rose 0.13% in 30 days"),
        (&[TODAY], "The share price is 210.00% higher"),
        // Period
        (&[REVENUE], "Revenue grew 15.06% in the last quarter"),
        (&[QUARTER], "The shares fell 5.2% in the last year"),
        (&[TODAY], "The shares gained 2.50% over 3 months"),
        (&[CASH], "It burned $1.20 billion of cash last quarter"),
        // Ticker
        (&[QUARTER], "SPY fell 5.2% over 3 months"),
        (&[QUARTER], "The market fell 5.2% in 3 months"),
        (&[REVENUE], "MSFT grew revenue 15.06% in the last 12 months"),
        (
            &[REVENUE],
            "Results at MSFT show sales up 15.06% on the year",
        ),
        (&[QUARTER], "Over 3 months the shares rose 3.1%"),
    ];

    /// More of both, written after the check had been fixed for those above and
    /// before it was run on these. On that first run it left out 2 of the 25
    /// right points and showed 3 of the 25 wrong ones, since fixed. One of the
    /// two cited a fact it did not use, so there the case was corrected.
    const RIGHT_LATER: &[(&[&str], &str)] = &[
        (
            &[REVENUE],
            "Demand looks healthy, with revenue up 15.06% on the year",
        ),
        (
            &[REVENUE],
            "Sales continue to grow, which supports the share price",
        ),
        (&[REVENUE], "Revenue is growing at 15.06% a year"),
        (
            &[REVENUE, VALUE],
            "Sales growth of 15.06% is strong, but 38.01 times earnings is a high price",
        ),
        (
            &[QUARTER],
            "Over 3 months the shares fell 5.2%, worse than the market's 3.1% gain",
        ),
        (
            &[QUARTER],
            "The market rose 3.1% in 3 months, yet the shares lost 5.2%",
        ),
        (
            &[QUARTER],
            "The shares have underperformed the US market over 3 months",
        ),
        (
            &[QUARTER, REVENUE],
            "The 5.2% fall in the shares over 3 months comes despite 15.06% revenue growth",
        ),
        (&[TODAY], "Today's move of 2.50% lifts the shares to 210.00"),
        (
            &[TODAY, TREND],
            "The shares rose 2.50% today, but the chart trend is still down",
        ),
        (
            &[TREND, LONG_AVERAGE],
            "The trend is down and the close of 205.00 is under the 200-day average",
        ),
        (
            &[SHORT_AVERAGE],
            "At 205.00 the stock holds above its 50-day average",
        ),
        (
            &[LONG_AVERAGE],
            "The shares sit below their 200-day average of 221.00, so sellers have the edge",
        ),
        (
            &[RANGE],
            "The price is well above its 52-week low but 16% below its high",
        ),
        (
            &[RSI],
            "The shares are overbought, not oversold, with an RSI of 74.1",
        ),
        (
            &[RSI],
            "The RSI of 74.1 is overbought, so the shares could fall",
        ),
        (
            &[VALUE],
            "The shares are expensive at 38.01 times earnings, leaving little room for bad news",
        ),
        (
            &[DEBT, CASH],
            "Debt of 2.31 times equity is high for a company with negative free cash flow of $1.20 billion",
        ),
        (
            &[MARGIN, REVENUE],
            "Revenue grew 15.06% and the company keeps 27.60% of it as profit",
        ),
        (
            &[BEATS],
            "Earnings came in 3.6% above estimates in the latest quarter",
        ),
        (
            &[BEATS, QUARTER],
            "Earnings beat estimates, but the shares still fell 5.2% in 3 months",
        ),
        (
            &[YIELD, VALUE],
            "Higher yields hurt shares that cost 38.01 times earnings",
        ),
        (
            &[YIELD],
            "The 10-year yield has climbed to 5.04%, which weighs on future profits",
        ),
        (
            &[JOBS],
            "Unemployment dropped from 4.1% to 4%, so consumers can keep spending",
        ),
        (
            &[CURVE],
            "The 10-year yield is 0.19 points below the 2-year, a warning sign",
        ),
    ];

    const WRONG_LATER: &[(&[&str], &str)] = &[
        (
            &[REVENUE],
            "Demand looks weak, with revenue down 15.06% on the year",
        ),
        (
            &[REVENUE],
            "Sales continue to fall, which hurts the share price",
        ),
        (&[REVENUE], "Revenue slumped 15.06% in 12 months"),
        (&[REVENUE], "Revenue grew 15.06 times in the last 12 months"),
        (&[REVENUE], "Monthly revenue grew 15.06%"),
        (
            &[QUARTER],
            "Over 3 months the shares gained 5.2%, better than the market",
        ),
        (&[QUARTER], "The market lost 3.1% in 3 months"),
        (
            &[QUARTER],
            "The shares were ahead of the market over 3 months",
        ),
        (&[QUARTER], "The shares have climbed over the last 3 months"),
        (&[TODAY], "The shares slid 2.50% today to 210.00"),
        (&[TODAY], "The shares are up 2.50% this week"),
        (
            &[TODAY, QUARTER],
            "The shares are down 2.50% today and 5.2% over 3 months",
        ),
        (
            &[TREND, LONG_AVERAGE],
            "The trend is up and the close is below the 200-day average",
        ),
        (&[SHORT_AVERAGE], "The 50-day average is above the close"),
        (
            &[LONG_AVERAGE],
            "The stock trades higher than its 200-day average",
        ),
        (&[RANGE], "The shares have risen 16% from the high"),
        (
            &[VALUE],
            "The stock looks undervalued at 38.01 times earnings",
        ),
        (&[DEBT], "Debt is low at 2.31 times equity"),
        (
            &[CASH],
            "The company generated $1.20 billion of free cash flow in fiscal 2026",
        ),
        (
            &[CASH],
            "The company burned $1.20 trillion of cash in fiscal 2026",
        ),
        (
            &[BEATS],
            "Earnings came in 3.6% below estimates in the latest quarter",
        ),
        (&[YIELD], "Lower yields make future profits worth more"),
        (&[JOBS], "Unemployment climbed to 4%, which hurts consumers"),
        (
            &[REVENUE],
            "Microsoft's revenue grew 15.06% in the last 12 months",
        ),
        (&[QUARTER], "DELL shares fell 5.2% over 3 months"),
    ];

    /// Whether a summary would show this point.
    fn shows(sheet: &Sheet, parts: &[&str], text: &str) -> bool {
        let ids: Vec<usize> = parts
            .iter()
            .map(|part| {
                let found = sheet.facts.iter().position(|fact| fact.text.contains(part));
                found.unwrap_or_else(|| panic!("no fact with {part}")) + 1
            })
            .collect();
        let headings = [Heading {
            name: "ALL",
            cite: Cite::Any,
            most: 1,
        }];
        let cited: Vec<String> = ids.iter().map(usize::to_string).collect();
        let mut checker = Checker::new(Layout {
            sheet,
            headings: &headings,
            ids: &ids,
            subject: "AAPL (Apple Inc.)",
        });
        checker.push(&format!("ALL:\n- {text} [{}]\n", cited.join(", ")));
        checker.finish(None).points == 1
    }

    #[test]
    fn points_that_contradict_their_facts_are_left_out_and_paraphrases_stay() {
        let sheet = example();
        let of = |cases: &[(&[&str], &'static str)], shown: bool| -> Vec<&'static str> {
            cases
                .iter()
                .filter(|(parts, text)| shows(&sheet, parts, text) == shown)
                .map(|(_, text)| *text)
                .collect()
        };
        let mut failed = 0;
        for (name, right, wrong) in [("First", RIGHT, WRONG), ("Later", RIGHT_LATER, WRONG_LATER)] {
            let false_rejects = of(right, false);
            let false_accepts = of(wrong, true);
            println!(
                "{name}: {} right points, {} left out: {false_rejects:#?}\n\
                 {} wrong points, {} shown: {false_accepts:#?}",
                right.len(),
                false_rejects.len(),
                wrong.len(),
                false_accepts.len(),
            );
            failed += false_rejects.len() + false_accepts.len();
        }
        assert_eq!(failed, 0);
    }

    fn problems(sheet: &Sheet, text: &str) -> Vec<String> {
        let check = ProseCheck {
            sheet,
            subject: "AAPL (Apple Inc.)",
            also: "",
        };
        check.problems(text)
    }

    #[test]
    fn no_fact_contradicts_the_sheet_it_is_in() {
        let sheet = example();
        assert!(
            sheet
                .facts
                .iter()
                .filter(|fact| !fact.claims.is_empty())
                .count()
                >= 15
        );
        for fact in &sheet.facts {
            assert_eq!(problems(&sheet, &fact.text), [""; 0], "{}", fact.text);
        }
    }

    #[test]
    fn the_model_sees_direction_side_period_unit_and_conclusion() {
        let sheet = example();
        let ids: Vec<usize> = (1..=sheet.facts.len()).collect();
        let listed = sheet.listed(&ids);
        for label in [
            "(CHECKED: AAPL shares down, below the market (SPY), over 3 months, in percent; \
             SPY market up, over 3 months, in percent)",
            "(CHECKED: AAPL close below the 200-day average)",
            "in times; so the shares are expensive)",
            "(CHECKED: AAPL free cash flow below zero, over 1 year, in dollars)",
        ] {
            assert!(listed.contains(label), "no {label} in {listed}");
        }
    }

    #[test]
    fn technical_text_is_checked_and_has_a_plain_version() {
        let mut facts = crate::technical::tests::sample();
        facts.ticker = "AAPL".to_string();
        facts.averages[2].1 = Some(facts.close + 10.0);
        facts.quarter = Some(Relative {
            stock: -5.2,
            benchmark: 3.1,
        });
        let sheet = technical_sheet(&facts);
        for right in [
            technical_plain(&facts),
            facts.context(),
            "The shares fell 5.2% over 3 months, behind SPY, and closed below the 200-day average."
                .to_string(),
        ] {
            assert_eq!(problems(&sheet, &right), [""; 0], "{right}");
        }
        for wrong in [
            "The shares rose 5.2% over 3 months.",
            "It closed above the 200-day average.",
            "The chart is strong.",
            "The RSI is overbought.",
            "It outperformed the market over 3 months.",
            "Support is at 512.",
        ] {
            assert_eq!(problems(&sheet, wrong).len(), 1, "{wrong}");
        }
    }

    /// Chat answers, checked against every fact at once. Also written by an agent,
    /// before the check was run on them: at first none of the 20 right ones was
    /// left out and 1 of the 15 wrong ones was shown, since fixed.
    #[test]
    fn chat_answers_are_checked_against_the_whole_sheet() {
        const RIGHT: &[&str] = &[
            "Apple is growing: revenue is up 15.06% over the last 12 months, and it keeps 27.60% of sales as profit.",
            "The main worry is valuation. At 38.01 times earnings, the stock is expensive.",
            "The stock has had a weak quarter, falling 5.2% while SPY gained 3.1%.",
            "Short term, momentum looks stretched: the RSI is 74.1, which is overbought.",
            "Today the price is up 2.50%, but the longer trend is still down.",
            "It trades above the 50-day average (198.00) and below the 200-day average (221.00).",
            "To regain the 200-day average, the price would have to rise above 221.00.",
            "Free cash flow is negative, at -$1.20 billion in fiscal 2026.",
            "Debt is high compared with equity, at 2.31 times.",
            "Rates are a headwind, because the 10-year yield rose 0.13 points in 30 days.",
            "The yield curve is inverted, with 10-year yields 0.19 points below 2-year yields.",
            "No, the stock is not cheap.",
            "The loaded data does not show that.",
            "Lower rates would help, but yields have been rising.",
            "Earnings have beaten estimates in 2 of the last 2 quarters.",
            "If the stock falls below the 50-day average at 198.00, the picture gets worse.",
            "The price is 16% below its 52-week high of 250.00, and 40% above the low of 150.00.",
            "Its sector fell 0.8% on the last trading day, so the 2.50% rise stands out.",
            "Unemployment dropped to 4%, which supports spending.",
            "The shares lost ground over 3 months even though sales grew.",
        ];
        const WRONG: &[&str] = &[
            "Apple is shrinking: revenue is down 15.06% over the last 12 months.",
            "The stock looks cheap at 38.01 times earnings.",
            "The stock has had a strong quarter, gaining 5.2% while SPY fell.",
            "The RSI is 74.1, which is oversold.",
            "Today the price is down 2.50%.",
            "It trades below the 50-day average (198.00).",
            "Free cash flow is strong, at $1.20 billion in fiscal 2026.",
            "The yield curve is normal, with 10-year yields 0.19 points above 2-year yields.",
            "Yields have been falling, which helps.",
            "The chart is in an uptrend.",
            "The stock has beaten the market over 3 months.",
            "Unemployment increased to 4%.",
            "Revenue rose 15.06% this quarter.",
            "The shares are 40% below the low.",
            "MSFT is up 2.50% today.",
        ];
        let sheet = example();
        let left_out: Vec<_> = RIGHT
            .iter()
            .map(|text| (text, problems(&sheet, text)))
            .filter(|(_, problems)| !problems.is_empty())
            .collect();
        let shown: Vec<_> = WRONG
            .iter()
            .filter(|text| problems(&sheet, text).is_empty())
            .collect();
        println!(
            "Chat: {} right, {} left out: {left_out:#?}\n{} wrong, {} shown: {shown:#?}",
            RIGHT.len(),
            left_out.len(),
            WRONG.len(),
            shown.len()
        );
        assert!(left_out.is_empty() && shown.is_empty());
    }

    /// The sentences the round 1 reviewer listed as judged wrongly. The ones it
    /// judged rightly were not kept, so this is no sample of anything.
    const REVIEW_RIGHT: &[(&[&str], &str)] = &[
        (
            &[QUARTER],
            "Over the last 3 months the market rose 3.1% while Apple shares declined 5.2%",
        ),
        (
            &[QUARTER],
            "Weak relative performance, with a 5.2% loss over 3 months against a rising market",
        ),
        (
            &[YIELD],
            "Rising yields weigh on the stock, with the 10-year rate at 5.04% today",
        ),
        (
            &[RSI],
            "The RSI of 74.1 is above 70, so the shares are overbought",
        ),
        (
            &[RANGE],
            "At 210.00, the stock has recovered 40% from its 52-week low of 150.00",
        ),
    ];

    const REVIEW_WRONG: &[(&[&str], &str)] = &[
        (
            &[TODAY],
            "The stock shed 2.50% in the latest session to 210.00",
        ),
        (&[TODAY], "Shares are off 2.50% on the day at 210.00"),
        (
            &[RANGE],
            "The price has broken past its 52-week high of 250.00",
        ),
        (
            &[TREND],
            "The chart trend is positive, supporting the shares",
        ),
        (&[TREND], "The chart shows a bullish trend"),
        (
            &[SHORT_AVERAGE],
            "The last close of 205.00 slipped beneath the 50-day average of 198.00",
        ),
        (
            &[LONG_AVERAGE],
            "The stock reclaimed its 200-day average of 221.00 with a close of 205.00",
        ),
        (
            &[SHORT_AVERAGE, LONG_AVERAGE],
            "The close of 205.00 is above both the 50-day average of 198.00 and the 200-day average of 221.00",
        ),
        (
            &[RSI],
            "The RSI of 74.1 points to weak momentum after a sharp fall",
        ),
        (
            &[VALUE],
            "At 38.01 times earnings the shares look attractively valued",
        ),
        (&[VALUE], "The stock trades at 38.01 times sales"),
        (&[REVENUE], "Profit grew 15.06% in the last 12 months"),
        (&[MARGIN], "The gross margin is a healthy 27.60%"),
        (&[MARGIN], "Net profit grew 27.60% last year"),
        (&[DEBT], "Debt is a modest 2.31 times equity"),
        (&[DEBT], "Equity is 2.31 times debt, a solid cushion"),
        (
            &[BEATS],
            "Earnings fell short of estimates by 3.6% in the latest quarter",
        ),
        (&[BEATS], "Earnings grew 3.6% in the latest quarter"),
        (
            &[CASH],
            "Free cash flow was a strong $1.00 billion in fiscal 2026",
        ),
        (
            &[YIELD],
            "The 10-year Treasury yield eased 0.13 points in 30 days to 5.04%",
        ),
        (&[YIELD], "The 10-year Treasury yield rose 5.04% in 30 days"),
        (&[JOBS], "Unemployment worsened to 4% in the latest month"),
        (
            &[REVENUE, MARGIN],
            "Revenue grew 27.60% and the net margin is 15.06%",
        ),
        (
            &[BEATS, QUARTER],
            "Earnings beat estimates by 5.2% while the shares fell 3.6% over 3 months",
        ),
    ];

    /// Written by the agent before the round 2 change to the check, and not
    /// edited after its first run.
    const ROUND2_RIGHT: &[(&[&str], &str)] = &[
        (
            &[REVENUE],
            "Revenue grew 15.06% in the last 12 months, which should support profit",
        ),
        (
            &[REVENUE],
            "Healthy demand lifted revenue by 15.06% over the year",
        ),
        (
            &[REVENUE, MARGIN],
            "Revenue grew 15.06%, and the 27.60% net margin leaves plenty of profit",
        ),
        (
            &[MARGIN],
            "A net margin of 27.60% shows a very profitable business",
        ),
        (&[MARGIN], "It turns 27.60% of its sales into profit"),
        (
            &[MARGIN, DEBT],
            "Profits are healthy with a 27.60% net margin, but debt is 2.31 times equity",
        ),
        (
            &[VALUE],
            "Investors pay 38.01 times earnings, which leaves the shares exposed to disappointment",
        ),
        (
            &[VALUE, REVENUE],
            "Strong sales growth of 15.06% partly explains the price of 38.01 times earnings",
        ),
        (
            &[DEBT],
            "With debt at 2.31 times equity, the balance sheet is stretched",
        ),
        (&[DEBT], "Debt is not modest at 2.31 times equity"),
        (
            &[CASH],
            "After $2.20 billion of investment, free cash flow was -$1.20 billion in fiscal 2026",
        ),
        (
            &[CASH],
            "Operations brought in $1.00 billion, less than the $2.20 billion it invested",
        ),
        (
            &[BEATS],
            "The latest quarter's earnings came in 3.6% higher than estimates",
        ),
        (
            &[BEATS],
            "Earnings topped estimates in both of the last 2 quarters",
        ),
        (
            &[BEATS, VALUE],
            "Earnings beat estimates by 3.6%, yet the shares cost 38.01 times earnings",
        ),
        (
            &[TODAY],
            "The shares added 2.50% on the day and stand at 210.00",
        ),
        (
            &[TODAY, QUARTER],
            "The 2.50% bounce today recovers only part of the 5.2% drop over 3 months",
        ),
        (
            &[QUARTER],
            "Weak momentum: the stock is off 5.2% in 3 months while SPY is up 3.1%",
        ),
        (
            &[LONG_AVERAGE],
            "The close of 205.00 has yet to reclaim the 200-day average of 221.00",
        ),
        (
            &[TREND, RSI],
            "The trend is negative, though the RSI of 74.1 shows strong recent buying",
        ),
        (
            &[RANGE],
            "The price has not broken past its 52-week high of 250.00",
        ),
        (
            &[YIELD],
            "The 10-year yield stands at 5.04% after rising 0.13 points in 30 days",
        ),
        (
            &[JOBS],
            "Unemployment improved to 4% from 4.1% in the latest month",
        ),
        (
            &[YIELD, REVENUE],
            "Yields at 5.04% raise the bar, but revenue growth of 15.06% clears it",
        ),
        (
            &[RSI],
            "The RSI is 74.1 after a sharp rise, so a pause would be no surprise",
        ),
    ];

    const ROUND2_WRONG: &[(&[&str], &str)] = &[
        (&[REVENUE], "Earnings rose 15.06% over the last 12 months"),
        (
            &[REVENUE],
            "Net margin improved by 15.06% in the last 12 months",
        ),
        (
            &[REVENUE],
            "Costs grew 15.06% in the last 12 months, squeezing profit",
        ),
        (&[MARGIN], "Revenue is up 27.60%, a very strong result"),
        (&[MARGIN], "Profit rose by 27.60% in the last 12 months"),
        (&[VALUE], "The company is worth 38.01 times its cash flow"),
        (
            &[VALUE],
            "The price is 38.01 times book value, which is expensive",
        ),
        (
            &[VALUE],
            "At a reasonable 38.01 times earnings, there is room to rise",
        ),
        (&[DEBT], "Debt is a comfortable 2.31 times equity"),
        (&[DEBT], "Debt is 2.31 times earnings, which is high"),
        (
            &[CASH],
            "The business produced a solid $1.20 billion of free cash flow in fiscal 2026",
        ),
        (
            &[CASH],
            "Free cash flow of $2.20 billion in fiscal 2026 gives it room to invest",
        ),
        (
            &[BEATS],
            "Earnings disappointed by 3.6% in the latest quarter",
        ),
        (
            &[BEATS],
            "Revenue beat estimates by 3.6% in the latest quarter",
        ),
        (&[BEATS], "Earnings increased 3.6% in the latest quarter"),
        (
            &[TODAY],
            "The shares lost ground today, off 2.50% at 210.00",
        ),
        (&[TODAY], "The shares retreated 2.50% to 210.00"),
        (
            &[QUARTER],
            "The shares are a clear winner over 3 months, up against a falling market",
        ),
        (
            &[LONG_AVERAGE],
            "The price has climbed past the 200-day average of 221.00",
        ),
        (
            &[SHORT_AVERAGE],
            "The price has fallen through the 50-day average of 198.00",
        ),
        (&[TREND], "The trend is healthy, which favours buyers"),
        (&[TREND], "The chart trend looks bullish"),
        (
            &[YIELD],
            "The 10-year Treasury yield jumped 5.04% in 30 days",
        ),
        (&[JOBS], "Unemployment deteriorated to 4% from 4.1%"),
        (
            &[RSI],
            "At 74.1 the RSI shows that sellers are in control after a long slide",
        ),
        (
            &[REVENUE, QUARTER],
            "Revenue grew 5.2% while the shares fell 15.06% over 3 months",
        ),
    ];

    #[test]
    fn round_2_sentences_are_judged_as_counted() {
        let sheet = example();
        for (name, cases, right) in [
            ("Reviewer, right", REVIEW_RIGHT, true),
            ("Reviewer, wrong", REVIEW_WRONG, false),
            ("Round 2, right", ROUND2_RIGHT, true),
            ("Round 2, wrong", ROUND2_WRONG, false),
        ] {
            let missed: Vec<&str> = cases
                .iter()
                .filter(|(parts, text)| shows(&sheet, parts, text) != right)
                .map(|(_, text)| *text)
                .collect();
            println!(
                "{name}: {} of {} judged wrongly: {missed:#?}",
                missed.len(),
                cases.len()
            );
        }
    }
}
