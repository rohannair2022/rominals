//! What a company had reported by a given day, from the SEC's company facts
//! (<https://data.sec.gov/api/xbrl/companyfacts/CIK##########.json>). No
//! network here: the caller hands over the JSON.
//!
//! - Every fact keeps the end of its period AND the day it was filed. An as-of
//!   query sees only filings up to and including that day. Many arrive after
//!   the close, so a trading test should act on the next session.
//! - Of several filings for one period the newest known on the day wins. The
//!   older ones are kept: see [`CompanyFacts::history`].
//! - The SEC's `fy` and `fp` describe the FILING, not the period: a 10-K for
//!   2010 labels its 2008 column 2010 too. Periods go by their dates only.
//! - A figure that isn't there is a [`Gap`] with its reason, never a zero.
//! - Not handled: share splits. Compare share counts across one with care.

use chrono::{Duration, NaiveDate};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;

/// 52 weeks are 364 days, 53 are 371.
const YEAR_DAYS: std::ops::RangeInclusive<i64> = 350..=380;
/// 12 weeks (84) to the 17-week last quarter some retailers have (119).
const QUARTER_DAYS: std::ops::RangeInclusive<i64> = 77..=125;
/// How far apart two dates can be and still be the same fiscal boundary.
const BOUNDARY_DAYS: i64 = 3;
/// A quarter of 14 weeks makes this year's stretch longer than last year's.
const STRETCH_DAYS: i64 = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Money over a period, which adds up across quarters.
    Flow,
    /// Money on a day.
    Balance,
    /// An average number of shares over a period, which does not add up.
    AverageShares,
}

/// A line of the accounts and the tags it is filed under, best first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Concept {
    Revenue,
    OperatingIncome,
    PretaxIncome,
    IncomeTax,
    NetIncome,
    OperatingCashFlow,
    CapitalSpending,
    // Only the tests ask for it so far.
    #[cfg_attr(not(test), allow(dead_code))]
    StockCompensation,
    Depreciation,
    InterestExpense,
    DilutedShares,
    Cash,
    /// Without the part due within a year.
    LongTermDebt,
    LongTermDebtDue,
    /// Both parts together.
    AllLongTermDebt,
    /// Commercial paper and bank loans.
    ShortTermDebt,
    Assets,
    Equity,
    /// With the part of other owners of its subsidiaries.
    AllEquity,
    GrossProfit,
    CostOfSales,
    /// Selling and administration together, and each alone.
    Overhead,
    Selling,
    Administration,
    Investments,
    LongInvestments,
    CurrentAssets,
    CurrentLiabilities,
    Liabilities,
    RetainedEarnings,
    Receivables,
    Property,
    Minorities,
    PreferredStock,
    /// On the cover of a report, on a day after the period.
    SharesOutstanding,
}

/// Lines that are in every set of accounts: they say how new those are.
const MAIN_FLOWS: [Concept; 4] = [
    Concept::Revenue,
    Concept::NetIncome,
    Concept::OperatingIncome,
    Concept::OperatingCashFlow,
];

/// Reports with accounts in them. An 8-K counts: companies file old years
/// again in one after a change of segments or rules. Proxies and prospectuses
/// don't: they round, and mix up units.
const FORMS: [&str; 9] = [
    "10-K", "10-Q", "10-KT", "10-QT", "20-F", "40-F", "6-K", "8-K", "10-K405",
];
const YEARLY_FORMS: [&str; 6] = ["10-K", "10-KT", "20-F", "40-F", "8-K", "10-K405"];

impl Concept {
    pub(crate) fn kind(self) -> Kind {
        match self {
            Self::Revenue
            | Self::OperatingIncome
            | Self::PretaxIncome
            | Self::IncomeTax
            | Self::NetIncome
            | Self::OperatingCashFlow
            | Self::CapitalSpending
            | Self::StockCompensation
            | Self::Depreciation
            | Self::InterestExpense
            | Self::GrossProfit
            | Self::CostOfSales
            | Self::Overhead
            | Self::Selling
            | Self::Administration => Kind::Flow,
            Self::DilutedShares | Self::SharesOutstanding => Kind::AverageShares,
            _ => Kind::Balance,
        }
    }

