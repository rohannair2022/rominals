//! Where a stock could be in 12 months: the analysts' price targets, and an
//! estimate of our own from expected growth and valuation. No network here.
//!
//! The estimate is a formula, not the model's opinion: small models make
//! numbers up. Its weights were fitted to 51 US stocks, 2010 to 2025, with the
//! growth that really followed in place of the analysts' estimates. The test
//! that went with them started in 2018, inside those years, so it says nothing
//! about new data: the estimate is [`Validation::NotValidated`].

use serde_json::Value;

/// What an average year adds, as a logarithm like everything below.
const USUAL_YEAR: f64 = 0.07;
/// How much of a change in earnings or sales reaches the price within a year,
/// and how much of the way back to its usual valuation a stock goes.
const EARNINGS: Weights = Weights {
    growth: 0.24,
    valuation: 0.11,
};
const SALES: Weights = Weights {
    growth: 0.51,
    valuation: 0.16,
};
/// Above this price / earnings the earnings are too small to go by.
const MAX_PE: f64 = 60.0;
/// Changes count up to this much, and past the second not at all: then the
/// two figures don't measure the same thing.
const MAX_CHANGE: f64 = 1.0;
const MISMATCH: f64 = 2.5;
/// Quarters that make up the usual valuation, and the fewest that will do.
const USUAL_QUARTERS: usize = 12;
const MIN_QUARTERS: usize = 8;
/// Yearly deviations on each side of the estimate: the middle 80% of a normal
/// distribution. Around a plain 7% a year, 79% of 5,951 outcomes for 63 large
/// US stocks (monthly starts, 2018 to 2025) were inside, but between 49% and
/// 97% depending on the month. It was not measured around this estimate, and
/// companies that failed or were bought are missing. The outcomes overlap:
/// they are far fewer than 5,951 independent ones.
const RANGE_WIDTH: f64 = 1.28;

/// Saved price targets older than this are not used.
pub(crate) const TARGET_DAYS: i64 = 90;

struct Weights {
    growth: f64,
    valuation: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Target {
    pub(crate) average: f64,
    pub(crate) median: f64,
    pub(crate) low: f64,
    pub(crate) high: f64,
    /// How many firms' saved ratings it comes from when there is no consensus
    /// of all analysts. `None` for a consensus.
    pub(crate) firms: Option<usize>,
}

impl Target {
    /// Where the figures come from, unless they are a consensus.
    pub(crate) fn firms_text(&self) -> Option<String> {
        let firms = self.firms?;
        let word = if firms == 1 { "firm" } else { "firms" };
        Some(format!("latest of {firms} {word}, {TARGET_DAYS} days"))
    }
}

/// How many analysts say what.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Ratings {
    pub(crate) buy: i64,
    pub(crate) hold: i64,
    pub(crate) sell: i64,
}

/// One view of the company: its earnings or its sales.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Signal {
    /// Expected over the next four reports, against the last four.
    growth: f64,
    /// Usual valuation against today's; above zero means cheaper than usual.
    valuation: f64,
}

impl Signal {
    /// `None` when either sum is a loss or they can't be compared.
    fn new(next: f64, last: f64, multiple: f64, usual: Option<f64>) -> Option<Self> {
        if next <= 0.0 || last <= 0.0 || multiple <= 0.0 {
            return None;
        }
        let growth = (next / last).ln();
        if !growth.is_finite() || growth.abs() > MISMATCH {
            return None;
        }
        Some(Self {
            growth: growth.clamp(-MAX_CHANGE, MAX_CHANGE),
            valuation: usual.map_or(0.0, |usual| {
                (usual / multiple).ln().clamp(-MAX_CHANGE, MAX_CHANGE)
            }),
        })
    }

    fn gain(self, weights: &Weights) -> f64 {
        USUAL_YEAR + weights.growth * self.growth + weights.valuation * self.valuation
    }
}

/// What Finnhub and FMP know about a stock's future, before a price is added.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Prospects {
    pub(crate) target: Result<Target, String>,
    pub(crate) ratings: Option<Ratings>,
    earnings: Option<Signal>,
    sales: Option<Signal>,
}

