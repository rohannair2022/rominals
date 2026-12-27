//! What could go wrong with the holdings: today's weights replayed over past
//! days, all in US dollars. History, not a forecast.

use crate::holdings::{MARKET, Prices, Row};
use crate::portfolio::Trade;
use crate::risk;
use chrono::NaiveDate;
use std::collections::BTreeMap;

/// A year of trading days.
const DAYS: usize = 252;
/// SPY's high and low of the 2022 fall, by close: every price in it is known.
const FALL: (NaiveDate, NaiveDate) = (
    NaiveDate::from_ymd_opt(2022, 1, 3).unwrap(),
    NaiveDate::from_ymd_opt(2022, 10, 12).unwrap(),
);
const MARKET_FALL: f64 = -0.20;
const STOCK_FALL: f64 = -0.30;

/// A "what if", as a share of the whole.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Stress {
    pub(crate) name: String,
    pub(crate) change: f64,
    /// Two standard errors, where the change is an estimate.
    pub(crate) give_or_take: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Exposure {
    /// Ticker and part of the whole, as in `measured.risk_shares`.
    pub(crate) holdings: Vec<(String, f64)>,
    pub(crate) measured: risk::Portfolio,
    pub(crate) from: NaiveDate,
    pub(crate) to: NaiveDate,
    pub(crate) stresses: Vec<Stress>,
    /// Stocks with no prices in the 2022 fall, so that it can't be replayed.
    pub(crate) too_young: Vec<String>,
}

/// A trade that was only tried, and what it would do.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct WhatIf {
    pub(crate) trade: Trade,
    pub(crate) after: Result<Exposure, String>,
}

impl Exposure {
    /// The pair that moves together the most.
    pub(crate) fn closest_pair(&self) -> Option<(&str, &str, f64)> {
        let count = self.holdings.len();
        let pairs = (0..count).flat_map(|i| (i + 1..count).map(move |j| (i, j)));
        pairs
            .map(|(i, j)| (i, j, self.measured.correlations[i][j]))
            .filter(|(_, _, value)| value.is_finite())
            .max_by(|a, b| a.2.total_cmp(&b.2))
            .map(|(i, j, value)| {
                let name = |at: usize| self.holdings[at].0.as_str();
                (name(i), name(j), value)
            })
    }
}

/// Closes in US dollars by day. A day without a known exchange rate is left out.
fn closes(prices: &Prices, ticker: &str, currency: &str) -> BTreeMap<NaiveDate, f64> {
    let Some(history) = prices.daily.get(ticker) else {
        return BTreeMap::new();
    };
    history
        .bars
        .iter()
        .filter_map(|bar| {
            let rate = prices.rate(currency, "USD", bar.date)?;
            Some((bar.date, bar.candle.close * rate))
        })
        .collect()
}