    /// US GAAP tags, then the IFRS ones of foreign companies.
    fn tags(self) -> &'static [&'static str] {
        match self {
            Self::Revenue => &[
                "Revenues",
                "RevenueFromContractWithCustomerExcludingAssessedTax",
                "RevenueFromContractWithCustomerIncludingAssessedTax",
                "SalesRevenueNet",
                "SalesRevenueGoodsNet",
                "Revenue",
            ],
            Self::OperatingIncome => &["OperatingIncomeLoss", "ProfitLossFromOperatingActivities"],
            Self::PretaxIncome => &[
                "IncomeLossFromContinuingOperationsBeforeIncomeTaxesExtraordinaryItemsNoncontrollingInterest",
                "IncomeLossFromContinuingOperationsBeforeIncomeTaxesMinorityInterestAndIncomeLossFromEquityMethodInvestments",
                "ProfitLossBeforeTax",
            ],
            Self::IncomeTax => &[
                "IncomeTaxExpenseBenefit",
                "IncomeTaxExpenseContinuingOperations",
            ],
            Self::NetIncome => &["NetIncomeLoss", "ProfitLossAttributableToOwnersOfParent"],
            Self::OperatingCashFlow => &[
                "NetCashProvidedByUsedInOperatingActivities",
                "NetCashProvidedByUsedInOperatingActivitiesContinuingOperations",
                "CashFlowsFromUsedInOperatingActivities",
            ],
            Self::CapitalSpending => &[
                "PaymentsToAcquirePropertyPlantAndEquipment",
                "PaymentsToAcquireProductiveAssets",
                "PurchaseOfPropertyPlantAndEquipmentClassifiedAsInvestingActivities",
            ],
            Self::StockCompensation => &["ShareBasedCompensation"],
            Self::Depreciation => &[
                "DepreciationDepletionAndAmortization",
                "DepreciationAmortizationAndAccretionNet",
                "DepreciationAndAmortization",
                "DepreciationAmortizationAndOther",
            ],
            Self::InterestExpense => &["InterestExpense", "InterestExpenseNonoperating"],
            Self::DilutedShares => &[
                "WeightedAverageNumberOfDilutedSharesOutstanding",
                "AdjustedWeightedAverageShares",
            ],
            Self::Cash => &[
                "CashAndCashEquivalentsAtCarryingValue",
                "CashAndCashEquivalents",
            ],
            Self::LongTermDebt => &[
                "LongTermDebtNoncurrent",
                "LongTermDebtAndCapitalLeaseObligations",
            ],
            Self::LongTermDebtDue => &[
                "LongTermDebtCurrent",
                "LongTermDebtAndCapitalLeaseObligationsCurrent",
            ],
            Self::AllLongTermDebt => &[
                "LongTermDebt",
                "LongTermDebtAndCapitalLeaseObligationsIncludingCurrentMaturities",
            ],
            Self::ShortTermDebt => &[
                "ShortTermBorrowings",
                "NotesAndLoansPayable",
                "CommercialPaper",
            ],
            Self::Selling => &["SellingAndMarketingExpense"],
            Self::Administration => &["GeneralAndAdministrativeExpense"],
            Self::LongInvestments => &["MarketableSecuritiesNoncurrent"],
            Self::AllEquity => &[
                "StockholdersEquityIncludingPortionAttributableToNoncontrollingInterest",
                "Equity",
            ],
            Self::GrossProfit => &["GrossProfit"],
            Self::CostOfSales => &[
                "CostOfRevenue",
                "CostOfGoodsAndServicesSold",
                "CostOfGoodsSold",
            ],
            Self::Overhead => &["SellingGeneralAndAdministrativeExpense"],
            Self::Investments => &[
                "ShortTermInvestments",
                "MarketableSecuritiesCurrent",
                "AvailableForSaleSecuritiesDebtSecuritiesCurrent",
            ],
            Self::CurrentAssets => &["AssetsCurrent", "CurrentAssets"],
            Self::CurrentLiabilities => &["LiabilitiesCurrent", "CurrentLiabilities"],
            Self::Liabilities => &["Liabilities"],
            Self::RetainedEarnings => &["RetainedEarningsAccumulatedDeficit", "RetainedEarnings"],
            Self::Receivables => &["AccountsReceivableNetCurrent", "ReceivablesNetCurrent"],
            Self::Property => &["PropertyPlantAndEquipmentNet"],
            Self::Minorities => &["MinorityInterest", "NoncontrollingInterests"],
            Self::PreferredStock => &["PreferredStockValue"],
            Self::SharesOutstanding => &["EntityCommonStockSharesOutstanding"],
            Self::Assets => &["Assets"],
            Self::Equity => &["StockholdersEquity", "EquityAttributableToOwnersOfParent"],
        }
    }
}

/// One figure in one filing.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Fact {
    pub(crate) tag: String,
    /// None for a balance on a day.
    pub(crate) start: Option<NaiveDate>,
    pub(crate) end: NaiveDate,
    pub(crate) filed: NaiveDate,
    pub(crate) value: f64,
    /// "USD", "TWD", "shares".
    pub(crate) unit: String,
    pub(crate) accession: String,
    pub(crate) form: String,
    /// Fiscal year and period of the filing, not of this figure.
    pub(crate) filing_year: Option<i64>,
    pub(crate) filing_period: Option<String>,
}

impl Fact {
    /// Days covered, with both ends.
    fn days(&self) -> Option<i64> {
        Some((self.end - self.start?).num_days() + 1)
    }

    fn is_year(&self) -> bool {
        self.days().is_some_and(|days| YEAR_DAYS.contains(&days))
    }

    fn period(&self) -> (Option<NaiveDate>, NaiveDate) {
        (self.start, self.end)
    }
}

/// Why there is no figure.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Gap {
    /// No filing by that day has it under a tag we know.
    NotReported,
    /// It was reported once, but not in the newest accounts.
    Stale { last: NaiveDate },
    /// Only in a currency other than the one the accounts are in.
    OtherCurrency { wanted: String, found: String },
    /// Some of the quarters are missing.
    Incomplete,
    /// The year was restated and the quarters weren't, or the other way
    /// around, so adding them would mix two sets of rules.
    MixedBasis,
    /// Share counts and balances can't be added over quarters.
    NotAdditive,
}

impl fmt::Display for Gap {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotReported => write!(out, "not reported"),
            Self::Stale { last } => write!(out, "not reported since {last}"),
            Self::OtherCurrency { wanted, found } => {
                write!(out, "reported in {found}, the accounts are in {wanted}")
            }
            Self::Incomplete => write!(out, "some quarters are missing"),
            Self::MixedBasis => write!(out, "restated for only part of the year"),
            Self::NotAdditive => write!(out, "can't be added over quarters"),
        }
    }
}

/// How a sum was put together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Method {
    /// As filed for exactly that period.
    Reported,
    /// Two stretches from the same first day, subtracted. Fourth quarters,
    /// and all but the first in cash flow statements, only exist this way.
    Difference,
    /// The last full year, plus this year so far, less the same stretch of
    /// last year.
    RolledForward,
    FourQuarters,
}

/// A figure over a period, with where it came from.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Amount {
    pub(crate) value: f64,
    pub(crate) unit: String,
    pub(crate) start: NaiveDate,
    pub(crate) end: NaiveDate,
    /// The newest filing it needed: before this day nobody could know it.
    pub(crate) filed: NaiveDate,
    pub(crate) method: Method,
    pub(crate) accessions: Vec<String>,
}

impl Amount {
    fn new(value: f64, start: NaiveDate, end: NaiveDate, method: Method, from: &[&Fact]) -> Self {
        let mut accessions: Vec<String> = from.iter().map(|fact| fact.accession.clone()).collect();
        accessions.sort();
        accessions.dedup();
        Self {
            value,
            unit: from.first().map_or(String::new(), |fact| fact.unit.clone()),
            start,
            end,
            filed: from.iter().map(|fact| fact.filed).max().unwrap_or(end),
            method,
            accessions,
        }
    }