impl Prospects {
    /// From Finnhub's earnings calendar for the next year, its metrics, and
    /// its past earnings, which count one-off items the way analysts do.
    pub(crate) fn new(
        target: Result<Target, String>,
        ratings: Option<Ratings>,
        calendar: &Value,
        metrics: &Value,
        past: &Value,
    ) -> Self {
        let metric = |key: &str| metrics["metric"][key].as_f64();
        let earnings = || {
            let multiple = metric("peTTM").filter(|pe| *pe <= MAX_PE)?;
            let last = newest_four(past.as_array()?, "period", "actual")?;
            Signal::new(
                next_four(calendar, "epsEstimate")?,
                last,
                multiple,
                usual(metrics, "peTTM"),
            )
        };
        let sales = || {
            let multiple = metric("psTTM").filter(|ps| *ps > 0.0)?;
            let last = metric("marketCapitalization")? * 1e6 / multiple;
            let next = next_four(calendar, "revenueEstimate")?;
            // Analysts count a bank's revenue after interest paid, and the
            // price / sales ratio before it.
            if next < last * 0.8 {
                return None;
            }
            Signal::new(next, last, multiple, usual(metrics, "psTTM"))
        };
        Self {
            target,
            ratings,
            earnings: earnings(),
            sales: sales(),
        }
    }

    /// Nothing at all is known about funds.
    fn is_empty(&self) -> bool {
        self.target.is_err()
            && self.ratings.is_none()
            && self.earnings.is_none()
            && self.sales.is_none()
    }

    /// The change our estimate expects. The average of both views did better
    /// than either.
    fn gain(&self) -> Option<f64> {
        let gains: Vec<f64> = [
            self.earnings.map(|signal| signal.gain(&EARNINGS)),
            self.sales.map(|signal| signal.gain(&SALES)),
        ]
        .into_iter()
        .flatten()
        .collect();
        (!gains.is_empty()).then(|| gains.iter().sum::<f64>() / gains.len() as f64)
    }
}

/// The sum over the four newest rows, if all of them have the value.
fn newest_four(rows: &[Value], date: &str, key: &str) -> Option<f64> {
    let mut rows: Vec<&Value> = rows.iter().filter(|row| row[date].is_string()).collect();
    rows.sort_by(|left, right| right[date].as_str().cmp(&left[date].as_str()));
    (rows.len() >= 4)
        .then(|| rows[..4].iter().map(|row| row[key].as_f64()).sum())
        .flatten()
}

fn next_four(calendar: &Value, key: &str) -> Option<f64> {
    let mut rows: Vec<&Value> = calendar["earningsCalendar"]
        .as_array()?
        .iter()
        .filter(|row| row["epsActual"].is_null())
        .collect();
    rows.sort_by(|left, right| left["date"].as_str().cmp(&right["date"].as_str()));
    (rows.len() >= 4)
        .then(|| rows[..4].iter().map(|row| row[key].as_f64()).sum())
        .flatten()
}

/// The middle one of the last three years' multiples.
fn usual(metrics: &Value, key: &str) -> Option<f64> {
    let mut rows: Vec<(&str, f64)> = metrics["series"]["quarterly"][key]
        .as_array()?
        .iter()
        .filter_map(|row| Some((row["period"].as_str()?, row["v"].as_f64()?)))
        .collect();
    rows.sort_by(|left, right| right.0.cmp(left.0));
    rows.truncate(USUAL_QUARTERS);
    let mut values: Vec<f64> = rows
        .into_iter()
        .map(|(_, value)| value)
        .filter(|value| *value > 0.0)
        .collect();
    values.sort_by(f64::total_cmp);
    (values.len() >= MIN_QUARTERS).then(|| values[values.len() / 2])
}

/// Whether a forecast has beaten simple rules on data it was not fitted to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Validation {
    /// It has not. Add a second state only together with such a test: fitted
    /// before the test period, with only what was known on each date, against
    /// a constant 7% a year and SPY's own average so far.
    NotValidated,
}

