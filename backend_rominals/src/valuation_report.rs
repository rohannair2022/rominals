//! Everything the valuation screen shows, worked out: the screen only prints.
//! From a company's filings, a price and a few market figures. No network.
//!
//! - Every figure has the end of its period and the day it was filed.
//! - What can't be worked out has a reason in its place, never a zero.
//! - What was assumed is in [`Report::assumptions`], with where it is from.
//! - History uses what was filed by then and the first close after it.
#![allow(dead_code)] // Until the valuation screen uses it.

use crate::fundamentals::{CompanyFacts, Concept, Fact, Gap};
use crate::valuation::{
    Assumptions, Cases, Company, Decline, Grid, Kind, Spread, StockPay, implied_growth,
    implied_margin,
};
use chrono::{Datelike, Duration, NaiveDate};

/// Used when the caller has no market figure. All are shown as assumptions.
const RISK_FREE: f64 = 0.0425;
const MARKET_PREMIUM: f64 = 0.05;
const BETA: f64 = 1.0;
const CREDIT_SPREAD: f64 = 0.015;
const USUAL_TAX: f64 = 0.21;
const LAST_GROWTH: f64 = 0.03;
const STEADY_YEARS: usize = 5;
const FADE_YEARS: usize = 5;
/// The base case doesn't carry a past growth further than this forward, nor a
/// return on capital above the second: few companies keep either.
const GROWTH_LIMITS: (f64, f64) = (-0.05, 0.15);
const RETURN_LIMIT: f64 = 0.60;
/// Between bear and base, and base and bull.
const GROWTH_STEP: f64 = 0.03;
const MARGIN_STEP: f64 = 0.15;
const COST_STEP: f64 = 0.01;
/// Two share counts further apart than this look like a split.
const SPLIT_JUMP: f64 = 1.3;
const HISTORY_YEARS: i32 = 10;
/// Fewer past values than this are no history.
const LEAST_HISTORY: usize = 8;
const NOT_MEANINGFUL: &str = "n/m";

/// `ratio` new shares for one old one, from the morning of `date`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Split {
    pub(crate) date: NaiveDate,
    pub(crate) ratio: f64,
}

/// What the filings don't have.
#[derive(Clone, Debug)]
pub(crate) struct Market<'a> {
    pub(crate) kind: Kind,
    /// The SEC's industry code, if known.
    pub(crate) industry: Option<u32>,
    pub(crate) today: NaiveDate,
    pub(crate) price: f64,
    pub(crate) currency: Option<&'a str>,
    /// Daily closes adjusted for every split so far, not for dividends,
    /// oldest first.
    pub(crate) closes: &'a [(NaiveDate, f64)],
    /// None when nobody asked; an empty list means there were none.
    pub(crate) splits: Option<&'a [Split]>,
    /// Shares today from a price source, to check the filing's count.
    pub(crate) shares: Option<f64>,
    pub(crate) beta: Option<f64>,
    /// The ten-year government yield, 0.04 for 4%.
    pub(crate) risk_free: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unit {
    Percent,
    Times,
    Money,
    Score,
}

/// A value as the screen prints it.
pub(crate) fn show(value: f64, unit: Unit) -> String {
    match unit {
        Unit::Percent => format!("{:.1}%", value * 100.0),
        Unit::Times => format!("{value:.1}x"),
        Unit::Score => format!("{value:.2}"),
        Unit::Money => {
            let size = value.abs();
            let (divide, letter) = if size >= 1e12 {
                (1e12, "T")
            } else if size >= 1e9 {
                (1e9, "B")
            } else if size >= 1e6 {
                (1e6, "M")
            } else {
                (1.0, "")
            };
            format!("{:.1}{letter}", value / divide)
        }
    }
}

/// The newest period and the newest filing that a figure rests on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Source {
    pub(crate) period_end: NaiveDate,
    pub(crate) filed: NaiveDate,
}

/// A figure from the filings.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Known {
    value: f64,
    source: Source,
}

impl Known {
    fn of(fact: &Fact) -> Self {
        Self {
            value: fact.value,
            source: Source {
                period_end: fact.end,
                filed: fact.filed,
            },
        }
    }

    fn with(self, other: Known, value: f64) -> Self {
        Self {
            value,
            source: self.source.and(other.source),
        }
    }
}

impl Source {
    fn and(self, other: Source) -> Source {
        Source {
            period_end: self.period_end.max(other.period_end),
            filed: self.filed.max(other.filed),
        }
    }
}

type Found = Result<Known, String>;

/// One measure of the company, with what it means in plain words.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Line {
    pub(crate) name: &'static str,
    pub(crate) value: Result<f64, String>,
    pub(crate) unit: Unit,
    pub(crate) source: Option<Source>,
    pub(crate) meaning: String,
}

impl Line {
    fn new(name: &'static str, unit: Unit, found: Found, meaning: impl Fn(f64) -> String) -> Self {
        Self {
            name,
            unit,
            source: found.as_ref().ok().map(|known| known.source),
            meaning: found
                .as_ref()
                .map_or(String::new(), |known| meaning(known.value)),
            value: found.map(|known| known.value),
        }
    }

    /// The value, or why there is none.
    pub(crate) fn text(&self) -> String {
        match &self.value {
            Ok(value) => show(*value, self.unit),
            Err(reason) => reason.clone(),
        }
    }
}

/// A multiple's own past, each on the first close after a filing.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Past {
    pub(crate) low: f64,
    pub(crate) median: f64,
    pub(crate) high: f64,
    pub(crate) count: usize,
    pub(crate) first: NaiveDate,
    pub(crate) last: NaiveDate,
    /// The part of the past values below today's, from 0 to 1.
    pub(crate) below_now: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Multiple {
    pub(crate) line: Line,
    pub(crate) past: Result<Past, String>,
}

