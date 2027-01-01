//! What a company is worth under stated assumptions, and which assumptions
//! today's price needs. Pure sums: no network, no opinion of a model.
//!
//! A discounted cash flow (DCF) here has a stretch of steady growth, a fade,
//! and a last stage that goes on forever. In every year of growth
//! growth = return on capital x share of profit reinvested, so growth is
//! never free. (Shrinking frees no capital: then nothing is reinvested, and a
//! fade from shrinking to growing reinvests a little early.) The answer is
//! always a [`Cases`]: bear, base and bull, in that order, with a grid around
//! them. Companies the method doesn't fit get a [`Decline`].
//!
//! Checked against Aswath Damodaran's valuation of Disney (November 2013) in
//! <https://pages.stern.nyu.edu/~adamodar/pdfiles/execcf16/session12.pdf>;
//! see the tests.

use std::fmt;

/// No company can outgrow the economy forever. A round cap we chose: the US
/// budget office expects real growth of 1.8% a year from 2027 to 2036
/// (<https://www.cbo.gov/publication/61882>), and about 2% inflation comes on
/// top. Too high for a country with lower inflation.
pub(crate) const LONG_RUN_GROWTH: f64 = 0.04;
/// How far growth forever must stay below the cost of capital. Closer than
/// this the last stage is nearly all of the value and any error explodes.
const LEAST_GAP: f64 = 0.01;
/// The bear and bull case must be at least this part of the base away from it.
const LEAST_SPREAD: f64 = 0.02;
/// Where the growth and the margin that a price needs are looked for.
const GROWTH_RANGE: (f64, f64) = (-0.15, 0.60);
const MARGIN_RANGE: (f64, f64) = (0.001, 0.90);
const SEARCH_STEPS: usize = 300;

/// Why there is no value.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Decline {
    Fund,
    LeveragedFund,
    Bank,
    Insurer,
    RealEstateTrust,
    MissingCashFlow,
    NegativeCashFlow,
    MissingRevenue,
    CurrencyMismatch {
        accounts: String,
        price: String,
    },
    UnknownCurrency,
    /// What it owes is worth more than its operations.
    NothingForShareholders,
    /// Bear, base and bull don't come out clearly apart and in that order.
    CasesOutOfOrder,
    /// An assumption that makes no sense.
    Assumption(&'static str),
    /// No growth or margin in the range gives the price; what it does give.
    NoSolution {
        lowest: f64,
        highest: f64,
    },
    /// More than one does, so neither can be called "the" implied one.
    SeveralSolutions,
}

impl fmt::Display for Decline {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Self::Fund => "a fund has no cash flow of its own: look at what it holds",
            Self::LeveragedFund => {
                "a leveraged or inverse fund resets daily, so its value depends on the path and not on cash flows"
            }
            Self::Bank => {
                "a bank's debt is its raw material, so its free cash flow means little: use return on equity against price / book"
            }
            Self::Insurer => {
                "an insurer invests its customers' money, so its free cash flow means little: use return on equity against price / book"
            }
            Self::RealEstateTrust => {
                "depreciation distorts a property trust's profit: use funds from operations"
            }
            Self::MissingCashFlow => "its free cash flow is not known",
            Self::NegativeCashFlow => {
                "its free cash flow or operating profit is negative: a value would rest on a turnaround nobody has seen"
            }
            Self::MissingRevenue => "its revenue is not known or is zero",
            Self::CurrencyMismatch { accounts, price } => {
                return write!(
                    out,
                    "its accounts are in {accounts} and its price is in {price}"
                );
            }
            Self::UnknownCurrency => "the currency of its accounts or price is not known",
            Self::NothingForShareholders => {
                "what it owes is worth more than its operations under these assumptions"
            }
            Self::CasesOutOfOrder => {
                "the bear, base and bull cases don't come out clearly apart and in order"
            }
            Self::Assumption(what) => what,
            Self::NoSolution { lowest, highest } => {
                return write!(
                    out,
                    "nothing reasonable gives this price: the values go from {lowest:.2} to {highest:.2}"
                );
            }
            Self::SeveralSolutions => "more than one answer gives this price",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Company,
    Bank,
    Insurer,
    RealEstateTrust,
    Fund,
    LeveragedFund,
}