    fn days(&self) -> i64 {
        (self.end - self.start).num_days() + 1
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct CompanyFacts {
    pub(crate) name: String,
    // Only the tests read it so far.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) cik: u64,
    facts: BTreeMap<String, Vec<Fact>>,
}

impl CompanyFacts {
    /// Rows without a value, an end or a filing date are dropped.
    pub(crate) fn parse(body: &[u8]) -> Result<Self, String> {
        let data: Value =
            serde_json::from_slice(body).map_err(|err| format!("not company facts: {err}"))?;
        let spaces = data["facts"]
            .as_object()
            .ok_or("the company facts have no facts")?;
        let mut facts: BTreeMap<String, Vec<Fact>> = BTreeMap::new();
        for space in ["us-gaap", "ifrs-full", "dei"] {
            let Some(tags) = spaces.get(space).and_then(Value::as_object) else {
                continue;
            };
            for (tag, about) in tags {
                let Some(units) = about["units"].as_object() else {
                    continue;
                };
                for (unit, rows) in units {
                    let rows = rows.as_array().into_iter().flatten();
                    facts
                        .entry(tag.clone())
                        .or_default()
                        .extend(rows.filter_map(|row| read(tag, unit, row)));
                }
            }
        }
        Ok(Self {
            name: data["entityName"].as_str().unwrap_or_default().to_string(),
            cik: match &data["cik"] {
                Value::String(cik) => cik.parse().unwrap_or_default(),
                cik => cik.as_u64().unwrap_or_default(),
            },
            facts,
        })
    }

    fn known(&self, as_of: NaiveDate) -> impl Iterator<Item = &Fact> {
        self.facts
            .values()
            .flatten()
            .filter(move |fact| fact.filed <= as_of)
    }

    /// The currency most of the newest filing is in. Foreign companies add a
    /// column in dollars for convenience.
    pub(crate) fn currency(&self, as_of: NaiveDate) -> Option<String> {
        let money = || self.known(as_of).filter(|fact| is_currency(&fact.unit));
        let newest = money()
            .map(|fact| (fact.filed, fact.accession.as_str()))
            .max()?;
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for fact in money().filter(|fact| (fact.filed, fact.accession.as_str()) == newest) {
            *counts.entry(&fact.unit).or_default() += 1;
        }
        counts
            .into_iter()
            .max_by_key(|(_, count)| *count)
            .map(|(unit, _)| unit.to_string())
    }

    /// The last day covered by any accounts filed by then. Only main lines
    /// count: a table of buybacks can run past the end of the year.
    pub(crate) fn newest_period(&self, as_of: NaiveDate) -> Option<NaiveDate> {
        MAIN_FLOWS
            .iter()
            .flat_map(|concept| concept.tags())
            .filter_map(|tag| self.facts.get(*tag))
            .flatten()
            .filter(|fact| fact.filed <= as_of)
            .filter(|fact| {
                fact.days()
                    .is_some_and(|days| days >= *QUARTER_DAYS.start())
            })
            .map(|fact| fact.end)
            .max()
    }

    /// Every filing of one period, oldest first: the original and what it was
    /// restated to.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn history(
        &self,
        concept: Concept,
        start: Option<NaiveDate>,
        end: NaiveDate,
        as_of: NaiveDate,
    ) -> Vec<&Fact> {
        let mut found: Vec<&Fact> = concept
            .tags()
            .iter()
            .filter_map(|tag| self.facts.get(*tag))
            .flatten()
            .filter(|fact| fact.filed <= as_of && fact.period() == (start, end))
            .collect();
        found.sort_by_key(|fact| (fact.filed, &fact.accession));
        found
    }

    /// The newest filing of each period under one tag, in one unit.
    fn series(&self, tag: &str, unit: &str, as_of: NaiveDate) -> Vec<&Fact> {
        let mut newest: BTreeMap<(Option<NaiveDate>, NaiveDate), &Fact> = BTreeMap::new();
        let facts = self.facts.get(tag).into_iter().flatten();
        for fact in facts.filter(|fact| fact.filed <= as_of && fact.unit == unit) {
            let kept = newest.entry(fact.period()).or_insert(fact);
            if (fact.filed, &fact.accession) >= (kept.filed, &kept.accession) {
                *kept = fact;
            }
        }
        newest.into_values().collect()
    }

    /// The tag with the newest figure, and the periods that only another tag
    /// has. That one is used only if both agree wherever they overlap:
    /// "contract revenue" is all of the revenue for some companies and part of
    /// it for others.
    fn line(&self, concept: Concept, as_of: NaiveDate) -> Result<Vec<&Fact>, Gap> {
        let unit = match concept.kind() {
            Kind::AverageShares => "shares".to_string(),
            _ => self.currency(as_of).ok_or(Gap::NotReported)?,
        };
        let balance = concept.kind() == Kind::Balance;
        let mut all: Vec<Vec<&Fact>> = concept
            .tags()
            .iter()
            .map(|tag| {
                let mut series = self.series(tag, &unit, as_of);
                series.retain(|fact| fact.start.is_none() == balance);
                series
            })
            .filter(|series| !series.is_empty())
            .collect();
        let last = |series: &[&Fact]| series.iter().map(|fact| fact.end).max();
        let Some(best) = (0..all.len()).rev().max_by_key(|index| last(&all[*index])) else {
            let other = concept
                .tags()
                .iter()
                .filter_map(|tag| self.facts.get(*tag))
                .flatten()
                .find(|fact| fact.filed <= as_of && is_currency(&fact.unit) && fact.unit != unit);
            return Err(other.map_or(Gap::NotReported, |fact| Gap::OtherCurrency {
                wanted: unit,
                found: fact.unit.clone(),
            }));
        };
        let mut line = all.remove(best);
        for other in all {
            let mut shared = 0;
            let agree = other.iter().all(|fact| {
                line.iter()
                    .find(|known| known.period() == fact.period())
                    .is_none_or(|known| {
                        shared += 1;
                        known.value == fact.value
                    })
            });
            if agree && shared > 0 {
                let new: Vec<&Fact> = other
                    .into_iter()
                    .filter(|fact| !line.iter().any(|known| known.period() == fact.period()))
                    .collect();
                line.extend(new);
            }
        }
        if let (Some(last), Some(newest)) = (last(&line), self.newest_period(as_of))
            && (newest - last).num_days() > STRETCH_DAYS
        {
            return Err(Gap::Stale { last });
        }
        line.sort_by_key(|fact| (fact.end, fact.start));
        Ok(line)
    }

    /// The newest balance, or the average share count of the newest quarter.
    pub(crate) fn latest(&self, concept: Concept, as_of: NaiveDate) -> Result<&Fact, Gap> {
        // Sorted by end and then start, so the last is also the shortest.
        self.line(concept, as_of)?
            .last()
            .copied()
            .ok_or(Gap::NotReported)
    }

    /// Full fiscal years as filed, oldest first. Twelve months up to another
    /// day of the year are left out, and so is a second row for one year.
    pub(crate) fn years(&self, concept: Concept, as_of: NaiveDate) -> Result<Vec<&Fact>, Gap> {
        let mut line = self.line(concept, as_of)?;
        line.retain(|fact| {
            fact.is_year() && YEARLY_FORMS.contains(&fact.form.trim_end_matches("/A"))
        });
        let mut years: Vec<&Fact> = Vec::new();
        for fact in line.into_iter().rev() {
            match years.last_mut() {
                // Sorted by end, so the same year's rows follow each other.
                Some(kept) if (kept.end - fact.end).num_days() <= BOUNDARY_DAYS => {
                    if fact.filed > kept.filed {
                        *kept = fact;
                    }
                }
                Some(kept)
                    if kept
                        .start
                        .is_some_and(|start| (fact.end - start).num_days() > BOUNDARY_DAYS) => {}
                _ => years.push(fact),
            }
        }
        years.reverse();
        Ok(years)
    }

    /// The day the value now used was first filed after a different one.
    fn changed(&self, fact: &Fact, as_of: NaiveDate) -> Option<NaiveDate> {
        let filings: Vec<&Fact> = self
            .facts
            .get(&fact.tag)?
            .iter()
            .filter(|other| {
                other.filed <= as_of && other.period() == fact.period() && other.unit == fact.unit
            })
            .collect();
        let old = filings
            .iter()
            .filter(|other| other.value != fact.value)
            .map(|other| other.filed)
            .max()?;
        filings
            .iter()
            .filter(|other| other.value == fact.value && other.filed >= old)
            .map(|other| other.filed)
            .min()
    }

    /// The figure for a day, or for the fiscal year that ended on it.
    pub(crate) fn on(&self, concept: Concept, end: NaiveDate, as_of: NaiveDate) -> Option<&Fact> {
        concept
            .tags()
            .iter()
            .find_map(|tag| self.under(tag, concept, end, as_of))
    }

    /// The figures for two days or years, under the same tag.
    pub(crate) fn pair(
        &self,
        concept: Concept,
        now: NaiveDate,
        before: NaiveDate,
        as_of: NaiveDate,
    ) -> Option<(&Fact, &Fact)> {
        concept.tags().iter().find_map(|tag| {
            self.under(tag, concept, now, as_of)
                .zip(self.under(tag, concept, before, as_of))
        })
    }

    fn under(
        &self,
        tag: &str,
        concept: Concept,
        end: NaiveDate,
        as_of: NaiveDate,
    ) -> Option<&Fact> {
        let unit = match concept.kind() {
            Kind::AverageShares => "shares".to_string(),
            _ => self.currency(as_of)?,
        };
        self.series(tag, &unit, as_of)
            .into_iter()
            .filter(|fact| (fact.end - end).num_days().abs() <= BOUNDARY_DAYS)
            .filter(|fact| match concept.kind() {
                Kind::Balance => fact.start.is_none(),
                _ => fact.is_year(),
            })
            .max_by_key(|fact| fact.filed)
    }

    /// Whether the newest accounts have a line under one of these tags.
    fn has_lately(&self, tags: &[&str], as_of: NaiveDate) -> bool {
        let Some(newest) = self.newest_period(as_of) else {
            return false;
        };
        tags.iter()
            .filter_map(|tag| self.facts.get(*tag))
            .flatten()
            .any(|fact| fact.filed <= as_of && (newest - fact.end).num_days() < 400)
    }

    /// Takes customers' deposits, or reports income the way banks do.
    pub(crate) fn looks_like_a_bank(&self, as_of: NaiveDate) -> bool {
        self.has_lately(
            &["Deposits", "DepositsFromCustomers", "NoninterestIncome"],
            as_of,
        )
    }

    /// Earns insurance premiums.
    pub(crate) fn looks_like_an_insurer(&self, as_of: NaiveDate) -> bool {
        self.has_lately(&["PremiumsEarnedNet"], as_of)
    }

    /// The days on which accounts were filed, oldest first.
    pub(crate) fn filing_days(&self, as_of: NaiveDate) -> Vec<NaiveDate> {
        let mut days: Vec<NaiveDate> = MAIN_FLOWS
            .iter()
            .flat_map(|concept| concept.tags())
            .filter_map(|tag| self.facts.get(*tag))
            .flatten()
            .filter(|fact| fact.filed <= as_of)
            .map(|fact| fact.filed)
            .collect();
        days.sort();
        days.dedup();
        days
    }

    /// Whether a shorter stretch can be taken off `long`: both restated or
    /// neither.
    fn same_basis(&self, long: &Fact, short: &Fact, as_of: NaiveDate) -> bool {
        let changed = |fact: &Fact| self.changed(fact, as_of);
        let seen_since = |fact: &Fact, day: NaiveDate| fact.filed >= day;
        // The shorter stretch of last year is only filed again with this
        // year's report, up to a year after the full year was restated.
        let followed = |day: NaiveDate| {
            changed(long)
                .is_some_and(|first| (0..=*YEAR_DAYS.end()).contains(&(day - first).num_days()))
        };
        changed(long).is_none_or(|day| seen_since(short, day))
            && changed(short).is_none_or(|day| seen_since(long, day) || followed(day))
    }

    /// `long` without `short`, which starts on the same day.
    fn difference(&self, long: &Fact, short: &Fact, as_of: NaiveDate) -> Result<Amount, Gap> {
        if !self.same_basis(long, short, as_of) {
            return Err(Gap::MixedBasis);
        }
        Ok(Amount::new(
            long.value - short.value,
            short.end + Duration::days(1),
            long.end,
            Method::Difference,
            &[long, short],
        ))
    }

    /// The quarter that ends on this day, as filed or else worked out.
    fn quarter_ending(
        &self,
        line: &[&Fact],
        end: NaiveDate,
        as_of: NaiveDate,
    ) -> Result<Amount, Gap> {
        let ending = || {
            line.iter()
                .filter(|fact| (fact.end - end).num_days().abs() <= BOUNDARY_DAYS)
        };
        for fact in ending() {
            if let Some(start) = fact.start
                && QUARTER_DAYS.contains(&fact.days().unwrap_or_default())
            {
                return Ok(Amount::new(
                    fact.value,
                    start,
                    fact.end,
                    Method::Reported,
                    &[fact],
                ));
            }
        }
        let mut gap = Gap::Incomplete;
        for long in ending() {
            for short in line.iter().filter(|short| {
                short.start == long.start
                    && QUARTER_DAYS.contains(&(long.end - short.end).num_days())
            }) {
                match self.difference(long, short, as_of) {
                    Ok(amount) => return Ok(amount),
                    Err(found) => gap = found,
                }
            }
        }
        Err(gap)
    }

    /// The newest quarters in a row, newest first, at most `count`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn quarters(
        &self,
        concept: Concept,
        count: usize,
        as_of: NaiveDate,
    ) -> Result<Vec<Amount>, Gap> {
        if concept.kind() != Kind::Flow {
            return Err(Gap::NotAdditive);
        }
        let line = self.line(concept, as_of)?;
        let mut end = line.last().ok_or(Gap::NotReported)?.end;
        let mut found = Vec::new();
        while found.len() < count {
            match self.quarter_ending(&line, end, as_of) {
                Ok(quarter) => {
                    end = quarter.start - Duration::days(1);
                    found.push(quarter);
                }
                Err(gap) if found.is_empty() => return Err(gap),
                Err(_) => break,
            }
        }
        Ok(found)
    }