/// What today's price needs, against what the company has done.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Implied {
    pub(crate) name: &'static str,
    pub(crate) value: Result<f64, String>,
    /// With the cost of capital a point lower and a point higher.
    pub(crate) cheaper_capital: Option<f64>,
    pub(crate) dearer_capital: Option<f64>,
    /// Over the last 3, 5 and 10 fiscal years.
    pub(crate) history: Vec<(usize, Result<f64, String>)>,
    pub(crate) source: Option<Source>,
    pub(crate) meaning: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Case {
    pub(crate) name: &'static str,
    pub(crate) growth: f64,
    pub(crate) margin: f64,
    pub(crate) cost_of_capital: f64,
    pub(crate) per_share: f64,
    /// Against today's price: 0.1 is 10% above it.
    pub(crate) against_price: f64,
    /// How much of the value comes after the forecast years.
    pub(crate) last_stage_share: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CaseTable {
    /// Bear, base, bull.
    pub(crate) cases: [Case; 3],
    /// Growth down, cost of capital across, value per share in the cells.
    pub(crate) grid: Grid,
    pub(crate) source: Source,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Assumed {
    pub(crate) name: &'static str,
    pub(crate) value: f64,
    pub(crate) unit: Unit,
    pub(crate) from: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Report {
    pub(crate) company: String,
    /// Invented figures, to look at the screen with. Say so on it.
    pub(crate) made_up: bool,
    pub(crate) today: NaiveDate,
    pub(crate) price: f64,
    pub(crate) price_currency: Option<String>,
    pub(crate) accounts_currency: Option<String>,
    /// The end of the newest accounts and when they were filed.
    pub(crate) newest: Option<Source>,
    pub(crate) implied: Vec<Implied>,
    /// Or why this company gets no value.
    pub(crate) cases: Result<CaseTable, String>,
    pub(crate) multiples: Vec<Multiple>,
    pub(crate) quality: Vec<Line>,
    pub(crate) assumptions: Vec<Assumed>,
    /// What to know before trusting the figures.
    pub(crate) notes: Vec<String>,
}

/// Reads one company's filings as they were known on a day.
#[derive(Clone, Copy)]
struct Books<'a> {
    facts: &'a CompanyFacts,
    day: NaiveDate,
}

fn missing(what: &str, gap: &Gap) -> String {
    format!("{what}: {gap}")
}

/// A filing after a split already counts the new shares; one before doesn't.
fn in_todays_shares(count: Known, splits: Option<&[Split]>) -> f64 {
    splits
        .unwrap_or_default()
        .iter()
        .filter(|split| split.date > count.source.filed && split.ratio > 0.0)
        .fold(count.value, |count, split| count * split.ratio)
}

impl Books<'_> {
    fn trailing(&self, concept: Concept, name: &str) -> Found {
        self.facts
            .trailing_year(concept, self.day)
            .map(|amount| Known {
                value: amount.value,
                source: Source {
                    period_end: amount.end,
                    filed: amount.filed,
                },
            })
            .map_err(|gap| missing(name, &gap))
    }

    fn balance(&self, concept: Concept, name: &str) -> Found {
        self.facts
            .latest(concept, self.day)
            .map(Known::of)
            .map_err(|gap| missing(name, &gap))
    }

    fn free_cash_flow(&self) -> Found {
        let cash = self.trailing(Concept::OperatingCashFlow, "operating cash flow")?;
        let spent = self.trailing(Concept::CapitalSpending, "capital spending")?;
        if cash.source.period_end != spent.source.period_end {
            return Err("cash flow and capital spending are for different periods".to_string());
        }
        Ok(cash.with(spent, cash.value - spent.value))
    }

    /// All borrowing, without leases. None when no debt at all is reported.
    fn debt(&self) -> Option<Known> {
        let get = |concept| self.balance(concept, "").ok();
        let long = get(Concept::LongTermDebt);
        let due = get(Concept::LongTermDebtDue);
        let all = get(Concept::AllLongTermDebt);
        let long = match (long, due, all) {
            (Some(long), Some(due), _) => Some(long.with(due, long.value + due.value)),
            (Some(long), None, Some(all)) if all.value >= long.value => Some(all),
            (Some(long), None, _) => Some(long),
            (None, _, Some(all)) => Some(all),
            (None, due, None) => due,
        };
        match (long, get(Concept::ShortTermDebt)) {
            (Some(long), Some(short)) => Some(long.with(short, long.value + short.value)),
            (long, short) => long.or(short),
        }
    }

    /// Cash and securities that can be sold.
    fn cash(&self) -> Found {
        let mut cash = self.balance(Concept::Cash, "cash")?;
        for concept in [Concept::Investments, Concept::LongInvestments] {
            if let Ok(more) = self.balance(concept, "") {
                cash = cash.with(more, cash.value + more.value);
            }
        }
        Ok(cash)
    }

    /// Debt less cash. Below zero there is more cash.
    fn net_debt(&self) -> Found {
        let cash = self.cash()?;
        Ok(match self.debt() {
            Some(debt) => debt.with(cash, debt.value - cash.value),
            None => cash.with(cash, -cash.value),
        })
    }

    /// What lenders and other owners have a claim on, net of cash.
    fn net_claims(&self) -> Found {
        let mut claims = self.net_debt()?;
        for concept in [Concept::Minorities, Concept::PreferredStock] {
            if let Ok(more) = self.balance(concept, "") {
                claims = claims.with(more, claims.value + more.value);
            }
        }
        Ok(claims)
    }

    /// Diluted shares of the newest quarter, in today's shares.
    fn shares(&self, splits: Option<&[Split]>) -> Found {
        let mut shares = self.balance(Concept::DilutedShares, "diluted shares")?;
        shares.value = in_todays_shares(shares, splits);
        if shares.value > 0.0 {
            Ok(shares)
        } else {
            Err("diluted shares: not reported".to_string())
        }
    }

    fn tax_rate(&self) -> Option<Known> {
        let tax = self.trailing(Concept::IncomeTax, "").ok()?;
        let profit = self.trailing(Concept::PretaxIncome, "").ok()?;
        let rate = tax.value / profit.value;
        (profit.value > 0.0 && (0.0..0.5).contains(&rate)).then(|| tax.with(profit, rate))
    }

    /// The shareholders' own part.
    fn equity(&self) -> Found {
        self.balance(Concept::Equity, "equity").or_else(|reason| {
            let all = self
                .balance(Concept::AllEquity, "equity")
                .map_err(|_| reason)?;
            Ok(match self.balance(Concept::Minorities, "") {
                Ok(others) => all.with(others, all.value - others.value),
                Err(_) => all,
            })
        })
    }

    /// Shareholders' money and debt, less cash.
    fn invested(&self) -> Found {
        let equity = self.equity()?;
        let claims = self.net_claims()?;
        Ok(equity.with(claims, equity.value + claims.value))
    }

    fn return_on_capital(&self, tax: f64) -> Found {
        let profit = self.trailing(Concept::OperatingIncome, "operating income")?;
        let invested = self.invested()?;
        if invested.value <= 0.0 {
            return Err(format!(
                "{NOT_MEANINGFUL}: cash is larger than all the capital put in"
            ));
        }
        Ok(profit.with(invested, profit.value * (1.0 - tax) / invested.value))
    }
}

const MULTIPLES: [(&str, Unit); 5] = [
    ("EV / sales", Unit::Times),
    ("EV / EBITDA", Unit::Times),
    ("EV / EBIT", Unit::Times),
    ("P / E", Unit::Times),
    ("Free cash flow yield", Unit::Percent),
];

/// The multiples at a price, in the order of [`MULTIPLES`].
fn multiples(books: &Books, price: f64, splits: Option<&[Split]>) -> [Found; 5] {
    let value = books
        .shares(splits)
        .map(|shares| shares.with(shares, shares.value * price));
    let whole = value.clone().and_then(|value| {
        let claims = books.net_claims()?;
        Ok(value.with(claims, value.value + claims.value))
    });
    let over = |top: &Found, bottom: Found, what: &str| -> Found {
        let (top, bottom) = (top.clone()?, bottom?);
        if bottom.value <= 0.0 {
            return Err(format!("{NOT_MEANINGFUL}: {what} is negative or zero"));
        }
        if top.value <= 0.0 {
            return Err(format!(
                "{NOT_MEANINGFUL}: it has more cash than it is worth"
            ));
        }
        Ok(top.with(bottom, top.value / bottom.value))
    };
    let profit = || books.trailing(Concept::OperatingIncome, "operating income");
    let before_depreciation = || {
        let profit = profit()?;
        let written_off = books.trailing(Concept::Depreciation, "depreciation and amortization")?;
        Ok(profit.with(written_off, profit.value + written_off.value))
    };
    [
        over(
            &whole,
            books.trailing(Concept::Revenue, "revenue"),
            "revenue",
        ),
        over(&whole, before_depreciation(), "EBITDA"),
        over(&whole, profit(), "EBIT"),
        over(
            &value,
            books.trailing(Concept::NetIncome, "net income"),
            "net income",
        ),
        value.and_then(|value| {
            let cash = books.free_cash_flow()?;
            Ok(cash.with(value, cash.value / value.value))
        }),
    ]
}

/// Whether the filing's share count can go with today's price.
fn check_shares(books: &Books, market: &Market) -> Found {
    let shares = books.shares(market.splits)?;
    let jump = |other: f64| {
        let ratio = other / shares.value;
        !(1.0 / SPLIT_JUMP..SPLIT_JUMP).contains(&ratio)
    };
    if let Some(today) = market.shares
        && (jump(today) || !today.is_finite())
    {
        return Err(format!(
            "the filing has {} shares and the price source {}: this may be a split or another share class",
            show(shares.value, Unit::Money),
            show(today, Unit::Money)
        ));
    }
    // The cover of the report has a later count, which shows a split since, or
    // a count filed in millions by mistake, as Coca-Cola's in 2018 were.
    if let Ok(cover) = books.balance(Concept::SharesOutstanding, "")
        && jump(in_todays_shares(cover, market.splits))
    {
        return Err(
            "the share counts in the accounts and on the cover page are far apart: this may be a split, another share class or a mistake"
                .to_string(),
        );
    }
    Ok(shares)
}

fn past_multiples(
    facts: &CompanyFacts,
    market: &Market,
) -> [Result<Vec<(NaiveDate, f64)>, String>; 5] {
    let first = market.today - Duration::days(i64::from(HISTORY_YEARS) * 365 + 3);
    // Many are filed after the close: the next session has the first price.
    let days: Vec<(NaiveDate, NaiveDate, f64, f64)> = facts
        .filing_days(market.today)
        .into_iter()
        .filter(|day| *day >= first)
        .filter_map(|day| {
            let next = market.closes.partition_point(|(date, _)| *date <= day);
            let (traded, close) = *market.closes.get(next)?;
            let shares = Books { facts, day }.shares(market.splits).ok()?;
            ((traded - day).num_days() <= 7).then_some((day, traded, close, shares.value))
        })
        .collect();
    let mut counts: Vec<f64> = days.iter().map(|day| day.3).collect();
    counts.sort_by(f64::total_cmp);
    let usual = counts.get(counts.len() / 2).copied().unwrap_or(1.0);
    let mut found: [Vec<(NaiveDate, f64)>; 5] = Default::default();
    let mut before: Option<f64> = None;
    for (day, traded, close, shares) in days {
        // Filed in thousands or millions by mistake: that day has no figures.
        if !(0.01..100.0).contains(&(shares / usual)) {
            continue;
        }
        if let Some(before) = before
            && !(1.0 / SPLIT_JUMP..SPLIT_JUMP).contains(&(shares / before))
        {
            let reason = "the share count jumps: a split we don't know of, or many new shares";
            return std::array::from_fn(|_| Err(reason.to_string()));
        }
        before = Some(shares);
        let books = Books { facts, day };
        for (found, multiple) in found
            .iter_mut()
            .zip(multiples(&books, close, market.splits))
        {
            if let Ok(multiple) = multiple {
                found.push((traded, multiple.value));
            }
        }
    }
    found.map(Ok)
}

fn past(values: Vec<(NaiveDate, f64)>, now: Option<f64>) -> Result<Past, String> {
    let (Some(first), Some(last)) = (values.first(), values.last()) else {
        return Err("no past values".to_string());
    };
    if values.len() < LEAST_HISTORY {
        return Err(format!("only {} past values", values.len()));
    }
    let (first, last, count) = (first.0, last.0, values.len());
    let mut values: Vec<f64> = values.into_iter().map(|(_, value)| value).collect();
    values.sort_by(f64::total_cmp);
    let middle = count / 2;
    Ok(Past {
        low: values[0],
        median: if count.is_multiple_of(2) {
            (values[middle - 1] + values[middle]) / 2.0
        } else {
            values[middle]
        },
        high: values[count - 1],
        count,
        first,
        last,
        below_now: now
            .map(|now| values.iter().filter(|value| **value < now).count() as f64 / count as f64),
    })
}

/// Revenue growth a year over the last fiscal years.
fn past_growth(books: &Books, years: usize) -> Result<f64, String> {
    let filed = books
        .facts
        .years(Concept::Revenue, books.day)
        .map_err(|gap| missing("revenue", &gap))?;
    let last = filed.last().ok_or("no full year")?;
    let first = filed
        .iter()
        .find(|fact| last.end.year() - fact.end.year() == years as i32)
        .or_else(|| {
            // A year of 52 or 53 weeks can end in early January.
            filed.iter().find(|fact| {
                let apart = (last.end - fact.end).num_days() as f64 / 365.25;
                (apart - years as f64).abs() < 0.05
            })
        })
        .ok_or_else(|| format!("only {} fiscal years", filed.len()))?;
    if first.value <= 0.0 || last.value <= 0.0 {
        return Err(NOT_MEANINGFUL.to_string());
    }
    Ok((last.value / first.value).powf(1.0 / years as f64) - 1.0)
}

/// The operating margin over the last fiscal years taken together.
fn past_margin(books: &Books, years: usize) -> Result<f64, String> {
    let filed = books
        .facts
        .years(Concept::Revenue, books.day)
        .map_err(|gap| missing("revenue", &gap))?;
    if filed.len() < years {
        return Err(format!("only {} fiscal years", filed.len()));
    }
    let (mut sales, mut profit) = (0.0, 0.0);
    for year in &filed[filed.len() - years..] {
        sales += year.value;
        profit += books
            .facts
            .on(Concept::OperatingIncome, year.end, books.day)
            .ok_or_else(|| format!("no operating income for {}", year.end))?
            .value;
    }
    if sales > 0.0 {
        Ok(profit / sales)
    } else {
        Err(NOT_MEANINGFUL.to_string())
    }
}

/// The two newest fiscal years: this one's end and the one before it.
fn last_two_years(books: &Books) -> Result<(NaiveDate, NaiveDate), String> {
    let years = books
        .facts
        .years(Concept::NetIncome, books.day)
        .map_err(|gap| missing("net income", &gap))?;
    match years.as_slice() {
        [.., before, now] if (now.end - before.end).num_days() < 400 => Ok((now.end, before.end)),
        _ => Err("two fiscal years in a row are needed".to_string()),
    }
}

/// This year's and last year's figure, and the sources of all figures so far.
struct TwoYears<'a> {
    books: Books<'a>,
    now: NaiveDate,
    before: NaiveDate,
    source: Option<Source>,
}