impl Kind {
    /// From Yahoo's `instrumentType`, the SEC's industry code and the name.
    /// The code can be missing, so an unknown bank may pass as a company; the
    /// report also looks for deposits and premiums in its accounts.
    pub(crate) fn new(instrument: &str, industry: Option<u32>, name: &str) -> Self {
        if matches!(instrument, "ETF" | "MUTUALFUND" | "CLOSEDENDFUND") {
            let name = name.to_ascii_lowercase();
            let words: Vec<&str> = name
                .split(|letter: char| !letter.is_ascii_alphanumeric() && letter != '.')
                .collect();
            // "2x" and "1.5x", but not "ex".
            let multiple = |word: &&str| {
                word.strip_suffix('x')
                    .is_some_and(|number| number.parse::<f64>().is_ok())
            };
            let resets = ["ultrapro", "ultrashort", "inverse", "leveraged"];
            let proshares = words.first() == Some(&"proshares");
            // "Short" alone is also what funds of short-term bonds are called.
            // So is "ultra short"; only ProShares means twice the move by it.
            let named = proshares && (words.contains(&"short") || words.contains(&"ultra"));
            return if words.iter().any(multiple)
                || words.iter().any(|word| resets.contains(word))
                || named
            {
                Self::LeveragedFund
            } else {
                Self::Fund
            };
        }
        match industry {
            // Banks, lenders and brokers.
            Some(6000..=6299) => Self::Bank,
            Some(6300..=6411) => Self::Insurer,
            Some(6798) => Self::RealEstateTrust,
            _ => Self::Company,
        }
    }
}

/// Whether operating profit already has stock pay taken off.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum StockPay {
    /// As GAAP and IFRS do. It must not be added back.
    Expensed,
    /// The margin is an "adjusted" one: a year's stock pay to take off.
    // No source of adjusted margins yet.
    #[cfg_attr(not(test), allow(dead_code))]
    LeftOut(f64),
}

/// The company today, in one currency and in the same unit throughout.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Company {
    pub(crate) kind: Kind,
    /// Of the last twelve months, like everything over a period.
    pub(crate) revenue: Option<f64>,
    pub(crate) operating_margin: Option<f64>,
    pub(crate) free_cash_flow: Option<f64>,
    pub(crate) tax_rate: f64,
    pub(crate) stock_pay: StockPay,
    /// Debt and minorities, less cash and other holdings. Employees' options
    /// belong here only if `shares` is the basic count.
    pub(crate) net_claims: f64,
    /// Diluted, with no options in `net_claims`; or basic, with them. Never
    /// both, which would count them twice. Shares to be issued later are paid
    /// for by the stock pay.
    pub(crate) shares: f64,
    pub(crate) accounts_currency: Option<String>,
    pub(crate) price_currency: Option<String>,
}

impl Company {
    /// Whether a DCF says anything about this company.
    pub(crate) fn suits_dcf(&self) -> Result<(), Decline> {
        self.suits_implied_margin()?;
        match (self.free_cash_flow, self.operating_margin) {
            (Some(cash), Some(margin)) if cash > 0.0 && margin > 0.0 => Ok(()),
            (Some(_), Some(_)) => Err(Decline::NegativeCashFlow),
            _ => Err(Decline::MissingCashFlow),
        }
    }

    /// The margin a price needs only takes sales, so it also works for a
    /// company that makes a loss.
    pub(crate) fn suits_implied_margin(&self) -> Result<(), Decline> {
        match self.kind {
            Kind::Company => {}
            Kind::Bank => return Err(Decline::Bank),
            Kind::Insurer => return Err(Decline::Insurer),
            Kind::RealEstateTrust => return Err(Decline::RealEstateTrust),
            Kind::Fund => return Err(Decline::Fund),
            Kind::LeveragedFund => return Err(Decline::LeveragedFund),
        }
        let currencies = self
            .accounts_currency
            .as_ref()
            .zip(self.price_currency.as_ref());
        let (accounts, price) = currencies.ok_or(Decline::UnknownCurrency)?;
        if accounts != price {
            return Err(Decline::CurrencyMismatch {
                accounts: accounts.clone(),
                price: price.clone(),
            });
        }
        if !self.revenue.is_some_and(|revenue| revenue > 0.0) {
            return Err(Decline::MissingRevenue);
        }
        Ok(())
    }
}