    /// The last twelve months known on that day.
    pub(crate) fn trailing_year(&self, concept: Concept, as_of: NaiveDate) -> Result<Amount, Gap> {
        if concept.kind() != Kind::Flow {
            return Err(Gap::NotAdditive);
        }
        let line = self.line(concept, as_of)?;
        let end = line.last().ok_or(Gap::NotReported)?.end;
        let year = |fact: &&&Fact| fact.is_year();
        if let Some(fact) = line.iter().filter(year).find(|fact| fact.end == end)
            && let Some(start) = fact.start
        {
            return Ok(Amount::new(
                fact.value,
                start,
                end,
                Method::Reported,
                &[fact],
            ));
        }
        match self.rolled_forward(&line, end, as_of) {
            // Four quarters would mix the two sets of rules without a sign.
            Err(Gap::MixedBasis) => return Err(Gap::MixedBasis),
            Err(_) => {}
            found => return found,
        }
        let mut quarters = Vec::new();
        let mut next = end;
        for _ in 0..4 {
            let quarter = self.quarter_ending(&line, next, as_of)?;
            next = quarter.start - Duration::days(1);
            quarters.push(quarter);
        }
        // A quarter restated since, even last year's twin of the newest one,
        // means that quarters filed before that are on the old rules.
        let first = quarters[3].start - Duration::days(*QUARTER_DAYS.end());
        let changed = line
            .iter()
            .filter(|fact| fact.end >= first)
            .filter_map(|fact| self.changed(fact, as_of))
            .max();
        if changed.is_some_and(|day| quarters.iter().any(|quarter| quarter.filed < day)) {
            return Err(Gap::MixedBasis);
        }
        let mut accessions: Vec<String> = quarters
            .iter()
            .flat_map(|quarter| quarter.accessions.clone())
            .collect();
        accessions.sort();
        accessions.dedup();
        let sum = Amount {
            value: quarters.iter().map(|quarter| quarter.value).sum(),
            unit: quarters[0].unit.clone(),
            start: quarters[3].start,
            end: quarters[0].end,
            filed: quarters
                .iter()
                .map(|quarter| quarter.filed)
                .max()
                .unwrap_or(end),
            method: Method::FourQuarters,
            accessions,
        };
        if YEAR_DAYS.contains(&sum.days()) {
            Ok(sum)
        } else {
            Err(Gap::Incomplete)
        }
    }