impl TwoYears<'_> {
    fn get(&mut self, concept: Concept, name: &str) -> Result<(f64, f64), String> {
        let (now, before) = self
            .books
            .facts
            .pair(concept, self.now, self.before, self.books.day)
            .ok_or_else(|| format!("{name}: not reported for both years"))?;
        let source = Known::of(now).source.and(Known::of(before).source);
        self.source = Some(self.source.map_or(source, |known| known.and(source)));
        Ok((now.value, before.value))
    }

    fn gross_profit(&mut self) -> Result<(f64, f64), String> {
        self.get(Concept::GrossProfit, "gross profit").or_else(|_| {
            let sales = self.get(Concept::Revenue, "revenue")?;
            let cost = self.get(Concept::CostOfSales, "gross profit")?;
            Ok((sales.0 - cost.0, sales.1 - cost.1))
        })
    }

    fn overhead(&mut self) -> Result<(f64, f64), String> {
        self.get(Concept::Overhead, "overhead").or_else(|_| {
            let selling = self.get(Concept::Selling, "selling and administrative costs")?;
            let office = self.get(Concept::Administration, "administrative costs")?;
            Ok((selling.0 + office.0, selling.1 + office.1))
        })
    }

    fn known(&self, value: f64) -> Found {
        match self.source {
            Some(source) if value.is_finite() => Ok(Known { value, source }),
            _ => Err(format!("{NOT_MEANINGFUL}: it would divide by zero")),
        }
    }
}

fn two_years<'a>(books: &Books<'a>) -> Result<TwoYears<'a>, String> {
    let (now, before) = last_two_years(books)?;
    Ok(TwoYears {
        books: *books,
        now,
        before,
        source: None,
    })
}