/// What has to be believed. Rates are yearly: 0.08 is 8%.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Assumptions {
    /// For `steady_years`; then it fades to `last_growth` in `fade_years`.
    pub(crate) growth: f64,
    pub(crate) steady_years: usize,
    pub(crate) fade_years: usize,
    /// Return on the capital put in, now and in the end.
    pub(crate) return_on_capital: f64,
    pub(crate) last_return_on_capital: f64,
    /// Cost of capital (WACC), now and in the end.
    pub(crate) cost_of_capital: f64,
    pub(crate) last_cost_of_capital: f64,
    pub(crate) last_growth: f64,
}

impl Assumptions {
    fn check(&self) -> Result<(), Decline> {
        let all = [
            self.growth,
            self.return_on_capital,
            self.last_return_on_capital,
            self.cost_of_capital,
            self.last_cost_of_capital,
            self.last_growth,
        ];
        let wrong = if all.iter().any(|value| !value.is_finite()) {
            "an assumption is not a number"
        } else if self.steady_years + self.fade_years == 0 {
            "there must be at least one year before the last stage"
        } else if self.growth <= -1.0 {
            "sales can't shrink by more than all of them"
        } else if self.cost_of_capital <= 0.0 || self.last_cost_of_capital <= 0.0 {
            "the cost of capital must be above zero"
        } else if self.return_on_capital <= 0.0 || self.last_return_on_capital <= 0.0 {
            "the return on capital must be above zero"
        } else if self.last_growth <= -1.0 {
            "a company can't shrink by more than all of it"
        } else if self.last_growth > self.last_cost_of_capital - LEAST_GAP {
            "growth forever must be at least a point below the cost of capital"
        } else if self.last_growth > LONG_RUN_GROWTH {
            "growth forever can't be above the economy's"
        } else if self.last_growth >= self.last_return_on_capital {
            "growth forever would take more than all of the profit"
        } else {
            return Ok(());
        };
        Err(Decline::Assumption(wrong))
    }