impl Validation {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::NotValidated => "not validated",
        }
    }

    pub(crate) fn reason(self) -> &'static str {
        match self {
            Self::NotValidated => {
                "It has not beaten a plain 7% a year on data it was not fitted to. Checks of the \
                 range left out companies that failed and used years that overlap."
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Estimate {
    /// The middle of `range`. Never show it without the range.
    pub(crate) price: f64,
    /// Lowest and highest: the estimate give or take [`RANGE_WIDTH`] times the
    /// last year's volatility, on a log scale. It leaves out that the estimate
    /// itself can be wrong. Always there: without it there is no estimate.
    pub(crate) range: Option<(f64, f64)>,
    pub(crate) why: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Forecast {
    pub(crate) target: Result<Target, String>,
    pub(crate) ratings: Option<Ratings>,
    pub(crate) estimate: Option<Estimate>,
    /// Of our own estimate, and so of the average with the analysts too.
    pub(crate) validation: Validation,
}

impl Forecast {
    /// `yearly_move` is one standard deviation of a year's change, in percent.
    /// Without it there would be no range, so there is no estimate either.
    pub(crate) fn new(prospects: &Prospects, price: f64, yearly_move: Option<f64>) -> Option<Self> {
        if prospects.is_empty() || price <= 0.0 {
            return None;
        }
        let yearly_move = yearly_move.filter(|percent| percent.is_finite() && *percent > 0.0);
        let estimate = prospects.gain().zip(yearly_move).map(|(gain, percent)| {
            let width = RANGE_WIDTH * percent / 100.0;
            Estimate {
                price: price * gain.exp(),
                range: Some((price * (gain - width).exp(), price * (gain + width).exp())),
                why: why(prospects),
            }
        });
        Some(Self {
            target: prospects.target.clone(),
            ratings: prospects.ratings,
            estimate,
            validation: Validation::NotValidated,
        })
    }

    /// Halfway between the analysts and our estimate, when there are both. A
    /// few firms' targets are no consensus, so they are not averaged in.
    pub(crate) fn combined(&self) -> Option<f64> {
        let target = self.target.as_ref().ok().filter(|t| t.firms.is_none())?;
        Some((target.average + self.estimate.as_ref()?.price) / 2.0)
    }

    /// From the lowest to the highest that either view allows.
    pub(crate) fn combined_range(&self) -> Option<(f64, f64)> {
        let target = self.target.as_ref().ok()?;
        let (low, high) = self.estimate.as_ref()?.range?;
        Some((low.min(target.low), high.max(target.high)))
    }
}

fn why(prospects: &Prospects) -> String {
    let growth = |name: &str, signal: Option<Signal>| {
        signal.map(|signal| {
            let sign = if signal.growth.abs() >= MAX_CHANGE {
                "over "
            } else {
                ""
            };
            format!(
                "{name} expected {sign}{:+.0}%",
                (signal.growth.exp() - 1.0) * 100.0
            )
        })
    };
    let signals: Vec<Signal> = [prospects.earnings, prospects.sales]
        .into_iter()
        .flatten()
        .collect();
    let valuation =
        signals.iter().map(|signal| signal.valuation).sum::<f64>() / signals.len().max(1) as f64;
    let valuation = match valuation {
        value if value > 0.15 => "cheaper than its usual valuation",
        value if value < -0.15 => "dearer than its usual valuation",
        _ => "near its usual valuation",
    };
    [
        growth("earnings", prospects.earnings),
        growth("sales", prospects.sales),
        Some(valuation.to_string()),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(", ")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    fn calendar(eps: f64, revenue: f64) -> Value {
        let row = |date: &str| json!({"date": date, "epsActual": null, "epsEstimate": eps, "revenueEstimate": revenue});
        json!({"earningsCalendar": [
            row("2027-11-15"), row("2027-02-23"), row("2027-05-18"), row("2027-08-24"),
        ]})
    }

    /// Sales of 100 million at 5 times sales, and a P/E of 20.
    fn metrics(usual_pe: f64, usual_ps: f64) -> Value {
        let series = |value: f64| -> Vec<Value> {
            (0..12)
                .map(|month| json!({"period": format!("2025-{:02}-01", month + 1), "v": value}))
                .collect()
        };
        json!({
            "metric": {"peTTM": 20.0, "psTTM": 5.0, "marketCapitalization": 500.0},
            "series": {"quarterly": {"peTTM": series(usual_pe), "psTTM": series(usual_ps)}},
        })
    }

    fn past(eps: f64) -> Value {
        let row = |period: &str| json!({"period": period, "actual": eps});
        json!([
            row("2026-09-30"),
            row("2026-06-30"),
            row("2026-03-31"),
            row("2025-12-31")
        ])
    }

    fn prospects(calendar: &Value, metrics: &Value, past: &Value) -> Prospects {
        Prospects::new(Err("none".to_string()), None, calendar, metrics, past)
    }

    pub(crate) fn sample() -> Forecast {
        let mut known = prospects(&calendar(1.5, 37.5e6), &metrics(20.0, 5.0), &past(1.0));
        known.target = Ok(Target {
            average: 130.0,
            median: 128.0,
            low: 90.0,
            high: 160.0,
            firms: None,
        });
        known.ratings = Some(Ratings {
            buy: 30,
            hold: 8,
            sell: 2,
        });
        Forecast::new(&known, 100.0, Some(25.0)).unwrap()
    }

    #[test]
    fn growth_and_a_low_valuation_raise_the_estimate() {
        let gain = |calendar, metrics| prospects(&calendar, &metrics, &past(1.0)).gain().unwrap();
        let flat = gain(calendar(1.0, 25e6), metrics(20.0, 5.0));
        assert!((flat - USUAL_YEAR).abs() < 1e-9);
        assert!(gain(calendar(1.5, 37.5e6), metrics(20.0, 5.0)) > flat + 0.1);
        assert!(gain(calendar(1.0, 25e6), metrics(30.0, 7.5)) > flat);
        assert!(gain(calendar(1.0, 25e6), metrics(10.0, 2.5)) < flat);
    }

    #[test]
    fn figures_that_do_not_fit_are_left_out() {
        let normal = metrics(20.0, 5.0);
        // Expected losses leave the sales.
        let losing = prospects(&calendar(-1.0, 30e6), &normal, &past(1.0));
        assert!(losing.earnings.is_none() && losing.sales.is_some());
        // A bank's revenue is counted in two ways.
        let bank = prospects(&calendar(1.1, 18e6), &normal, &past(1.0));
        assert!(bank.earnings.is_some() && bank.sales.is_none());
        // Earnings in another currency.
        let foreign = prospects(&calendar(33.0, 30e6), &normal, &past(1.0));
        assert!(foreign.earnings.is_none());
        // Too few estimates, and a fund.
        let mut short = calendar(1.0, 25e6);
        short["earningsCalendar"].as_array_mut().unwrap().pop();
        assert!(prospects(&short, &normal, &past(1.0)).gain().is_none());
        let fund = prospects(&json!({}), &json!({}), &json!([]));
        assert!(Forecast::new(&fund, 100.0, None).is_none());
    }

    #[test]
    fn the_forecast_joins_both_views() {
        let forecast = sample();
        let estimate = forecast.estimate.clone().unwrap();
        assert!((120.0..130.0).contains(&estimate.price), "{estimate:?}");
        let (low, high) = estimate.range.unwrap();
        assert!(low < 100.0 && high > 160.0);
        assert_eq!(
            estimate.why,
            "earnings expected +50%, sales expected +50%, near its usual valuation"
        );
        assert_eq!(forecast.combined(), Some((130.0 + estimate.price) / 2.0));

        let (lowest, highest) = forecast.combined_range().unwrap();
        assert!(lowest <= 90.0 && lowest <= low && highest >= high);

        let alone = Forecast {
            target: Err("not in the free FMP plan".to_string()),
            ..forecast
        };
        assert!(alone.combined().is_none());
    }
    #[test]
    fn the_estimate_is_marked_not_validated_and_never_one_number() {
        assert_eq!(sample().validation.label(), "not validated");
        assert!(sample().validation.reason().contains("not beaten"));
        let known = prospects(&calendar(1.5, 37.5e6), &metrics(20.0, 5.0), &past(1.0));
        for no_history in [None, Some(0.0), Some(f64::NAN)] {
            let forecast = Forecast::new(&known, 100.0, no_history).unwrap();
            assert!(forecast.estimate.is_none(), "{no_history:?}");
        }
        let estimate = Forecast::new(&known, 100.0, Some(25.0))
            .and_then(|forecast| forecast.estimate)
            .unwrap();
        let (low, high) = estimate.range.unwrap();
        // The same distance both ways on a log scale: 1.28 x 25%.
        assert!(((high / estimate.price).ln() - 0.32).abs() < 1e-9);
        assert!(((estimate.price / low).ln() - 0.32).abs() < 1e-9);
    }
}