/// Nine yes-or-no tests of whether the accounts got better in a year.
/// Piotroski divides by the assets at the start of the year; this uses those
/// at its end, as most sites do.
fn piotroski(books: &Books) -> Found {
    let mut years = two_years(books)?;
    let income = years.get(Concept::NetIncome, "net income")?;
    let assets = years.get(Concept::Assets, "assets")?;
    let cash = years.get(Concept::OperatingCashFlow, "operating cash flow")?;
    let debt = years
        .get(Concept::LongTermDebt, "long-term debt")
        .or_else(|_| years.get(Concept::AllLongTermDebt, "long-term debt"))?;
    let current = years.get(Concept::CurrentAssets, "current assets")?;
    let owed = years.get(Concept::CurrentLiabilities, "current liabilities")?;
    let shares = years.get(Concept::DilutedShares, "diluted shares")?;
    let sales = years.get(Concept::Revenue, "revenue")?;
    let gross = years.gross_profit()?;
    let better = |top: (f64, f64), bottom: (f64, f64)| top.0 / bottom.0 > top.1 / bottom.1;
    let tests = [
        income.0 > 0.0,
        cash.0 > 0.0,
        better(income, assets),
        cash.0 > income.0,
        // Without debt in either year it did not go up.
        debt.0 / assets.0 < debt.1 / assets.1 || (debt.0 == 0.0 && debt.1 == 0.0),
        better(current, owed),
        shares.0 <= shares.1,
        better(gross, sales),
        better(sales, assets),
    ];
    years.known(tests.iter().filter(|passed| **passed).count() as f64)
}

/// Altman's distance from bankruptcy. The first model is for manufacturers;
/// the second (Z'') for everyone else. True for the first.
fn altman(books: &Books, market: &Market, shares: &Found) -> (bool, Found) {
    let factory = matches!(market.industry, Some(2000..=3999));
    let score = || {
        let assets = books.balance(Concept::Assets, "assets")?;
        let current = books.balance(Concept::CurrentAssets, "current assets")?;
        let owed = books.balance(Concept::CurrentLiabilities, "current liabilities")?;
        let kept = books.balance(Concept::RetainedEarnings, "retained earnings")?;
        let equity = books.equity()?;
        let profit = books.trailing(Concept::OperatingIncome, "operating income")?;
        let sales = books.trailing(Concept::Revenue, "revenue")?;
        let liabilities = books
            .balance(Concept::Liabilities, "liabilities")
            .or_else(|_| {
                let others = books
                    .balance(Concept::Minorities, "")
                    .map_or(0.0, |others| others.value);
                Ok::<_, String>(assets.with(equity, assets.value - equity.value - others))
            })?;
        if assets.value <= 0.0 || liabilities.value <= 0.0 {
            return Err(NOT_MEANINGFUL.to_string());
        }
        let part = |known: Known| known.value / assets.value;
        let working = (current.value - owed.value) / assets.value;
        let mut all = [assets, current, owed, kept, equity, profit, liabilities]
            .into_iter()
            .fold(assets, |all, known| all.with(known, 0.0));
        all.value = if factory {
            let shares = shares.clone()?;
            all = all.with(sales, 0.0);
            1.2 * working
                + 1.4 * part(kept)
                + 3.3 * part(profit)
                + 0.6 * shares.value * market.price / liabilities.value
                + part(sales)
        } else {
            6.56 * working
                + 3.26 * part(kept)
                + 6.72 * part(profit)
                + 1.05 * equity.value / liabilities.value
        };
        Ok(all)
    };
    (factory, score())
}

/// Beneish's eight signs of managed earnings.
fn beneish(books: &Books) -> Found {
    let mut years = two_years(books)?;
    let owing = years.get(Concept::Receivables, "receivables")?;
    let sales = years.get(Concept::Revenue, "revenue")?;
    let gross = years.gross_profit()?;
    let current = years.get(Concept::CurrentAssets, "current assets")?;
    let property = years.get(Concept::Property, "property")?;
    let assets = years.get(Concept::Assets, "assets")?;
    let written_off = years.get(Concept::Depreciation, "depreciation")?;
    let overhead = years.overhead()?;
    let owed = years.get(Concept::CurrentLiabilities, "current liabilities")?;
    let debt = years
        .get(Concept::LongTermDebt, "long-term debt")
        .or_else(|_| years.get(Concept::AllLongTermDebt, "long-term debt"))?;
    let income = years.get(Concept::NetIncome, "net income")?;
    let cash = years.get(Concept::OperatingCashFlow, "operating cash flow")?;
    let securities = years
        .get(Concept::LongInvestments, "securities")
        .unwrap_or((0.0, 0.0));

    let rise = |now: f64, before: f64| now / before;
    let soft = |current: f64, property: f64, securities: f64, assets: f64| {
        1.0 - (current + property + securities) / assets
    };
    let worn = |written_off: f64, property: f64| written_off / (written_off + property);
    let score = -4.84
        + 0.920 * rise(owing.0 / sales.0, owing.1 / sales.1)
        + 0.528 * rise(gross.1 / sales.1, gross.0 / sales.0)
        + 0.404
            * rise(
                soft(current.0, property.0, securities.0, assets.0),
                soft(current.1, property.1, securities.1, assets.1),
            )
        + 0.892 * rise(sales.0, sales.1)
        + 0.115
            * rise(
                worn(written_off.1, property.1),
                worn(written_off.0, property.0),
            )
        - 0.172 * rise(overhead.0 / sales.0, overhead.1 / sales.1)
        + 4.679 * (income.0 - cash.0) / assets.0
        - 0.327 * rise((owed.0 + debt.0) / assets.0, (owed.1 + debt.1) / assets.1);
    years.known(score)
}

/// The change in the diluted share count over the last fiscal year. Both
/// counts must be from one filing, which puts them on the same side of a split.
fn dilution(books: &Books) -> Found {
    let (now, before) = last_two_years(books)?;
    let (now, before) = books
        .facts
        .pair(Concept::DilutedShares, now, before, books.day)
        .ok_or("diluted shares: not reported for both years")?;
    if now.accession != before.accession {
        return Err("the two share counts are from different filings".to_string());
    }
    let known = Known::of(now);
    Ok(known.with(Known::of(before), now.value / before.value - 1.0))
}