    fn rolled_forward(
        &self,
        line: &[&Fact],
        end: NaiveDate,
        as_of: NaiveDate,
    ) -> Result<Amount, Gap> {
        // The longest stretch comes first of those with the same end.
        let so_far = line
            .iter()
            .find(|fact| fact.end == end)
            .ok_or(Gap::Incomplete)?;
        let (start, days) = so_far.start.zip(so_far.days()).ok_or(Gap::Incomplete)?;
        let near =
            |left: NaiveDate, right: NaiveDate| (left - right).num_days().abs() <= BOUNDARY_DAYS;
        let year = line
            .iter()
            .filter(|fact| fact.is_year())
            .find(|fact| near(fact.end, start - Duration::days(1)))
            .ok_or(Gap::Incomplete)?;
        let before = line
            .iter()
            .filter(|fact| !fact.is_year())
            .filter(|fact| {
                fact.start
                    .zip(year.start)
                    .is_some_and(|(left, right)| near(left, right))
            })
            .find(|fact| {
                fact.days()
                    .is_some_and(|before| (before - days).abs() <= STRETCH_DAYS)
            })
            .ok_or(Gap::Incomplete)?;
        if !self.same_basis(year, before, as_of) {
            return Err(Gap::MixedBasis);
        }
        Ok(Amount::new(
            year.value + so_far.value - before.value,
            before.end + Duration::days(1),
            end,
            Method::RolledForward,
            &[year, so_far, before],
        ))
    }
}

/// "USD", but not "shares", "pure" or "USD/shares".
fn is_currency(unit: &str) -> bool {
    unit.len() == 3 && unit.bytes().all(|byte| byte.is_ascii_uppercase())
}