    /// The share of profit that growth takes. A shrinking company is not
    /// given its capital back.
    fn reinvested(growth: f64, return_on_capital: f64) -> f64 {
        (growth / return_on_capital).max(0.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Year {
    pub(crate) growth: f64,
    /// Operating profit after tax and stock pay.
    pub(crate) profit: f64,
    pub(crate) reinvested: f64,
    pub(crate) cash_flow: f64,
    pub(crate) cost_of_capital: f64,
    /// What one unit in this year is worth today.
    pub(crate) discount: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Worth {
    pub(crate) years: Vec<Year>,
    /// The last stage, as worth in the last year and today.
    pub(crate) last_stage: f64,
    pub(crate) last_stage_today: f64,
    /// Of the operations, for lenders and shareholders together.
    pub(crate) operations: f64,
    pub(crate) equity: f64,
    /// Below zero when the debts are worth more than the operations.
    pub(crate) per_share: f64,
}

impl Worth {
    /// How much of the value comes after the forecast years: over 1 when the
    /// years before it cost money.
    pub(crate) fn last_stage_share(&self) -> f64 {
        self.last_stage_today / self.operations
    }
}

/// One set of assumptions, so one number: only for the sums in here.
fn worth(company: &Company, assumed: &Assumptions) -> Result<Worth, Decline> {
    company.suits_dcf()?;
    let margin = company.operating_margin.ok_or(Decline::MissingCashFlow)?;
    worth_at(company, assumed, margin)
}

fn worth_at(company: &Company, assumed: &Assumptions, margin: f64) -> Result<Worth, Decline> {
    assumed.check()?;
    if !(company.shares > 0.0 && company.shares.is_finite()) {
        return Err(Decline::Assumption("the number of shares is not known"));
    }
    if !(0.0..1.0).contains(&company.tax_rate) || !company.net_claims.is_finite() {
        return Err(Decline::Assumption("the tax rate or the debt is not known"));
    }
    let revenue = company.revenue.ok_or(Decline::MissingRevenue)?;
    if !revenue.is_finite() || !margin.is_finite() || margin > 1.0 {
        return Err(Decline::Assumption(
            "the sales or the operating margin make no sense",
        ));
    }
    let stock_pay = match company.stock_pay {
        StockPay::Expensed => 0.0,
        StockPay::LeftOut(amount) if amount.is_finite() && amount >= 0.0 => amount,
        StockPay::LeftOut(_) => {
            return Err(Decline::Assumption("the stock pay is not known"));
        }
    };
    let mut profit = (revenue * margin - stock_pay) * (1.0 - company.tax_rate);
    if !(profit.is_finite() && profit > 0.0) {
        return Err(Decline::NegativeCashFlow);
    }

    let first = Assumptions::reinvested(assumed.growth, assumed.return_on_capital);
    let last = Assumptions::reinvested(assumed.last_growth, assumed.last_return_on_capital);
    let mut discount = 1.0;
    let mut years = Vec::new();
    for year in 1..=assumed.steady_years + assumed.fade_years {
        let faded = match year.checked_sub(assumed.steady_years) {
            Some(into) if into > 0 => into as f64 / assumed.fade_years as f64,
            _ => 0.0,
        };
        let between = |from: f64, to: f64| from + (to - from) * faded;
        let growth = between(assumed.growth, assumed.last_growth);
        let cost_of_capital = between(assumed.cost_of_capital, assumed.last_cost_of_capital);
        // Growth and reinvestment fade in a straight line; the return on
        // capital is one over the other. Each year's growth comes with that
        // year's reinvestment, as in the published example, though the money
        // is really spent before the growth.
        let reinvested = between(first, last);
        profit *= 1.0 + growth;
        discount /= 1.0 + cost_of_capital;
        years.push(Year {
            growth,
            profit,
            reinvested,
            cash_flow: profit * (1.0 - reinvested),
            cost_of_capital,
            discount,
        });
    }
    let last_stage = profit * (1.0 + assumed.last_growth) * (1.0 - last)
        / (assumed.last_cost_of_capital - assumed.last_growth);
    let last_stage_today = last_stage * discount;
    let forecast: f64 = years
        .iter()
        .map(|year| year.cash_flow * year.discount)
        .sum();
    let operations = forecast + last_stage_today;
    let equity = operations - company.net_claims;
    if !(equity / company.shares).is_finite() {
        return Err(Decline::Assumption("the sums get too large"));
    }
    Ok(Worth {
        years,
        last_stage,
        last_stage_today,
        operations,
        equity,
        per_share: equity / company.shares,
    })
}

/// The growth in the steady years that the price needs, with everything else
/// as assumed.
pub(crate) fn implied_growth(
    company: &Company,
    assumed: &Assumptions,
    price: f64,
) -> Result<f64, Decline> {
    solve(GROWTH_RANGE, price, |growth| {
        let assumed = Assumptions { growth, ..*assumed };
        Ok(worth(company, &assumed)?.per_share)
    })
}

/// The operating margin that the price needs from the first year on, with
/// everything else as assumed. It is before stock pay if that was left out.
pub(crate) fn implied_margin(
    company: &Company,
    assumed: &Assumptions,
    price: f64,
) -> Result<f64, Decline> {
    company.suits_implied_margin()?;
    let (mut low, high) = MARGIN_RANGE;
    if let (StockPay::LeftOut(amount), Some(revenue)) = (company.stock_pay, company.revenue)
        && amount > 0.0
    {
        low += amount / revenue;
    }
    if low >= high {
        return Err(Decline::Assumption("stock pay is as large as the sales"));
    }
    solve((low, high), price, |margin| {
        Ok(worth_at(company, assumed, margin)?.per_share)
    })
}

/// Looks over the whole range first, because the value does not always rise
/// with growth: below the cost of capital growth destroys it.
fn solve(
    (from, to): (f64, f64),
    price: f64,
    value: impl Fn(f64) -> Result<f64, Decline>,
) -> Result<f64, Decline> {
    if !(price > 0.0 && price.is_finite()) {
        return Err(Decline::Assumption("the price is not known"));
    }
    let at = |step: usize| from + (to - from) * step as f64 / SEARCH_STEPS as f64;
    let mut values = Vec::with_capacity(SEARCH_STEPS + 1);
    for step in 0..=SEARCH_STEPS {
        values.push(value(at(step))?);
    }
    let above = |found: f64| found >= price;
    let mut crossings =
        (0..SEARCH_STEPS).filter(|step| above(values[*step]) != above(values[step + 1]));
    let Some(step) = crossings.next() else {
        return Err(Decline::NoSolution {
            lowest: values.iter().copied().fold(f64::INFINITY, f64::min),
            highest: values.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        });
    };
    if crossings.next().is_some() {
        return Err(Decline::SeveralSolutions);
    }
    let (mut low, mut high) = (at(step), at(step + 1));
    let start = above(values[step]);
    for _ in 0..80 {
        let middle = (low + high) / 2.0;
        if above(value(middle)?) == start {
            low = middle;
        } else {
            high = middle;
        }
    }
    Ok((low + high) / 2.0)
}

/// How far the bear and bull cases are from the base, as plain differences:
/// 0.02 is two points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Spread {
    pub(crate) growth: f64,
    pub(crate) margin: f64,
    pub(crate) cost_of_capital: f64,
}

/// A row for each growth rate and a column for each cost of capital.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Grid {
    pub(crate) growth: Vec<f64>,
    pub(crate) cost_of_capital: Vec<f64>,
    /// Per share. A cell without a value has the reason.
    pub(crate) values: Vec<Vec<Result<f64, Decline>>>,
}

/// Always bear < base < bull, a clear distance apart, and base above zero.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Cases {
    /// Can be below zero: then the debts are worth more than the operations.
    pub(crate) bear: Worth,
    pub(crate) base: Worth,
    pub(crate) bull: Worth,
    pub(crate) grid: Grid,
}

impl Cases {
    pub(crate) fn new(
        company: &Company,
        base: &Assumptions,
        spread: &Spread,
    ) -> Result<Self, Decline> {
        let sizes = [spread.growth, spread.margin, spread.cost_of_capital];
        if !sizes.iter().all(|size| *size >= 0.0) || sizes.iter().sum::<f64>() <= 0.0 {
            return Err(Decline::Assumption("the cases must differ from the base"));
        }
        let shifted = |growth: f64, cost: f64| Assumptions {
            growth: base.growth + growth,
            cost_of_capital: base.cost_of_capital + cost,
            last_cost_of_capital: base.last_cost_of_capital + cost,
            ..*base
        };
        let margin = company.operating_margin.unwrap_or_default();
        let case = |side: f64| {
            let assumed = shifted(side * spread.growth, -side * spread.cost_of_capital);
            worth_at(company, &assumed, margin + side * spread.margin)
        };
        let steps = [-1.0, -0.5, 0.0, 0.5, 1.0];
        let grid = Grid {
            growth: steps.map(|step| base.growth + step * spread.growth).into(),
            cost_of_capital: steps
                .map(|step| base.cost_of_capital + step * spread.cost_of_capital)
                .into(),
            values: steps
                .iter()
                .map(|growth| {
                    steps
                        .iter()
                        .map(|cost| {
                            let assumed =
                                shifted(growth * spread.growth, cost * spread.cost_of_capital);
                            worth(company, &assumed).map(|worth| worth.per_share)
                        })
                        .collect()
                })
                .collect(),
        };
        let middle = worth(company, base)?;
        let (bear, bull) = (case(-1.0)?, case(1.0)?);
        if middle.per_share <= 0.0 {
            return Err(Decline::NothingForShareholders);
        }
        let least = middle.per_share * LEAST_SPREAD;
        if middle.per_share - bear.per_share < least || bull.per_share - middle.per_share < least {
            return Err(Decline::CasesOutOfOrder);
        }
        Ok(Self {
            bear,
            base: middle,
            bull,
            grid,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(left: f64, right: f64, within: f64) {
        assert!((left - right).abs() <= within, "{left} is not {right}");
    }

    /// Disney in November 2013, in millions of dollars. Published: operating
    /// income 10,032, taxed at 31.02% (6,920 after tax), debt 15,961, minority
    /// interests 2,721, cash and other holdings 6,780, options 972. The share
    /// count is not printed: 1,800 is 112,603 / 62.56. Revenue isn't either
    /// and plays no part, so it is made up as four times operating income.
    fn disney() -> (Company, Assumptions) {
        let company = Company {
            kind: Kind::Company,
            revenue: Some(4.0 * 10_032.0),
            operating_margin: Some(0.25),
            free_cash_flow: Some(3_188.0),
            tax_rate: 0.3102,
            stock_pay: StockPay::Expensed,
            net_claims: 15_961.0 + 2_721.0 - 6_780.0 + 972.0,
            shares: 1_800.0,
            accounts_currency: Some("USD".to_string()),
            price_currency: Some("USD".to_string()),
        };
        let assumed = Assumptions {
            growth: 0.1261 * 0.5393,
            steady_years: 5,
            fade_years: 5,
            return_on_capital: 0.1261,
            last_return_on_capital: 0.10,
            cost_of_capital: 0.0781,
            last_cost_of_capital: 0.0729,
            last_growth: 0.025,
        };
        (company, assumed)
    }

    /// <https://pages.stern.nyu.edu/~adamodar/pdfiles/execcf16/session12.pdf>,
    /// the slides "Disney - November 2013" and the table two slides later.
    #[test]
    fn disney_comes_out_as_published() {
        let (company, assumed) = disney();
        let worth = worth(&company, &assumed).unwrap();
        let profits = [
            7_391.0, 7_893.0, 8_430.0, 9_003.0, 9_615.0, 10_187.0, 10_704.0, 11_156.0, 11_531.0,
            11_819.0,
        ];
        let cash_flows = [
            3_405.0, 3_637.0, 3_884.0, 4_148.0, 4_430.0, 5_283.0, 6_170.0, 7_076.0, 7_981.0,
            8_864.0,
        ];
        assert_eq!(worth.years.len(), 10);
        for (year, (profit, cash_flow)) in
            worth.years.iter().zip(profits.into_iter().zip(cash_flows))
        {
            close(year.profit, profit, 2.0);
            close(year.cash_flow, cash_flow, 2.0);
        }
        // Within 0.05%: the published inputs are rounded to four digits.
        close(worth.last_stage, 189_738.0, 95.0);
        close(worth.operations, 125_477.0, 63.0);
        close(worth.equity, 112_603.0, 63.0);
        close(worth.per_share, 62.56, 0.03);
        // The published present value of the last year, 94,966, has both its
        // cash flow and the last stage in it.
        let last = worth.years[9];
        close(
            worth.last_stage_today + last.cash_flow * last.discount,
            94_966.0,
            48.0,
        );
        assert!((0.70..0.75).contains(&worth.last_stage_share()));
    }

    #[test]
    fn growth_is_return_on_capital_times_reinvestment_in_every_year() {
        let (company, assumed) = disney();
        let worth = worth(&company, &assumed).unwrap();
        let returns: Vec<f64> = worth
            .years
            .iter()
            .map(|year| year.growth / year.reinvested)
            .collect();
        close(returns[0], 0.1261, 1e-12);
        close(returns[9], 0.10, 1e-12);
        assert!(returns.windows(2).all(|pair| pair[1] <= pair[0] + 1e-12));
    }

    #[test]
    fn a_company_that_earns_its_cost_of_capital_is_worth_the_same_at_any_growth() {
        let (mut company, mut assumed) = disney();
        company.net_claims = 0.0;
        assumed.return_on_capital = 0.08;
        assumed.last_return_on_capital = 0.08;
        assumed.cost_of_capital = 0.08;
        assumed.last_cost_of_capital = 0.08;
        // Next year's profit / cost of capital, whatever comes after.
        for growth in [0.0, 0.01, 0.025, 0.04] {
            assumed.growth = growth;
            assumed.last_growth = growth;
            let next = 10_032.0 * (1.0 - 0.3102) * (1.0 + growth);
            let found = worth(&company, &assumed).unwrap();
            close(found.operations, next / 0.08, 1e-6 * next);
        }
    }

    #[test]
    fn the_reverse_finds_what_the_forward_was_given() {
        let (company, assumed) = disney();
        for growth in [-0.05, 0.0, 0.03, 0.068, 0.15, 0.35] {
            let assumed = Assumptions { growth, ..assumed };
            let price = worth(&company, &assumed).unwrap().per_share;
            close(
                implied_growth(&company, &assumed, price).unwrap(),
                growth,
                1e-9,
            );
        }
        for margin in [0.05, 0.12, 0.4] {
            let company = Company {
                revenue: Some(45_000.0),
                operating_margin: Some(margin),
                stock_pay: StockPay::LeftOut(500.0),
                net_claims: -2_000.0,
                ..company.clone()
            };
            let price = worth(&company, &assumed).unwrap().per_share;
            close(
                implied_margin(&company, &assumed, price).unwrap(),
                margin,
                1e-9,
            );
        }
    }

    #[test]
    fn a_price_without_an_answer_is_an_error() {
        let (company, mut assumed) = disney();
        let found = implied_growth(&company, &assumed, 1e6);
        assert!(matches!(found, Err(Decline::NoSolution { highest, .. }) if highest < 1e6));
        assert!(matches!(
            implied_margin(&company, &assumed, 1e6),
            Err(Decline::NoSolution { .. })
        ));
        assert!(implied_growth(&company, &assumed, f64::NAN).is_err());
        // Far below the cost of capital both little and much growth is bad,
        // so a price just under the best has two answers.
        assumed.return_on_capital = 0.05;
        let best = (-15..60)
            .map(|percent| {
                let growth = f64::from(percent) / 100.0;
                let assumed = Assumptions { growth, ..assumed };
                worth(&company, &assumed).unwrap().per_share
            })
            .fold(f64::MIN, f64::max);
        assert_eq!(
            implied_growth(&company, &assumed, best * 0.99),
            Err(Decline::SeveralSolutions)
        );
    }

    #[test]
    fn stock_pay_and_more_shares_lower_the_value() {
        let (company, assumed) = disney();
        let value = |company: &Company| worth(company, &assumed).unwrap().per_share;
        let paid = Company {
            stock_pay: StockPay::LeftOut(1_000.0),
            ..company.clone()
        };
        let diluted = Company {
            shares: 1_980.0,
            ..company.clone()
        };
        assert!(value(&paid) < value(&company));
        close(value(&diluted) * 1.1, value(&company), 1e-9);
    }

    #[test]
    fn there_are_always_three_cases_and_a_grid() {
        let (company, assumed) = disney();
        let spread = Spread {
            growth: 0.03,
            margin: 0.025,
            cost_of_capital: 0.01,
        };
        let cases = Cases::new(&company, &assumed, &spread).unwrap();
        let (bear, bull) = (cases.bear.per_share, cases.bull.per_share);
        assert!(bear < cases.base.per_share && cases.base.per_share < bull);
        let middle = cases.grid.values[2][2].clone().unwrap();
        close(middle, cases.base.per_share, 1e-9);
        assert!(cases.grid.values[0][2].clone().unwrap() < middle);
        assert!(cases.grid.values[2][4].clone().unwrap() < middle);

        // Growth forever too near the cost of capital leaves a cell empty.
        let low = Assumptions {
            last_cost_of_capital: 0.0425,
            ..assumed
        };
        let cases = Cases::new(
            &company,
            &low,
            &Spread {
                cost_of_capital: 0.0,
                ..spread
            },
        );
        assert!(cases.is_ok());
        let cases = Cases::new(&company, &low, &spread);
        assert!(matches!(cases, Err(Decline::Assumption(_))));
        // Without a spread it would be a single number.
        let none = Spread {
            growth: 0.0,
            margin: 0.0,
            cost_of_capital: 0.0,
        };
        assert!(Cases::new(&company, &assumed, &none).is_err());
    }

    #[test]
    fn cases_come_in_order_or_not_at_all() {
        let (company, good) = disney();
        let cases = |assumed: &Assumptions, growth, margin| {
            let spread = Spread {
                growth,
                margin,
                cost_of_capital: 0.0,
            };
            Cases::new(&company, assumed, &spread)
        };
        // Below the cost of capital more growth is worth less.
        let mut poor = good;
        poor.return_on_capital = 0.05;
        assert_eq!(cases(&poor, 0.03, 0.0), Err(Decline::CasesOutOfOrder));
        // At the cost of capital it makes no difference.
        poor.return_on_capital = 0.0781;
        poor.last_return_on_capital = 0.0729;
        assert_eq!(cases(&poor, 0.03, 0.0), Err(Decline::CasesOutOfOrder));
        // Three times the same number.
        assert_eq!(cases(&good, 0.0, 1e-12), Err(Decline::CasesOutOfOrder));
        // Over the whole field what comes back is in order.
        let mut found = 0;
        for percent in 3..30 {
            for (growth, margin) in [(0.03, 0.0), (0.0, 0.2), (0.03, 0.2)] {
                let assumed = Assumptions {
                    return_on_capital: f64::from(percent) / 100.0,
                    ..good
                };
                if let Ok(cases) = cases(&assumed, growth, margin) {
                    found += 1;
                    assert!(cases.bear.per_share < cases.base.per_share);
                    assert!(cases.base.per_share < cases.bull.per_share);
                }
            }
        }
        assert!(found > 40, "{found}");
        let owing = Company {
            net_claims: 500_000.0,
            ..company.clone()
        };
        let spread = Spread {
            growth: 0.02,
            margin: 0.1,
            cost_of_capital: 0.01,
        };
        assert_eq!(
            Cases::new(&owing, &good, &spread),
            Err(Decline::NothingForShareholders)
        );
    }

    #[test]
    fn figures_that_are_not_numbers_never_become_a_value() {
        let (good, assumed) = disney();
        let bad = [f64::NAN, f64::INFINITY, f64::NEG_INFINITY];
        let refused = |change: &dyn Fn(&mut Company)| {
            let mut company = good.clone();
            change(&mut company);
            assert!(worth(&company, &assumed).is_err(), "{company:?}");
        };
        for number in bad {
            refused(&|company| company.stock_pay = StockPay::LeftOut(number));
            refused(&|company| company.revenue = Some(number));
            refused(&|company| company.operating_margin = Some(number));
            refused(&|company| company.net_claims = number);
            refused(&|company| company.shares = number);
            refused(&|company| company.tax_rate = number);
        }
        refused(&|company| company.stock_pay = StockPay::LeftOut(-9_000.0));
        refused(&|company| company.operating_margin = Some(1.2));
        refused(&|company| company.revenue = Some(f64::MAX));
    }

    #[test]
    fn assumptions_that_make_no_sense_are_refused() {
        let (company, good) = disney();
        let refused = |change: fn(&mut Assumptions)| {
            let mut assumed = good;
            change(&mut assumed);
            matches!(worth(&company, &assumed), Err(Decline::Assumption(_)))
        };
        assert!(refused(|assumed| assumed.last_growth = 0.045));
        assert!(refused(|assumed| {
            assumed.last_growth = 0.04;
            assumed.last_cost_of_capital = 0.0499;
        }));
        assert!(refused(|assumed| assumed.last_growth = -1.5));
        assert!(refused(|assumed| {
            assumed.last_growth = 0.03;
            assumed.last_cost_of_capital = 0.03;
        }));
        assert!(refused(|assumed| assumed.last_return_on_capital = 0.02));
        assert!(refused(|assumed| assumed.return_on_capital = 0.0));
        assert!(refused(|assumed| assumed.growth = f64::NAN));
    }

    #[test]
    fn unsuitable_companies_are_declined_with_a_reason() {
        let (good, assumed) = disney();
        let kind = Kind::new;
        let reason = |company: Company| worth(&company, &assumed).unwrap_err();
        let of = |kind: Kind| {
            reason(Company {
                kind,
                ..good.clone()
            })
        };
        assert_eq!(
            of(kind("EQUITY", Some(6021), "JPMorgan Chase")),
            Decline::Bank
        );
        assert_eq!(of(kind("EQUITY", Some(6331), "Allstate")), Decline::Insurer);
        assert_eq!(
            of(kind("ETF", None, "SPDR S&P 500 ETF Trust")),
            Decline::Fund
        );
        for name in [
            "ProShares UltraPro QQQ",
            "ProShares Ultra S&P500",
            "ProShares UltraShort QQQ",
            "Direxion Daily Semiconductor Bull 3X Shares",
            "ProShares Short S&P500",
            "GraniteShares 1.5x Long NVDA Daily ETF",
        ] {
            assert_eq!(
                of(kind("ETF", None, name)),
                Decline::LeveragedFund,
                "{name}"
            );
        }
        for name in [
            "Vanguard Short-Term Bond ETF",
            "iShares MSCI ACWI ex US ETF",
            "JPMorgan Ultra-Short Income ETF",
            "iShares Ultra Short Duration Bond Active ETF",
        ] {
            assert_eq!(of(kind("ETF", None, name)), Decline::Fund, "{name}");
        }
        assert_eq!(kind("EQUITY", Some(3674), "NVIDIA"), Kind::Company);

        // A TSX price against accounts in US dollars.
        let shopify = Company {
            price_currency: Some("CAD".to_string()),
            ..good.clone()
        };
        assert_eq!(
            reason(shopify).to_string(),
            "its accounts are in USD and its price is in CAD"
        );
        let unknown = Company {
            free_cash_flow: None,
            ..good.clone()
        };
        assert_eq!(reason(unknown), Decline::MissingCashFlow);

        // A loss: no DCF, but the margin its price needs can be found.
        let losing = Company {
            revenue: Some(5_000.0),
            operating_margin: Some(-0.2),
            free_cash_flow: Some(-800.0),
            net_claims: -3_000.0,
            ..good
        };
        assert_eq!(reason(losing.clone()), Decline::NegativeCashFlow);
        assert_eq!(
            implied_growth(&losing, &assumed, 20.0),
            Err(Decline::NegativeCashFlow)
        );
        let margin = implied_margin(&losing, &assumed, 20.0).unwrap();
        assert!((0.0..0.9).contains(&margin), "{margin}");
    }
}