fn quality(
    books: &Books,
    market: &Market,
    shares: &Found,
    tax: f64,
    cost_of_capital: Option<f64>,
) -> Vec<Line> {
    let financial = match market.kind {
        Kind::Bank => Some("not for banks: debt is their raw material"),
        Kind::Insurer => Some("not for insurers: they invest their customers' money"),
        Kind::RealEstateTrust => Some("not for property trusts: depreciation distorts it"),
        Kind::Fund | Kind::LeveragedFund => Some("a fund has no accounts like a company's"),
        Kind::Company => None,
    };
    let unless = |find: &dyn Fn() -> Found| match financial {
        Some(reason) => Err(reason.to_string()),
        None => find(),
    };
    let fund = matches!(market.kind, Kind::Fund | Kind::LeveragedFund);
    let unless_fund = |find: &dyn Fn() -> Found| {
        if fund {
            Err("a fund has no accounts like a company's".to_string())
        } else {
            find()
        }
    };
    let return_on_capital = unless(&|| books.return_on_capital(tax));
    let gap = return_on_capital.clone().and_then(|known| {
        let cost = cost_of_capital.ok_or("the cost of capital is not known")?;
        Ok(known.with(known, known.value - cost))
    });
    let (factory, distress) = altman(books, market, shares);
    let (safe, danger) = if factory { (2.99, 1.81) } else { (2.6, 1.1) };
    vec![
        Line::new(
            "Return on capital (ROIC)",
            Unit::Percent,
            return_on_capital,
            |_| "Operating profit after tax, for each unit of capital put in".to_string(),
        ),
        Line::new("ROIC less cost of capital", Unit::Percent, gap, |gap| {
            if gap > 0.0 {
                "Growth adds value: it earns more than its capital costs"
            } else {
                "Growth destroys value: it earns less than its capital costs"
            }
            .to_string()
        }),
        Line::new(
            "Accruals",
            Unit::Percent,
            unless(&|| {
                let income = books.trailing(Concept::NetIncome, "net income")?;
                let cash = books.trailing(Concept::OperatingCashFlow, "operating cash flow")?;
                let assets = books.balance(Concept::Assets, "assets")?;
                Ok(income
                    .with(cash, 0.0)
                    .with(assets, (income.value - cash.value) / assets.value))
            }),
            |part| {
                if part > 0.0 {
                    "Profit is larger than the cash that came in: look at why"
                } else {
                    "More cash came in than the profit shows"
                }
                .to_string()
            },
        ),
        Line::new(
            "Piotroski F-score",
            Unit::Score,
            unless(&|| piotroski(books)),
            |score| {
                let word = match score {
                    score if score >= 8.0 => "strong",
                    score if score <= 2.0 => "weak",
                    _ => "in the middle",
                };
                format!("{score:.0} of 9 signs that the accounts got better in a year: {word}")
            },
        ),
        Line::new(
            if factory {
                "Altman Z-score"
            } else {
                "Altman Z''-score"
            },
            Unit::Score,
            unless(&|| distress.clone()),
            |score| {
                let word = match score {
                    score if score > safe => "far from distress",
                    score if score < danger => "in the zone where companies have failed",
                    _ => "in the grey zone",
                };
                let model = if factory {
                    ""
                } else {
                    ", by the model for non-manufacturers"
                };
                format!("{word}{model}")
            },
        ),
        Line::new(
            "Beneish M-score",
            Unit::Score,
            unless(&|| beneish(books)),
            |score| {
                if score > -1.78 {
                    "Above -1.78: looks like companies that managed their earnings. Not proof"
                } else {
                    "Below -1.78: no sign of managed earnings"
                }
                .to_string()
            },
        ),
        Line::new(
            "Share count, one year",
            Unit::Percent,
            unless_fund(&|| dilution(books)),
            |change| {
                if change > 0.0 {
                    "More shares: each one owns less of the company"
                } else {
                    "No dilution"
                }
                .to_string()
            },
        ),
        Line::new(
            "Net debt",
            Unit::Money,
            unless(&|| books.net_debt()),
            |debt| {
                if debt > 0.0 {
                    "Debt less cash and securities, without leases"
                } else {
                    "More cash and securities than debt"
                }
                .to_string()
            },
        ),
        Line::new(
            "Interest cover",
            Unit::Times,
            unless(&|| {
                let profit = books.trailing(Concept::OperatingIncome, "operating income")?;
                let interest = books.trailing(Concept::InterestExpense, "interest")?;
                if interest.value <= 0.0 {
                    return Err(format!("{NOT_MEANINGFUL}: no interest paid"));
                }
                Ok(profit.with(interest, profit.value / interest.value))
            }),
            |times| {
                match times {
                    times if times < 1.0 => "Operating profit does not cover the interest",
                    times if times < 3.0 => "Thin: a bad year could leave interest uncovered",
                    _ => "Operating profit covers the interest easily",
                }
                .to_string()
            },
        ),
    ]
}

/// The model's inputs, and what was assumed for them.
struct Model {
    company: Company,
    base: Assumptions,
    source: Source,
    assumed: Vec<Assumed>,
    tax: f64,
}

fn model(books: &Books, market: &Market, shares: &Found) -> Result<Model, String> {
    let sales = books.trailing(Concept::Revenue, "revenue")?;
    let profit = books.trailing(Concept::OperatingIncome, "operating income")?;
    let cash = books.free_cash_flow();
    let claims = books.net_claims()?;
    let shares = shares.clone()?;
    let mut assumed = Vec::new();
    let mut assume = |name, value, unit, from: String| {
        assumed.push(Assumed {
            name,
            value,
            unit,
            from,
        });
        value
    };
    let given = |value: Option<f64>, usual: f64, source: &str| match value.filter(|v| v.is_finite())
    {
        Some(value) => (value, source.to_string()),
        None => (
            usual,
            "a usual figure: no market figure was given".to_string(),
        ),
    };

    let (rate, from) = given(market.risk_free, RISK_FREE, "ten-year government yield");
    let risk_free = assume("Risk-free rate", rate, Unit::Percent, from);
    let (beta, from) = given(market.beta, BETA, "from the price source");
    let beta = assume("Beta", beta, Unit::Score, from);
    let premium = assume(
        "Extra return for shares",
        MARKET_PREMIUM,
        Unit::Percent,
        "our choice; most estimates are 4% to 6%".to_string(),
    );
    let cost_of_equity = risk_free + beta * premium;
    let (tax, from) = match books.tax_rate() {
        Some(tax) => (tax.value, "last twelve months".to_string()),
        None => (
            USUAL_TAX,
            "US federal rate: its own is not usable".to_string(),
        ),
    };
    let tax = assume("Tax rate", tax, Unit::Percent, from);
    let cost_of_debt = assume(
        "Cost of debt before tax",
        risk_free + CREDIT_SPREAD,
        Unit::Percent,
        "risk-free rate and 1.5 points; not the company's own".to_string(),
    );
    let debt = books.debt();
    let owed = assume(
        "Debt",
        debt.map_or(0.0, |debt| debt.value),
        Unit::Money,
        match debt {
            Some(debt) => format!("balance of {}, without leases", debt.source.period_end),
            None => "none found in the newest accounts, so taken as none".to_string(),
        },
    );
    let value = shares.value * market.price;
    let weight = owed / (owed + value);
    let cost = assume(
        "Cost of capital (WACC)",
        cost_of_equity * (1.0 - weight) + cost_of_debt * (1.0 - tax) * weight,
        Unit::Percent,
        format!(
            "{:.1}% shares at {:.1}% and {:.1}% debt after tax",
            (1.0 - weight) * 100.0,
            cost_of_equity * 100.0,
            weight * 100.0
        ),
    );
    let growth = [5, 3]
        .into_iter()
        .find_map(|years| past_growth(books, years).ok().map(|growth| (years, growth)));
    let (years, own) =
        growth.ok_or("its growth is not known: at least four fiscal years are needed")?;
    let growth = assume(
        "Growth, years 1 to 5",
        own.clamp(GROWTH_LIMITS.0, GROWTH_LIMITS.1),
        Unit::Percent,
        format!(
            "its own sales growth over {years} years was {:.1}%; kept within -5% and 15%",
            own * 100.0
        ),
    );
    let returned = books.return_on_capital(tax);
    let (first, from) = match &returned {
        Ok(known) if known.value > RETURN_LIMIT => (
            RETURN_LIMIT,
            format!(
                "its own is {:.0}%; kept at 60% at most",
                known.value * 100.0
            ),
        ),
        Ok(known) if known.value <= 0.0 => (
            cost,
            "its own is negative; the cost of capital is used".to_string(),
        ),
        Ok(known) => (known.value, "last twelve months".to_string()),
        Err(reason) if reason.starts_with(NOT_MEANINGFUL) => (
            RETURN_LIMIT,
            "cash is larger than the capital put in; 60% is our limit".to_string(),
        ),
        Err(reason) => (cost, format!("the cost of capital is used ({reason})")),
    };
    let return_on_capital = assume("Return on new capital", first, Unit::Percent, from);
    let last_growth = assume(
        "Growth forever",
        LAST_GROWTH.min(risk_free),
        Unit::Percent,
        "our choice, below the economy's growth".to_string(),
    );
    let last_return = assume(
        "Return on new capital, forever",
        cost,
        Unit::Percent,
        "equal to the cost of capital: no advantage lasts for ever".to_string(),
    );
    let source = [sales, profit, claims, shares]
        .into_iter()
        .chain(cash.clone().ok())
        .fold(sales.source, |all, known| all.and(known.source));
    let currency = books.facts.currency(books.day);
    Ok(Model {
        company: Company {
            kind: market.kind,
            revenue: Some(sales.value),
            operating_margin: Some(profit.value / sales.value),
            free_cash_flow: cash.ok().map(|cash| cash.value),
            tax_rate: tax,
            stock_pay: StockPay::Expensed,
            net_claims: claims.value,
            shares: shares.value,
            accounts_currency: currency,
            price_currency: market.currency.map(str::to_string),
        },
        base: Assumptions {
            growth,
            steady_years: STEADY_YEARS,
            fade_years: FADE_YEARS,
            return_on_capital,
            last_return_on_capital: last_return,
            cost_of_capital: cost,
            last_cost_of_capital: cost,
            last_growth,
        },
        source,
        assumed,
        tax,
    })
}