fn read(tag: &str, unit: &str, row: &Value) -> Option<Fact> {
    let day = |key: &str| row[key].as_str()?.parse::<NaiveDate>().ok();
    let text = |key: &str| row[key].as_str().map(str::to_string);
    // A start that can't be read must not turn a period into a balance.
    let start = match &row["start"] {
        Value::Null => None,
        _ => Some(day("start")?),
    };
    let (end, filed) = (day("end")?, day("filed")?);
    let form = text("form")?;
    // Nobody can report a period before it is over.
    if end > filed || !FORMS.contains(&form.trim_end_matches("/A")) {
        return None;
    }
    Some(Fact {
        tag: tag.to_string(),
        start,
        end,
        filed,
        value: row["val"].as_f64().filter(|value| value.is_finite())?,
        unit: unit.to_string(),
        accession: text("accn")?,
        form,
        filing_year: row["fy"].as_i64(),
        filing_period: text("fp"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn day(text: &str) -> NaiveDate {
        text.parse().unwrap()
    }

    /// Start, end, value, filed.
    type Row = (&'static str, &'static str, f64, &'static str);

    fn rows(rows: &[Row]) -> Value {
        rows.iter()
            .map(|(start, end, value, filed)| {
                let mut row = json!({"end": end, "val": value, "filed": filed,
                    "accn": format!("a-{filed}"), "form": "10-Q", "fy": 2024, "fp": "Q1"});
                if !start.is_empty() {
                    row["start"] = json!(start);
                }
                row
            })
            .collect()
    }

    fn company(tags: Value) -> CompanyFacts {
        let body = json!({"cik": 1, "entityName": "Test", "facts": {"us-gaap": tags}});
        CompanyFacts::parse(body.to_string().as_bytes()).unwrap()
    }

    fn one(tag: &str, unit: &str, found: &[Row]) -> CompanyFacts {
        company(json!({tag: {"units": {unit: rows(found)}}}))
    }

    const CASH: &str = "NetCashProvidedByUsedInOperatingActivities";

    /// A cash flow statement: only year-to-date figures, a June year end.
    const YEAR_TO_DATE: [Row; 8] = [
        ("2022-07-01", "2022-09-30", 10.0, "2022-11-01"),
        ("2022-07-01", "2022-12-31", 25.0, "2023-02-01"),
        ("2022-07-01", "2023-03-31", 45.0, "2023-05-01"),
        ("2022-07-01", "2023-06-30", 70.0, "2023-08-20"),
        ("2022-07-01", "2022-09-30", 10.0, "2023-11-01"),
        ("2023-07-01", "2023-09-30", 14.0, "2023-11-01"),
        ("2022-07-01", "2022-12-31", 25.0, "2024-02-01"),
        ("2023-07-01", "2023-12-31", 33.0, "2024-02-01"),
    ];

    #[test]
    fn year_to_date_figures_become_quarters_and_a_trailing_year() {
        let facts = one(CASH, "USD", &YEAR_TO_DATE);
        let trailing = |date: &str| facts.trailing_year(Concept::OperatingCashFlow, day(date));
        // At the year end the filed year is used.
        let year = trailing("2023-08-20").unwrap();
        assert_eq!((year.value, year.method), (70.0, Method::Reported));
        // 70 + 14 - 10, then 70 + 33 - 25.
        let first = trailing("2023-11-01").unwrap();
        assert_eq!((first.value, first.method), (74.0, Method::RolledForward));
        let second = trailing("2024-02-01").unwrap();
        assert_eq!(second.value, 78.0);
        assert_eq!(second.start, day("2023-01-01"));
        assert_eq!(second.end, day("2023-12-31"));
        assert_eq!(second.filed, day("2024-02-01"));

        let quarters = facts
            .quarters(Concept::OperatingCashFlow, 6, day("2024-02-01"))
            .unwrap();
        let values: Vec<f64> = quarters.iter().map(|quarter| quarter.value).collect();
        assert_eq!(values, [19.0, 14.0, 25.0, 20.0, 15.0, 10.0]);
        assert_eq!(quarters[2].method, Method::Difference);
        assert_eq!(quarters[2].start, day("2023-04-01"));
        assert_eq!(values[..4].iter().sum::<f64>(), second.value);
    }

    #[test]
    fn nothing_is_known_before_it_is_filed() {
        let facts = one(CASH, "USD", &YEAR_TO_DATE);
        let trailing = |date| facts.trailing_year(Concept::OperatingCashFlow, day(date));
        assert_eq!(trailing("2022-10-31"), Err(Gap::NotReported));
        // The year ended on June 30, but was filed on August 20.
        assert_eq!(trailing("2023-08-19"), Err(Gap::Incomplete));
        assert!(trailing("2023-08-20").is_ok());
        // No answer rests on a later filing.
        let mut date = day("2022-10-01");
        while date < day("2024-03-01") {
            if let Ok(found) = facts.trailing_year(Concept::OperatingCashFlow, date) {
                assert!(found.filed <= date);
            }
            date += Duration::days(1);
        }
    }

    #[test]
    fn a_restatement_counts_from_its_filing_and_the_original_is_kept() {
        let mut found = YEAR_TO_DATE[..4].to_vec();
        found.push(("2022-07-01", "2023-06-30", 60.0, "2023-10-01"));
        let facts = one(CASH, "USD", &found);
        let trailing = |date| facts.trailing_year(Concept::OperatingCashFlow, day(date));
        assert_eq!(trailing("2023-09-30").unwrap().value, 70.0);
        assert_eq!(trailing("2023-10-01").unwrap().value, 60.0);
        let history = |date| -> Vec<f64> {
            let (start, end) = (Some(day("2022-07-01")), day("2023-06-30"));
            facts
                .history(Concept::OperatingCashFlow, start, end, day(date))
                .iter()
                .map(|fact| fact.value)
                .collect()
        };
        assert_eq!(history("2023-09-30"), [70.0]);
        assert_eq!(history("2023-10-01"), [70.0, 60.0]);
        // The nine months weren't restated, so there is no fourth quarter.
        let quarters = |date| facts.quarters(Concept::OperatingCashFlow, 1, day(date));
        assert_eq!(quarters("2023-09-30").unwrap()[0].value, 25.0);
        assert_eq!(quarters("2023-10-01"), Err(Gap::MixedBasis));
    }

    #[test]
    fn four_quarters_do_not_hide_a_change_of_rules() {
        // The new quarter comes with last year's restated from 10 to 8, but
        // the full year is still on the old rules.
        let quarters = |restated: f64| {
            one(
                "Revenues",
                "USD",
                &[
                    ("2022-01-01", "2022-03-31", 10.0, "2022-05-01"),
                    ("2022-04-01", "2022-06-30", 11.0, "2022-08-01"),
                    ("2022-07-01", "2022-09-30", 12.0, "2022-11-01"),
                    ("2022-10-01", "2022-12-31", 13.0, "2023-02-01"),
                    ("2022-01-01", "2022-12-31", 46.0, "2023-02-01"),
                    ("2022-01-01", "2022-03-31", restated, "2023-05-01"),
                    ("2023-01-01", "2023-03-31", 9.0, "2023-05-01"),
                ],
            )
            .trailing_year(Concept::Revenue, day("2023-05-01"))
        };
        assert_eq!(quarters(10.0).unwrap().value, 45.0);
        assert_eq!(quarters(8.0), Err(Gap::MixedBasis));
    }

    #[test]
    fn four_quarters_do_when_no_full_year_was_filed() {
        let found = one(
            "Revenues",
            "USD",
            &[
                ("2022-04-01", "2022-06-30", 11.0, "2022-08-01"),
                ("2022-07-01", "2022-09-30", 12.0, "2022-11-01"),
                ("2022-10-01", "2022-12-31", 13.0, "2023-02-01"),
                ("2023-01-01", "2023-03-31", 9.0, "2023-05-01"),
            ],
        );
        let trailing = |date| found.trailing_year(Concept::Revenue, day(date));
        let year = trailing("2023-05-01").unwrap();
        assert_eq!((year.value, year.method), (45.0, Method::FourQuarters));
        assert_eq!(trailing("2023-02-01"), Err(Gap::Incomplete));

        // Last year's first quarter was restated with the newest one, so the
        // three between them are on the old rules.
        let found = one(
            "Revenues",
            "USD",
            &[
                ("2022-01-01", "2022-03-31", 10.0, "2022-05-01"),
                ("2022-04-01", "2022-06-30", 11.0, "2022-08-01"),
                ("2022-07-01", "2022-09-30", 12.0, "2022-11-01"),
                ("2022-10-01", "2022-12-31", 13.0, "2023-02-01"),
                ("2022-01-01", "2022-03-31", 8.0, "2023-05-01"),
                ("2023-01-01", "2023-03-31", 9.0, "2023-05-01"),
            ],
        );
        assert_eq!(
            found.trailing_year(Concept::Revenue, day("2023-05-01")),
            Err(Gap::MixedBasis)
        );
    }

    #[test]
    fn rows_that_are_not_accounts_do_no_harm() {
        let row = |start: &str, end: &str, value: f64, form: &str, filed: &str| {
            json!({"start": start, "end": end, "val": value, "form": form,
                "filed": filed, "accn": filed})
        };
        let facts = company(json!({
            "NetIncomeLoss": {"units": {"USD": [
                row("2023-01-01", "2023-12-31", 96_995e6, "10-K", "2024-02-01"),
                // A proxy statement in millions.
                row("2023-01-01", "2023-12-31", 96_995.0, "DEF 14A", "2024-03-01"),
                // A period that isn't over yet.
                row("2024-01-01", "2024-12-31", 1.0, "10-K", "2024-02-01"),
            ]}},
            // Buybacks up to the day the report was written.
            "StockRepurchasedDuringPeriodValue": {"units": {"USD": [
                row("2023-10-01", "2024-01-26", 5.0, "10-K", "2024-02-01"),
            ]}},
        }));
        let year = facts
            .trailing_year(Concept::NetIncome, day("2024-06-01"))
            .unwrap();
        assert_eq!((year.value, year.end), (96_995e6, day("2023-12-31")));
    }

    #[test]
    fn a_fiscal_year_is_counted_once() {
        let row = |start: &str, end: &str, value: f64, form: &str, filed: &str| {
            json!({"start": start, "end": end, "val": value, "form": form,
                "filed": filed, "accn": filed})
        };
        let facts = company(json!({"Revenues": {"units": {"USD": [
            row("2021-01-01", "2021-12-31", 90.0, "10-K", "2022-02-01"),
            row("2022-01-01", "2022-12-31", 100.0, "10-K", "2023-02-01"),
            row("2022-01-02", "2022-12-31", 101.0, "10-K", "2024-02-01"),
            row("2022-07-01", "2023-06-30", 105.0, "10-K", "2024-02-01"),
            row("2023-01-01", "2023-12-31", 110.0, "10-K", "2024-02-01"),
        ]}}}));
        let values = |date| -> Vec<f64> {
            let years = facts.years(Concept::Revenue, day(date)).unwrap();
            years.iter().map(|fact| fact.value).collect()
        };
        assert_eq!(values("2024-02-01"), [90.0, 101.0, 110.0]);
        assert_eq!(values("2023-02-01"), [90.0, 100.0]);
    }

    #[test]
    fn years_of_52_and_53_weeks_and_uneven_quarters_work() {
        // Costco's shape: 12, 12, 12 and 16 or 17 weeks. The first year here
        // has 53 weeks, the second 52.
        let facts = one(
            "Revenues",
            "USD",
            &[
                ("2022-08-29", "2022-11-20", 10.0, "2022-12-20"),
                ("2022-08-29", "2023-05-07", 32.0, "2023-06-01"),
                ("2023-02-13", "2023-05-07", 11.0, "2023-06-01"),
                ("2022-08-29", "2023-09-03", 50.0, "2023-10-10"),
                ("2023-09-04", "2023-11-26", 12.0, "2023-12-20"),
            ],
        );
        let year = facts
            .trailing_year(Concept::Revenue, day("2023-10-10"))
            .unwrap();
        assert_eq!(year.days(), 371);
        let last = facts
            .quarters(Concept::Revenue, 1, day("2023-10-10"))
            .unwrap();
        assert_eq!((last[0].value, last[0].days()), (18.0, 119));
        let trailing = facts
            .trailing_year(Concept::Revenue, day("2023-12-20"))
            .unwrap();
        assert_eq!((trailing.value, trailing.days()), (52.0, 371));
    }

    #[test]
    fn another_tag_fills_in_only_if_the_two_agree() {
        let old = rows(&[
            ("2022-01-01", "2022-03-31", 10.0, "2022-05-01"),
            ("2022-01-01", "2022-12-31", 45.0, "2023-02-01"),
        ]);
        let with = |before: f64| {
            company(json!({
                "SalesRevenueNet": {"units": {"USD": old.clone()}},
                "RevenueFromContractWithCustomerExcludingAssessedTax": {"units": {"USD": rows(&[
                    ("2022-01-01", "2022-03-31", before, "2023-05-01"),
                    ("2023-01-01", "2023-03-31", 12.0, "2023-05-01"),
                ])}},
            }))
            .trailing_year(Concept::Revenue, day("2023-05-01"))
        };
        assert_eq!(with(10.0).unwrap().value, 47.0);
        assert_eq!(with(9.0), Err(Gap::Incomplete));
    }

    #[test]
    fn currencies_are_kept_apart() {
        let year = |value| rows(&[("2023-01-01", "2023-12-31", value, "2024-04-01")]);
        let facts = company(json!({
            "Revenues": {"units": {"TWD": year(2000.0), "USD": year(65.0)}},
            "OperatingIncomeLoss": {"units": {"TWD": year(900.0)}},
            "Assets": {"units": {"TWD": year(9000.0)}},
            "NetIncomeLoss": {"units": {"USD": year(27.0)}},
        }));
        let trailing = |concept| facts.trailing_year(concept, day("2024-04-01"));
        let revenue = trailing(Concept::Revenue).unwrap();
        assert_eq!((revenue.value, revenue.unit.as_str()), (2000.0, "TWD"));
        let gap = trailing(Concept::NetIncome).unwrap_err();
        assert_eq!(gap.to_string(), "reported in USD, the accounts are in TWD");
    }

    #[test]
    fn missing_figures_are_never_zero() {
        let body = json!({"cik": "0000000001", "facts": {"us-gaap": {
            "Revenues": {"units": {"USD": [
                {"start": "2023-01-01", "end": "2023-12-31", "val": null,
                 "filed": "2024-02-01", "accn": "a", "form": "10-K"},
                {"start": "2022-01-01", "end": "2022-12-31", "val": 5.0,
                 "filed": "2023-02-01", "accn": "b", "form": "10-K"},
            ]}},
            "NetIncomeLoss": {"units": {"USD": [
                {"start": "2023-01-01", "end": "2023-12-31", "val": 1.0,
                 "filed": "2024-02-01", "accn": "a", "form": "10-K"},
            ]}},
            "WeightedAverageNumberOfDilutedSharesOutstanding": {"units": {"shares": [
                {"start": "2023-01-01", "end": "2023-12-31", "val": 7.0,
                 "filed": "2024-02-01", "accn": "a", "form": "10-K"},
            ]}},
        }}});
        let facts = CompanyFacts::parse(body.to_string().as_bytes()).unwrap();
        let today = day("2024-06-01");
        assert_eq!(facts.cik, 1);
        assert_eq!(
            facts.trailing_year(Concept::Revenue, today),
            Err(Gap::Stale {
                last: day("2022-12-31")
            })
        );
        assert_eq!(
            facts.trailing_year(Concept::StockCompensation, today),
            Err(Gap::NotReported)
        );
        assert_eq!(
            facts.trailing_year(Concept::DilutedShares, today),
            Err(Gap::NotAdditive)
        );
        assert_eq!(
            facts.latest(Concept::DilutedShares, today).unwrap().value,
            7.0
        );
        assert!(CompanyFacts::parse(b"<html></html>").is_err());
        assert!(CompanyFacts::parse(b"{}").is_err());
    }

    /// Rows of Apple's real company facts; see the file's note.
    fn apple() -> CompanyFacts {
        CompanyFacts::parse(include_bytes!(
            "../tests/fixtures/aapl_companyfacts_trimmed.json"
        ))
        .unwrap()
    }

    #[test]
    fn apple_2008_was_restated_in_january_2010() {
        let facts = apple();
        let year = |date| {
            facts
                .years(Concept::NetIncome, day(date))
                .unwrap()
                .into_iter()
                .find(|fact| fact.end == day("2008-09-27"))
                .map(|fact| (fact.value / 1e6, fact.form.clone()))
        };
        // Apple first deferred iPhone sales, then filed the years again.
        assert_eq!(year("2010-01-24"), Some((4834.0, "10-K".to_string())));
        assert_eq!(year("2010-01-25"), Some((6119.0, "10-K/A".to_string())));
        let trailing = |date| facts.trailing_year(Concept::NetIncome, day(date));
        assert_eq!(trailing("2009-10-27").unwrap().value / 1e6, 5704.0);
        // 8,235 + 3,378 - 2,255, all on the new basis.
        assert_eq!(trailing("2010-01-25").unwrap().value / 1e6, 9358.0);
        // The nine months of 2009 were only filed again in July:
        // 8,235 + 9,705 - 5,703.
        let july = trailing("2010-07-21").unwrap();
        assert_eq!(july.value / 1e6, 12_237.0);
    }

    #[test]
    fn apple_changed_its_revenue_tag_without_a_gap() {
        let facts = apple();
        let trailing = |date| facts.trailing_year(Concept::Revenue, day(date)).unwrap();
        // 229,234 + 88,293 - 78,351, across the end of a 53-week year.
        assert_eq!(trailing("2018-02-02").value / 1e6, 239_176.0);
        assert_eq!(trailing("2018-11-05").value / 1e6, 265_595.0);
        // 265,595 + 84,310 - 88,293, under the new tag.
        assert_eq!(trailing("2019-01-30").value / 1e6, 261_612.0);
    }

    #[test]
    fn apple_cash_flow_rolls_forward_and_its_fourth_quarter_is_worked_out() {
        let facts = apple();
        let concept = Concept::OperatingCashFlow;
        // 111,482 + 116,996 - 81,754.
        let trailing = facts.trailing_year(concept, day("2026-07-31")).unwrap();
        assert_eq!(trailing.value / 1e6, 146_724.0);
        let year = facts.trailing_year(concept, day("2026-11-03")).unwrap();
        assert_eq!(year.value / 1e6, 145_097.0);
        // 145,097 - 116,996.
        let quarter = &facts.quarters(concept, 1, day("2026-11-03")).unwrap()[0];
        assert_eq!(quarter.value / 1e6, 28_101.0);
        assert_eq!(quarter.start, day("2026-06-28"));
    }
}