pub(crate) fn measure(rows: &[Row], prices: &Prices) -> Result<Exposure, String> {
    if rows.is_empty() {
        return Err("Nothing is held".to_string());
    }
    let holdings: Vec<(String, f64)> = rows
        .iter()
        .map(|row| {
            let ticker = &row.position.ticker;
            let weight = row
                .weight
                .ok_or_else(|| format!("Not every holding has a price now, such as {ticker}"));
            Ok((ticker.clone(), weight?))
        })
        .collect::<Result<_, String>>()?;
    let mut lists: Vec<BTreeMap<NaiveDate, f64>> = rows
        .iter()
        .map(|row| closes(prices, &row.position.ticker, &row.position.currency))
        .collect();
    for (list, (ticker, _)) in lists.iter().zip(&holdings) {
        if list.is_empty() {
            return Err(format!("No daily prices for {ticker}"));
        }
    }
    lists.push(closes(prices, MARKET, "USD"));
    // Only days on which everything traded, so that all changes span the same time.
    let (market, own) = lists.split_last().ok_or("Nothing is held")?;
    let mut days: Vec<NaiveDate> = market
        .keys()
        .copied()
        .filter(|day| own.iter().all(|list| list.contains_key(day)))
        .collect();
    days.drain(..days.len().saturating_sub(DAYS + 1));
    let changes = |list: &BTreeMap<NaiveDate, f64>| -> Vec<f64> {
        days.windows(2)
            .map(|pair| list[&pair[1]] / list[&pair[0]] - 1.0)
            .collect()
    };
    let weights: Vec<f64> = holdings.iter().map(|(_, weight)| *weight).collect();
    let returns: Vec<Vec<f64>> = own.iter().map(changes).collect();
    let measured = risk::portfolio(
        &weights,
        &returns,
        &changes(market),
        days.get(1..).unwrap_or(&[]),
    )?;

    let mut stresses = vec![Stress {
        name: "SPY falls 20%, others follow by beta".to_string(),
        change: MARKET_FALL * measured.beta.beta,
        give_or_take: Some((2.0 * MARKET_FALL * measured.beta.error).abs()),
    }];
    if let Some((ticker, weight)) = holdings.iter().max_by(|a, b| a.1.total_cmp(&b.1)) {
        stresses.push(Stress {
            name: format!("{ticker} alone falls 30%"),
            change: STOCK_FALL * weight,
            give_or_take: None,
        });
    }
    let fell: Vec<Option<f64>> = own
        .iter()
        .map(|list| Some(list.get(&FALL.1)? / list.get(&FALL.0)? - 1.0))
        .collect();
    let too_young: Vec<String> = holdings
        .iter()
        .zip(&fell)
        .filter(|(_, change)| change.is_none())
        .map(|((ticker, _), _)| ticker.clone())
        .collect();
    if too_young.is_empty() {
        stresses.push(Stress {
            name: "January to October 2022 again".to_string(),
            change: fell
                .iter()
                .flatten()
                .zip(&weights)
                .map(|(c, w)| c * w)
                .sum(),
            give_or_take: None,
        });
    }
    Ok(Exposure {
        holdings,
        from: days[0],
        to: days[days.len() - 1],
        measured,
        stresses,
        too_young,
    })
}

#[cfg(test)]
mod tests {
    use crate::holdings::tests::{long_prices, sample_trades};
    use crate::holdings::{Report, report};

    fn made() -> Report {
        let (prices, today) = long_prices();
        report(sample_trades(), &prices, today, 0).unwrap()
    }

    #[test]
    fn holdings_are_measured_in_dollars_over_shared_days() {
        let report = made();
        let found = report.exposure.unwrap();
        let sum = |values: Vec<f64>| values.iter().sum::<f64>();
        assert!((sum(found.holdings.iter().map(|h| h.1).collect()) - 1.0).abs() < 1e-12);
        assert!((sum(found.measured.risk_shares.clone()) - 1.0).abs() < 1e-9);
        assert_eq!(found.measured.days, super::DAYS);
        // The sample's shares move 1.5 and 0.5 times as much as SPY, and the
        // exchange rate stands still.
        let expected: f64 = found
            .holdings
            .iter()
            .map(|(ticker, weight)| weight * if ticker == "AAPL" { 1.5 } else { 0.5 })
            .sum();
        assert!((found.measured.beta.beta - expected).abs() < 1e-9);
        assert!((found.stresses[0].change + 0.2 * expected).abs() < 1e-9);
        // The made-up prices start in 2026.
        assert_eq!(found.too_young, ["AAPL", "RY.TO"]);
        assert_eq!(found.stresses.len(), 2);
        let (_, _, together) = report_pair(&made());
        assert!(together > 0.999);
    }

    fn report_pair(report: &Report) -> (String, String, f64) {
        let found = report.exposure.as_ref().unwrap();
        let (a, b, value) = found.closest_pair().unwrap();
        (a.to_string(), b.to_string(), value)
    }

    #[test]
    fn missing_prices_are_named_not_guessed() {
        let (mut prices, today) = long_prices();
        prices.now.remove("AAPL");
        let without = report(sample_trades(), &prices, today, 0).unwrap();
        assert!(without.exposure.unwrap_err().contains("price now"));
        let (mut prices, today) = long_prices();
        prices.daily.remove("RY.TO");
        let without = report(sample_trades(), &prices, today, 0).unwrap();
        assert_eq!(without.exposure.unwrap_err(), "No daily prices for RY.TO");
        let nothing = report(Vec::new(), &prices, today, 0).unwrap();
        assert_eq!(nothing.exposure.unwrap_err(), "Nothing is held");
    }
}