fn case_table(model: &Model, price: f64) -> Result<CaseTable, Decline> {
    let margin = model.company.operating_margin.unwrap_or_default();
    let spread = Spread {
        growth: GROWTH_STEP,
        margin: margin.abs() * MARGIN_STEP,
        cost_of_capital: COST_STEP,
    };
    let Cases {
        bear,
        base,
        bull,
        grid,
    } = Cases::new(&model.company, &model.base, &spread)?;
    let case = |name, side: f64, worth: &crate::valuation::Worth| Case {
        name,
        growth: model.base.growth + side * spread.growth,
        margin: margin + side * spread.margin,
        cost_of_capital: model.base.cost_of_capital - side * spread.cost_of_capital,
        per_share: worth.per_share,
        against_price: worth.per_share / price - 1.0,
        last_stage_share: worth.last_stage_share(),
    };
    Ok(CaseTable {
        cases: [
            case("Bear", -1.0, &bear),
            case("Base", 0.0, &base),
            case("Bull", 1.0, &bull),
        ],
        grid,
        source: model.source,
    })
}

type Solve = fn(&Company, &Assumptions, f64) -> Result<f64, Decline>;

fn implied(books: &Books, model: &Result<Model, String>, price: f64) -> Vec<Implied> {
    let one =
        |name, solve: Solve, history: fn(&Books, usize) -> Result<f64, String>, what: &str| {
            let at = |step: f64| -> Result<f64, String> {
                let model = model.as_ref().map_err(String::clone)?;
                let assumed = Assumptions {
                    cost_of_capital: model.base.cost_of_capital + step,
                    last_cost_of_capital: model.base.last_cost_of_capital + step,
                    ..model.base
                };
                solve(&model.company, &assumed, price).map_err(|reason| reason.to_string())
            };
            let value = at(0.0);
            let history: Vec<(usize, Result<f64, String>)> = [3, 5, 10]
                .into_iter()
                .map(|years| (years, history(books, years)))
                .collect();
            let longest = history
                .iter()
                .rev()
                .find_map(|(years, found)| found.as_ref().ok().map(|found| (*years, *found)));
            let meaning = match (&value, longest) {
                (Ok(value), Some((years, own))) => {
                    let side = if *value > own { "more" } else { "less" };
                    format!(
                        "The price needs {} {what}, {side} than the {} of the last {years} years",
                        show(*value, Unit::Percent),
                        show(own, Unit::Percent)
                    )
                }
                _ => String::new(),
            };
            Implied {
                name,
                cheaper_capital: at(-COST_STEP).ok(),
                dearer_capital: at(COST_STEP).ok(),
                source: model
                    .as_ref()
                    .ok()
                    .filter(|_| value.is_ok())
                    .map(|model| model.source),
                value,
                history,
                meaning,
            }
        };
    vec![
        one(
            "Growth the price needs",
            implied_growth,
            past_growth,
            "growth a year for five years",
        ),
        one(
            "Margin the price needs",
            implied_margin,
            past_margin,
            "operating margin",
        ),
    ]
}

/// Works out the whole report.
pub(crate) fn build(facts: &CompanyFacts, market: &Market) -> Report {
    // Without an industry code a bank would pass as a company.
    let kind = match market.kind {
        Kind::Company if facts.looks_like_a_bank(market.today) => Kind::Bank,
        Kind::Company if facts.looks_like_an_insurer(market.today) => Kind::Insurer,
        kind => kind,
    };
    let market = &Market {
        kind,
        ..market.clone()
    };
    let books = Books {
        facts,
        day: market.today,
    };
    let accounts = facts.currency(market.today);
    let mut notes = Vec::new();
    let mut shares = check_shares(&books, market);
    // Everything that needs the price needs one currency.
    let price_reason = match (&accounts, market.currency) {
        _ if !(market.price > 0.0 && market.price.is_finite()) => {
            Some("the price is not known".to_string())
        }
        (Some(accounts), Some(price)) if accounts != price => {
            let decline = Decline::CurrencyMismatch {
                accounts: accounts.clone(),
                price: price.to_string(),
            };
            Some(decline.to_string())
        }
        (Some(_), Some(_)) => None,
        _ => Some(Decline::UnknownCurrency.to_string()),
    };
    if let Some(reason) = &price_reason {
        shares = Err(reason.clone());
    }
    if let Err(reason) = &shares {
        notes.push(format!("No figures per share: {reason}."));
    } else if market.splits.is_none() && market.shares.is_none() {
        notes.push("Nothing was given to check the share count for a split.".to_string());
    }
    let unsuited = Company {
        kind: market.kind,
        // Only the kind is asked about here.
        revenue: Some(1.0),
        operating_margin: Some(1.0),
        free_cash_flow: Some(1.0),
        tax_rate: 0.0,
        stock_pay: StockPay::Expensed,
        net_claims: 0.0,
        shares: 1.0,
        accounts_currency: Some(String::new()),
        price_currency: Some(String::new()),
    }
    .suits_dcf()
    .err()
    .map(|reason| reason.to_string());

    let model = match &unsuited {
        Some(reason) => Err(reason.clone()),
        None => model(&books, market, &shares),
    };
    let tax = model.as_ref().map_or(USUAL_TAX, |model| model.tax);
    let cases = model
        .as_ref()
        .map_err(String::clone)
        .and_then(|model| case_table(model, market.price).map_err(|reason| reason.to_string()));

    let fund = matches!(market.kind, Kind::Fund | Kind::LeveragedFund);
    let financial = matches!(market.kind, Kind::Bank | Kind::Insurer);
    let now = multiples(&books, market.price, market.splits);
    let pasts = past_multiples(facts, market);
    let multiples = MULTIPLES
        .iter()
        .zip(now)
        .zip(pasts)
        .enumerate()
        .map(|(index, (((name, unit), now), pasts))| {
            // Only price / earnings says something about a bank.
            let out = if fund {
                unsuited.clone()
            } else if financial && index != 3 {
                Some("not for banks and insurers: debt is their raw material".to_string())
            } else {
                None
            };
            let now = match (&out, &shares) {
                (Some(reason), _) | (None, Err(reason)) => Err(reason.clone()),
                _ => now,
            };
            let past = match (&out, &price_reason) {
                (Some(reason), _) | (None, Some(reason)) => Err(reason.clone()),
                _ => pasts.and_then(|values| past(values, now.as_ref().ok().map(|now| now.value))),
            };
            let meaning = past.as_ref().ok().and_then(|past| {
                let below = past.below_now?;
                Some(format!(
                    "Higher than {:.0}% of {} past values since {}",
                    below * 100.0,
                    past.count,
                    past.first.year()
                ))
            });
            Multiple {
                line: Line::new(name, *unit, now, |_| meaning.clone().unwrap_or_default()),
                past,
            }
        })
        .collect();

    let cost = model.as_ref().ok().map(|model| model.base.cost_of_capital);
    if market.closes.first().is_some_and(|(first, _)| {
        (market.today - *first).num_days() < i64::from(HISTORY_YEARS) * 365 - 30
    }) {
        notes.push("The past of the multiples is shorter than ten years.".to_string());
    }
    notes.push("Debt leaves out leases. Stock pay counts as a cost.".to_string());
    let newest = facts.newest_period(market.today).map(|period_end| Source {
        period_end,
        filed: facts
            .filing_days(market.today)
            .last()
            .copied()
            .unwrap_or(period_end),
    });
    Report {
        company: facts.name.clone(),
        made_up: false,
        today: market.today,
        price: market.price,
        price_currency: market.currency.map(str::to_string),
        accounts_currency: accounts,
        newest,
        implied: implied(&books, &model, market.price),
        cases,
        multiples,
        quality: quality(&books, market, &shares, tax, cost),
        assumptions: model.map_or(Vec::new(), |model| model.assumed),
        notes,
    }
}

/// An invented company, to look at the screen with.
pub(crate) fn sample() -> Report {
    let (facts, closes) = made_up();
    let mut report = build(&facts, &made_up_market(&closes));
    report.made_up = true;
    report
        .notes
        .insert(0, "MADE-UP EXAMPLE: no such company exists.".to_string());
    report
}

fn made_up_market(closes: &[(NaiveDate, f64)]) -> Market<'_> {
    Market {
        kind: Kind::Company,
        industry: Some(3500),
        today: NaiveDate::from_ymd_opt(2026, 6, 30).unwrap_or_default(),
        price: closes.last().map_or(1.0, |(_, close)| *close),
        currency: Some("USD"),
        closes,
        splits: Some(&[]),
        shares: None,
        beta: Some(1.1),
        risk_free: Some(0.042),
    }
}

/// Twelve yearly reports with sales up 8% a year, and weekly prices.
fn made_up() -> (CompanyFacts, Vec<(NaiveDate, f64)>) {
    made_up_with(|_| 1.0)
}

/// `scale` turns the share count of the report filed in a year into a wrong
/// or a split one.
fn made_up_with(scale: impl Fn(i64) -> f64) -> (CompanyFacts, Vec<(NaiveDate, f64)>) {
    use serde_json::{Map, Value, json};
    // Of the first year, in millions, and how it grows.
    const FLOWS: [(&str, f64, f64); 11] = [
        ("Revenues", 10_000.0, 0.08),
        ("GrossProfit", 4_500.0, 0.085),
        ("SellingGeneralAndAdministrativeExpense", 2_000.0, 0.07),
        ("OperatingIncomeLoss", 1_800.0, 0.09),
        ("NetIncomeLoss", 1_300.0, 0.09),
        ("IncomeTaxExpenseBenefit", 360.0, 0.09),
        ("InterestExpense", 120.0, 0.02),
        ("DepreciationDepletionAndAmortization", 500.0, 0.07),
        ("NetCashProvidedByUsedInOperatingActivities", 1_900.0, 0.09),
        ("PaymentsToAcquirePropertyPlantAndEquipment", 600.0, 0.07),
        (
            "IncomeLossFromContinuingOperationsBeforeIncomeTaxesExtraordinaryItemsNoncontrollingInterest",
            1_660.0,
            0.09,
        ),
    ];
    const BALANCES: [(&str, f64, f64); 11] = [
        ("Assets", 14_000.0, 0.06),
        ("AssetsCurrent", 5_000.0, 0.07),
        ("LiabilitiesCurrent", 3_000.0, 0.06),
        ("Liabilities", 7_500.0, 0.05),
        ("StockholdersEquity", 6_500.0, 0.07),
        ("RetainedEarningsAccumulatedDeficit", 4_000.0, 0.09),
        ("AccountsReceivableNetCurrent", 1_400.0, 0.08),
        ("PropertyPlantAndEquipmentNet", 4_000.0, 0.06),
        ("CashAndCashEquivalentsAtCarryingValue", 1_500.0, 0.08),
        ("LongTermDebtNoncurrent", 3_000.0, 0.02),
        ("LongTermDebtCurrent", 200.0, 0.02),
    ];
    let row = |year: i32, start: bool, value: f64, filed: i32| {
        let mut row = json!({"end": format!("{year}-12-31"), "val": value.round(),
            "filed": format!("{filed}-02-15"), "form": "10-K",
            "accn": format!("made-up-{filed}"), "fy": filed - 1, "fp": "FY"});
        if start {
            row["start"] = json!(format!("{year}-01-01"));
        }
        row
    };
    // Each report has its own year and the one before, as a real one does.
    let rows = |start: bool, first: f64, growth: f64| -> Vec<Value> {
        (2014..=2025)
            .flat_map(|year| [(year - 1, year + 1), (year, year + 1)])
            .map(|(year, filed)| row(year, start, first * (1.0 + growth).powi(year - 2014), filed))
            .collect()
    };
    let mut tags = Map::new();
    for (tag, first, growth) in FLOWS {
        tags.insert(
            tag.to_string(),
            json!({"units": {"USD": rows(true, first * 1e6, growth)}}),
        );
    }
    for (tag, first, growth) in BALANCES {
        tags.insert(
            tag.to_string(),
            json!({"units": {"USD": rows(false, first * 1e6, growth)}}),
        );
    }
    let mut shares = rows(true, 500e6, -0.01);
    for row in &mut shares {
        let filed = row["fy"].as_i64().unwrap_or_default() + 1;
        row["val"] = json!(row["val"].as_f64().unwrap_or_default() * scale(filed));
    }
    tags.insert(
        "WeightedAverageNumberOfDilutedSharesOutstanding".to_string(),
        json!({"units": {"shares": shares}}),
    );
    let body = json!({"cik": 0, "entityName": "Made-Up Example Co", "facts": {"us-gaap": tags}});
    let facts = CompanyFacts::parse(body.to_string().as_bytes()).unwrap_or_default();
    let first = NaiveDate::from_ymd_opt(2015, 1, 2).unwrap_or_default();
    let closes = (0..600)
        .map(|week| {
            let trend = 40.0 * 1.10_f64.powf(f64::from(week) / 52.0);
            let swing = 1.0 + 0.12 * (f64::from(week) / 23.0).sin();
            (first + Duration::weeks(i64::from(week)), trend * swing)
        })
        .collect::<Vec<_>>();
    (facts, closes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(text: &str) -> NaiveDate {
        text.parse().unwrap()
    }

    fn close(left: f64, right: f64) {
        assert!((left - right).abs() < 1e-6 * right.abs(), "{left} {right}");
    }

    fn value(report: &Report, name: &str) -> Result<f64, String> {
        report
            .multiples
            .iter()
            .map(|multiple| &multiple.line)
            .chain(&report.quality)
            // "EV / EBIT" is also how "EV / EBITDA" starts, and comes later.
            .rfind(|line| line.name.starts_with(name))
            .unwrap_or_else(|| panic!("{name}"))
            .value
            .clone()
    }

    /// The expected figures were worked out in Python from the made-up
    /// company's inputs, without this code.
    #[test]
    fn the_sample_agrees_with_sums_done_elsewhere() {
        let report = sample();
        for (name, expected) in [
            ("EV / sales", 2.5412233562603923),
            ("EV / EBITDA", 10.400235609968199),
            ("EV / EBIT", 12.756753571686454),
            ("P / E", 17.51970895625348),
            ("Free cash flow yield", 0.06193378412124177),
            ("Return on capital", 0.25683118990709985),
            ("Accruals", -0.05825727601412549),
            ("Net debt", 481_339_291.0),
            ("Interest cover", 31.130123747865493),
            ("Altman Z-score", 4.964850889758436),
            ("Beneish", -2.6826575024978565),
            // Every sign is good: a growing company with fewer shares.
            ("Piotroski", 9.0),
        ] {
            close(value(&report, name).unwrap(), expected);
        }
        // The same company by the model for non-manufacturers.
        let (facts, closes) = made_up();
        let market = Market {
            industry: None,
            ..made_up_market(&closes)
        };
        let report = build(&facts, &market);
        close(value(&report, "Altman Z''").unwrap(), 4.752563685721649);
    }

    #[test]
    fn the_sample_fills_the_screen_and_says_it_is_made_up() {
        let report = sample();
        assert!(report.made_up && report.company.starts_with("Made-Up"));
        assert!(report.notes[0].starts_with("MADE-UP"));
        let table = report.cases.as_ref().unwrap();
        let [bear, base, bull] = &table.cases;
        assert!(bear.per_share < base.per_share && base.per_share < bull.per_share);
        close(base.against_price, base.per_share / report.price - 1.0);
        assert_eq!(table.grid.values[2][2].as_ref().unwrap(), &base.per_share);
        for implied in &report.implied {
            let value = implied.value.as_ref().unwrap();
            assert!(implied.cheaper_capital.unwrap() < *value);
            assert!(implied.dearer_capital.unwrap() > *value);
            assert!(implied.history.iter().all(|(_, found)| found.is_ok()));
            assert!(implied.meaning.contains("the last 10 years"));
        }
        let growth = report.implied[0].history[1].1.clone().unwrap();
        assert!((growth - 0.08).abs() < 1e-6);
        let newest = Source {
            period_end: day("2025-12-31"),
            filed: day("2026-02-15"),
        };
        assert_eq!(report.newest, Some(newest));
        for line in report
            .multiples
            .iter()
            .map(|multiple| &multiple.line)
            .chain(&report.quality)
        {
            assert_eq!(line.source, Some(newest), "{}", line.name);
            assert!(!line.meaning.is_empty(), "{}", line.name);
        }
        assert!(report.multiples.iter().all(|multiple| {
            multiple.past.as_ref().is_ok_and(|past| {
                past.count >= 10 && past.low <= past.median && past.median <= past.high
            })
        }));
        assert!(
            report
                .assumptions
                .iter()
                .any(|assumed| assumed.name.contains("WACC") && !assumed.from.is_empty())
        );
    }

    #[test]
    fn banks_funds_and_other_currencies_get_reasons() {
        let (facts, closes) = made_up();
        let with = |kind, currency| {
            let market = Market {
                kind,
                currency,
                ..made_up_market(&closes)
            };
            build(&facts, &market)
        };
        let bank = with(Kind::Bank, Some("USD"));
        assert!(bank.cases.unwrap_err().contains("bank"));
        assert!(bank.implied.iter().all(|implied| implied.value.is_err()));
        assert!(bank.multiples[3].line.value.is_ok(), "a bank has a P / E");
        assert!(bank.multiples[0].line.value.is_err());
        assert!(
            bank.quality
                .iter()
                .filter(|line| line.value.is_ok())
                .all(|line| line.name.starts_with("Share count"))
        );
        let fund = with(Kind::LeveragedFund, Some("USD"));
        assert!(fund.cases.unwrap_err().contains("resets daily"));
        assert!(fund.multiples.iter().all(|found| found.line.value.is_err()));
        assert!(fund.quality.iter().all(|line| line.value.is_err()));

        let abroad = with(Kind::Company, Some("CAD"));
        let reason = "its accounts are in USD and its price is in CAD";
        assert_eq!(abroad.cases.as_ref().unwrap_err(), reason);
        assert!(
            abroad
                .multiples
                .iter()
                .all(|found| found.line.value.is_err() && found.past.is_err())
        );
        // What needs no price is still there.
        assert!(value(&abroad, "Return on capital").is_ok());
        assert!(value(&abroad, "Net debt").is_ok());

        let nothing = build(&CompanyFacts::default(), &made_up_market(&closes));
        assert!(nothing.cases.is_err() && nothing.newest.is_none());
        assert!(nothing.quality.iter().all(|line| line.value.is_err()));
    }

    #[test]
    fn a_bank_is_known_by_its_deposits() {
        let row = |start: Option<&str>, value: f64| {
            let mut row = serde_json::json!({"end": "2025-12-31", "val": value, "form": "10-K",
                "filed": "2026-02-15", "accn": "a"});
            if let Some(start) = start {
                row["start"] = serde_json::json!(start);
            }
            serde_json::json!({"units": {"USD": [row]}})
        };
        let body = serde_json::json!({"cik": 1, "entityName": "Bank", "facts": {"us-gaap": {
            "Deposits": row(None, 9e9), "NetIncomeLoss": row(Some("2025-01-01"), 1e8),
        }}});
        let facts = CompanyFacts::parse(body.to_string().as_bytes()).unwrap();
        let market = Market {
            industry: None,
            ..made_up_market(&[])
        };
        let report = build(&facts, &market);
        assert_eq!(
            report.cases.unwrap_err(),
            Decline::Bank.to_string(),
            "without an industry code"
        );
    }

    #[test]
    fn a_split_after_the_filing_is_put_right_or_stops_the_figures() {
        let (facts, closes) = made_up();
        let market = made_up_market(&closes);
        let before = build(&facts, &market);
        // Four new shares for one: a quarter of the price.
        let split = [Split {
            date: day("2026-05-01"),
            ratio: 4.0,
        }];
        let quarter: Vec<(NaiveDate, f64)> = closes
            .iter()
            .map(|(date, close)| (*date, close / 4.0))
            .collect();
        let after = Market {
            price: market.price / 4.0,
            closes: &quarter,
            splits: Some(&split),
            ..market.clone()
        };
        let report = build(&facts, &after);
        for (left, right) in report.multiples.iter().zip(&before.multiples) {
            close(
                left.line.value.clone().unwrap(),
                right.line.value.clone().unwrap(),
            );
            close(
                left.past.as_ref().unwrap().median,
                right.past.as_ref().unwrap().median,
            );
        }
        // Nobody told us about the split, but the price source has more shares.
        let count = before_split_shares(&facts);
        let unaware = Market {
            splits: None,
            shares: Some(count * 4.0),
            ..after.clone()
        };
        let report = build(&facts, &unaware);
        assert!(report.cases.unwrap_err().contains("split"));
        assert!(
            report
                .multiples
                .iter()
                .all(|found| found.line.value.is_err())
        );
        // Nothing to check with is said.
        let blind = Market {
            splits: None,
            ..market
        };
        let report = build(&facts, &blind);
        assert!(report.notes.iter().any(|note| note.contains("split")));
    }

    #[test]
    fn a_wrong_share_count_in_the_past_is_skipped_and_a_jump_stops_the_past() {
        let past = |scale: fn(i64) -> f64| {
            let (facts, closes) = made_up_with(scale);
            let report = build(&facts, &made_up_market(&closes));
            assert!(value(&report, "P / E").is_ok());
            report.multiples[3].past.clone()
        };
        let good = past(|_| 1.0).unwrap();
        // One report counted in millions, as Coca-Cola's did in 2018.
        let skipped = past(|filed| if filed == 2020 { 1e-6 } else { 1.0 }).unwrap();
        assert_eq!(skipped.count, good.count - 1);
        assert!(skipped.high < 2.0 * good.high && skipped.low > good.low / 2.0);
        // A split in 2020 that nobody told us about.
        let split = past(|filed| if filed < 2020 { 0.25 } else { 1.0 });
        assert!(split.unwrap_err().contains("jumps"));
    }

    fn before_split_shares(facts: &CompanyFacts) -> f64 {
        facts
            .latest(Concept::DilutedShares, day("2026-06-30"))
            .unwrap()
            .value
    }

    #[test]
    fn a_report_only_uses_what_was_filed_by_its_day() {
        let (facts, closes) = made_up();
        let market = made_up_market(&closes);
        for (today, year) in [("2026-02-14", "2024-12-31"), ("2026-02-15", "2025-12-31")] {
            let report = build(
                &facts,
                &Market {
                    today: day(today),
                    ..market.clone()
                },
            );
            assert_eq!(report.newest.unwrap().period_end, day(year));
            for multiple in &report.multiples {
                let source = multiple.line.source.unwrap();
                assert!(source.filed <= day(today));
                assert_eq!(source.period_end, day(year));
            }
        }
    }

    #[test]
    fn values_are_printed_short() {
        assert_eq!(show(0.0834, Unit::Percent), "8.3%");
        assert_eq!(show(-56_830e6, Unit::Money), "-56.8B");
        assert_eq!(show(1.234e12, Unit::Money), "1.2T");
        assert_eq!(show(17.52, Unit::Times), "17.5x");
        assert_eq!(show(-2.683, Unit::Score), "-2.68");
    }
}
