//! The user's own positions, worked out from the trades they write down.
//! Nothing here can place an order: a trade is a note of one already made.
//!
//! Cost is the average cost per currency, fees included, which is also the
//! basis Canadian tax uses. Amounts in different currencies are never added
//! without an exchange rate.

use crate::db;
use chrono::NaiveDate;
use rusqlite::{Connection, params};
use std::collections::BTreeMap;

/// Shares closer to zero than this are rounding left over from a full sale.
const DUST: f64 = 1e-9;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Trade {
    pub(crate) id: i64,
    pub(crate) ticker: String,
    pub(crate) day: NaiveDate,
    /// Negative for a sale.
    pub(crate) shares: f64,
    pub(crate) price: f64,
    pub(crate) fee: f64,
    pub(crate) currency: String,
}

impl Trade {
    /// What it cost, or brought in as a negative number, fees included.
    fn paid(&self) -> f64 {
        self.shares * self.price + self.fee
    }
}

/// Reads `BUY 10 AAPL 190.50 [USD] [FEE 1.5] [2026-12-01]`, or `SELL`.
/// Without a currency it is Canadian for `.TO`, `.V`, `.NE` and `.CN` tickers
/// and US dollars otherwise.
pub(crate) fn parse_trade(text: &str, today: NaiveDate) -> Result<Trade, String> {
    let upper = text.trim().to_uppercase();
    let mut words = upper.split_whitespace();
    let sign = match words.next() {
        Some("BUY" | "BOUGHT") => 1.0,
        Some("SELL" | "SOLD") => -1.0,
        _ => return Err("Start with BUY or SELL".into()),
    };
    let number = |word: Option<&str>, what: &str| {
        word.map(|word| word.trim_start_matches('$').replace(',', ""))
            .and_then(|word| word.parse::<f64>().ok())
            .filter(|number| number.is_finite())
            .ok_or_else(|| format!("{what} is missing: BUY 10 AAPL 190.50"))
    };
    let shares = number(words.next(), "The number of shares")?;
    let ticker = words
        .next()
        .and_then(crate::tui::controls::normalize_ticker)
        .ok_or("The ticker is missing: BUY 10 AAPL 190.50")?;
    let price = number(words.next(), "The price")?;
    if shares <= 0.0 || price <= 0.0 {
        return Err("Shares and price must be above zero".into());
    }
    let canadian = [".TO", ".V", ".NE", ".CN"]
        .iter()
        .any(|end| ticker.ends_with(end));
    let mut trade = Trade {
        id: 0,
        ticker,
        day: today,
        shares: sign * shares,
        price,
        fee: 0.0,
        currency: if canadian { "CAD" } else { "USD" }.to_string(),
    };
    while let Some(word) = words.next() {
        if word == "FEE" {
            trade.fee = number(words.next(), "The fee")?;
            if trade.fee < 0.0 {
                return Err("A fee can't be negative".into());
            }
        } else if let Ok(day) = NaiveDate::parse_from_str(word, "%Y-%m-%d") {
            if day > today {
                return Err("The day is in the future".into());
            }
            trade.day = day;
        } else if word.len() == 3 && word.chars().all(|c| c.is_ascii_uppercase()) {
            trade.currency = word.to_string();
        } else {
            return Err(format!("{word} is not a currency, a fee or a day"));
        }
    }
    Ok(trade)
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Position {
    pub(crate) ticker: String,
    pub(crate) currency: String,
    pub(crate) shares: f64,
    /// What the shares still held cost, fees included.
    pub(crate) cost: f64,
    /// Gains already taken, after fees.
    pub(crate) realised: f64,
    pub(crate) first_day: NaiveDate,
}

impl Position {
    /// `None` once everything is sold.
    pub(crate) fn average_cost(&self) -> Option<f64> {
        (self.shares > DUST).then(|| self.cost / self.shares)
    }

    pub(crate) fn gain(&self, price: f64) -> f64 {
        self.shares * price - self.cost
    }

    /// As a fraction of the cost.
    pub(crate) fn gain_share(&self, price: f64) -> Option<f64> {
        (self.cost > 0.0).then(|| self.gain(price) / self.cost)
    }
}

/// Oldest first. On the same day buys come before sales, as days have no time.
fn in_order(trades: &[Trade]) -> Vec<&Trade> {
    let mut sorted: Vec<&Trade> = trades.iter().collect();
    sorted.sort_by_key(|trade| (trade.day, trade.shares < 0.0, trade.id));
    sorted
}

/// Every position, closed ones included, by ticker. A stock bought in two
/// currencies has two. Selling more than was held is an error, not a short.
pub(crate) fn positions(trades: &[Trade]) -> Result<Vec<Position>, String> {
    let mut held: BTreeMap<(String, String), Position> = BTreeMap::new();
    for trade in in_order(trades) {
        let key = (trade.ticker.clone(), trade.currency.clone());
        let position = held.entry(key).or_insert_with(|| Position {
            ticker: trade.ticker.clone(),
            currency: trade.currency.clone(),
            shares: 0.0,
            cost: 0.0,
            realised: 0.0,
            first_day: trade.day,
        });
        if trade.shares > 0.0 {
            position.shares += trade.shares;
            position.cost += trade.paid();
            continue;
        }
        let sold = -trade.shares;
        if sold > position.shares + DUST {
            return Err(format!(
                "{} sold {sold} {} but held {} on {}",
                trade.ticker, trade.currency, position.shares, trade.day
            ));
        }
        let cost = position.cost * (sold / position.shares).min(1.0);
        position.realised += -trade.paid() - cost;
        position.cost -= cost;
        position.shares -= sold;
        if position.shares <= DUST {
            position.shares = 0.0;
            position.cost = 0.0;
        }
    }
    Ok(held.into_values().collect())
}

/// Money in (negative) and out (positive) of the user's pocket, and what is
/// left at the end, for the money-weighted return.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Flow {
    pub(crate) day: NaiveDate,
    pub(crate) amount: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Rate {
    /// Over the whole period.
    pub(crate) total: f64,
    /// `None` for less than a year: a yearly rate would overstate it.
    pub(crate) yearly: Option<f64>,
    pub(crate) days: i64,
}

/// From how many times over the money grew in `days`.
fn rate(growth: f64, days: i64) -> Rate {
    Rate {
        total: growth - 1.0,
        yearly: (days >= 365).then(|| growth.powf(365.0 / days as f64) - 1.0),
        days,
    }
}

/// The money-weighted return: the one rate at which every flow comes to zero.
/// An error when there is none, or more than one.
pub(crate) fn money_weighted(flows: &[Flow]) -> Result<Rate, &'static str> {
    let first = flows.iter().map(|flow| flow.day).min().ok_or("no trades")?;
    let last = flows.iter().map(|flow| flow.day).max().ok_or("no trades")?;
    let days = (last - first).num_days();
    if days < 1 {
        return Err("under a day old");
    }
    let years = |flow: &Flow| (flow.day - first).num_days() as f64 / 365.0;
    let value = |growth: f64| -> f64 {
        flows
            .iter()
            .map(|flow| flow.amount * growth.powf(-years(flow)))
            .sum()
    };
    // Growth factors a year, evenly spaced in logs over the whole period, so
    // that a few days' loss or gain is inside too.
    let widest = 365.0 / days as f64 * 7.0;
    let limit = widest.clamp(7.0, 300.0);
    let at = |step: usize| ((step as f64 / 2000.0 * 2.0 - 1.0) * limit).exp();
    let mut roots = Vec::new();
    for step in 0..2000 {
        let (mut low, mut high) = (at(step), at(step + 1));
        let (start, end) = (value(low), value(high));
        if !(start.is_finite() && end.is_finite()) || start.signum() == end.signum() {
            continue;
        }
        for _ in 0..200 {
            let middle = (low * high).sqrt();
            if value(middle).signum() == start.signum() {
                low = middle;
            } else {
                high = middle;
            }
        }
        roots.push((low * high).sqrt());
    }
    match roots.as_slice() {
        [yearly] => Ok(rate(yearly.powf(days as f64 / 365.0), days)),
        [] => Err("no rate fits"),
        _ => Err("more than one rate fits"),
    }
}

/// One day's end: what the holdings were worth, and what was bought and sold
/// that day at the prices really paid, fees included.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DayValue {
    pub(crate) day: NaiveDate,
    pub(crate) value: f64,
    /// What the holdings from the day before were worth when the day's trades
    /// were made: at the traded price for those stocks, at the close for the rest.
    pub(crate) before_trades: f64,
    pub(crate) bought: f64,
    pub(crate) sold: f64,
}

/// Each day's return, in order. A day with trades is split at them: first the
/// old holdings up to the trade, then everything from the trade to the close.
/// So neither the size nor the timing of deposits matters. Days with nothing
/// invested are left out.
pub(crate) fn daily_returns(values: &[DayValue]) -> Vec<(NaiveDate, f64)> {
    let mut last = 0.0;
    let mut returns = Vec::new();
    for day in values {
        let invested = day.before_trades + day.bought;
        if invested > DUST {
            let until_trades = if last > DUST {
                day.before_trades / last
            } else {
                1.0
            };
            let after = (day.value + day.sold) / invested;
            returns.push((day.day, until_trades * after - 1.0));
        }
        last = day.value;
    }
    returns
}

/// The time-weighted return: the daily ones multiplied together.
pub(crate) fn time_weighted(values: &[DayValue]) -> Option<Rate> {
    let returns = daily_returns(values);
    let growth: f64 = returns.iter().map(|(_, one)| 1.0 + one).product();
    let days = (returns.last()?.0 - returns.first()?.0).num_days() + 1;
    (growth > 0.0).then(|| rate(growth, days))
}

/// Values the holdings at every day in `days`, in one currency. `price` gives
/// the last close on or before a day, `to_base` the exchange rate. `None` if
/// any of them is missing on a day it is needed: a gap must not look like a
/// loss.
pub(crate) fn value_history(
    trades: &[Trade],
    days: &[NaiveDate],
    price: impl Fn(&str, NaiveDate) -> Option<f64>,
    to_base: impl Fn(&str, NaiveDate) -> Option<f64>,
) -> Option<Vec<DayValue>> {
    let sorted = in_order(trades);
    let mut next = sorted.iter().peekable();
    let mut held: BTreeMap<(&str, &str), f64> = BTreeMap::new();
    let mut values = Vec::with_capacity(days.len());
    for &day in days {
        let (mut bought, mut sold) = (0.0, 0.0);
        let earlier = held.clone();
        // Shares and money by stock, for the day's average traded price.
        let mut traded: BTreeMap<(&str, &str), (f64, f64)> = BTreeMap::new();
        while let Some(trade) = next.next_if(|trade| trade.day <= day) {
            let paid = trade.paid() * to_base(&trade.currency, day)?;
            // A sale whose fee is more than it brought in has cost money.
            if paid >= 0.0 {
                bought += paid;
            } else {
                sold -= paid;
            }
            let key = (trade.ticker.as_str(), trade.currency.as_str());
            *held.entry(key).or_default() += trade.shares;
            let (shares, money) = traded.entry(key).or_default();
            *shares += trade.shares.abs();
            *money += trade.shares.abs() * trade.price;
        }
        held.retain(|_, shares| shares.abs() > DUST);
        let mut value = 0.0;
        for ((ticker, currency), shares) in &held {
            value += shares * price(ticker, day)? * to_base(currency, day)?;
        }
        let mut before_trades = 0.0;
        for (key, shares) in &earlier {
            let each = match traded.get(key) {
                Some((count, money)) => money / count,
                None => price(key.0, day)?,
            };
            before_trades += shares * each * to_base(key.1, day)?;
        }
        values.push(DayValue {
            day,
            value,
            before_trades,
            bought,
            sold,
        });
    }
    Some(values)
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Concentration {
    pub(crate) largest: String,
    pub(crate) largest_share: f64,
    /// How many equal positions would be as concentrated: one over the sum of
    /// the squared weights.
    pub(crate) effective: f64,
}

pub(crate) fn concentration(values: &[(String, f64)]) -> Option<Concentration> {
    let total: f64 = values.iter().map(|(_, value)| value).sum();
    if total <= 0.0 || values.iter().any(|(_, value)| *value < 0.0) {
        return None;
    }
    let (largest, value) = values.iter().max_by(|a, b| a.1.total_cmp(&b.1))?;
    let squares: f64 = values.iter().map(|(_, v)| (v / total).powi(2)).sum();
    Some(Concentration {
        largest: largest.clone(),
        largest_share: value / total,
        effective: 1.0 / squares,
    })
}

/// Whether a recorded price fits what Yahoo shows for that day. Yahoo's old
/// prices are changed for later splits and the user's note is not, so a split
/// since then makes both the share count and the gain wrong.
pub(crate) fn price_warning(trade: &Trade, low: f64, high: f64) -> Option<String> {
    if !(low > 0.0 && high >= low) {
        return None;
    }
    if trade.price >= low * 0.98 && trade.price <= high * 1.02 {
        return None;
    }
    let ratio = trade.price / ((low + high) / 2.0);
    let split = [2.0, 3.0, 4.0, 5.0, 7.0, 8.0, 10.0, 15.0, 20.0, 25.0, 50.0]
        .into_iter()
        .find(|by| (ratio / by - 1.0).abs() < 0.04);
    let reverse = [2.0, 3.0, 4.0, 5.0, 8.0, 10.0, 15.0, 20.0, 25.0, 50.0]
        .into_iter()
        .find(|by| (ratio * by - 1.0).abs() < 0.04);
    Some(match (split, reverse) {
        (Some(by), _) => format!(
            "{} {}: looks like a {by}-for-1 split since; record it after the split",
            trade.ticker, trade.day
        ),
        (_, Some(by)) => format!(
            "{} {}: looks like a 1-for-{by} reverse split since; record it after the split",
            trade.ticker, trade.day
        ),
        _ => format!(
            "{} {}: {} is outside that day's {low:.2}-{high:.2}",
            trade.ticker, trade.day, trade.price
        ),
    })
}

pub(crate) struct Book {
    db: Connection,
}

impl Book {
    pub(crate) fn new(db: Connection) -> Self {
        Self { db }
    }

    pub(crate) fn open_default() -> rusqlite::Result<Self> {
        db::open_default().map(Self::new)
    }

    pub(crate) fn db(&self) -> &Connection {
        &self.db
    }

    pub(crate) fn trades(&self) -> rusqlite::Result<Vec<Trade>> {
        self.db
            .prepare(
                "SELECT id, ticker, day, shares, price, fee, currency FROM trades ORDER BY day, id",
            )?
            .query_map([], |row| {
                Ok(Trade {
                    id: row.get(0)?,
                    ticker: row.get(1)?,
                    day: row.get::<_, String>(2)?.parse().map_err(|err| {
                        rusqlite::Error::FromSqlConversionFailure(
                            2,
                            rusqlite::types::Type::Text,
                            Box::new(err),
                        )
                    })?,
                    shares: row.get(3)?,
                    price: row.get(4)?,
                    fee: row.get(5)?,
                    currency: row.get(6)?,
                })
            })?
            .collect()
    }

    /// Saves a trade, unless it would sell more than is held.
    pub(crate) fn record(&self, trade: &Trade) -> Result<(), String> {
        let mut trades = self.trades().map_err(|err| err.to_string())?;
        trades.push(Trade {
            id: i64::MAX,
            ..trade.clone()
        });
        positions(&trades)?;
        self.db
            .execute(
                "INSERT INTO trades (ticker, day, shares, price, fee, currency)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    trade.ticker,
                    trade.day.to_string(),
                    trade.shares,
                    trade.price,
                    trade.fee,
                    trade.currency
                ],
            )
            .map(|_| ())
            .map_err(|err| err.to_string())
    }

    /// Removes a trade written down by mistake, unless a sale needs it.
    pub(crate) fn remove(&self, id: i64) -> Result<(), String> {
        let mut trades = self.trades().map_err(|err| err.to_string())?;
        trades.retain(|trade| trade.id != id);
        positions(&trades)?;
        self.db
            .execute("DELETE FROM trades WHERE id = ?1", [id])
            .map(|_| ())
            .map_err(|err| err.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(text: &str) -> NaiveDate {
        text.parse().unwrap()
    }

    fn trade(text: &str) -> Trade {
        parse_trade(text, day("2026-12-27")).unwrap()
    }

    fn close(a: f64, b: f64) {
        assert!((a - b).abs() <= 1e-8 * b.abs().max(1.0), "{a} is not {b}");
    }

    #[test]
    fn trades_are_read_in_the_order_people_write_them() {
        let one = trade("bought 1,000 ry.to $150.25 fee 9.99 2026-01-05");
        assert_eq!((one.shares, one.price, one.fee), (1000.0, 150.25, 9.99));
        assert_eq!(
            (one.ticker.as_str(), one.currency.as_str()),
            ("RY.TO", "CAD")
        );
        assert_eq!(one.day, day("2026-01-05"));
        assert_eq!(trade("SELL 2.5 AAPL 200").shares, -2.5);
        assert_eq!(trade("BUY 1 SHOP 100 CAD").currency, "CAD");
        for bad in [
            "",
            "HOLD 1 A 1",
            "BUY AAPL 10 190",
            "BUY 0 AAPL 190",
            "BUY -5 AAPL 190",
            "BUY 5 AAPL",
            "BUY 5 AAPL NaN",
            "BUY inf AAPL 5",
            "BUY 5 AAPL 190 FEE",
            "BUY 5 AAPL 190 FEE -1",
            "BUY 5 AAPL 190 2027-01-01",
            "BUY 5 AAPL 190 SOMETHING",
        ] {
            assert!(parse_trade(bad, day("2026-12-27")).is_err(), "{bad}");
        }
    }

    #[test]
    fn average_cost_and_gains_match_a_hand_worked_example() {
        // 100 at 10 + 5 fee = 1005; 50 at 16 + 5 = 805; 1810 for 150 shares.
        // 60 sold at 20 - 5 fee bring 1195, cost 60 x 12.0667 = 724.
        let trades = [
            trade("BUY 100 A 10 FEE 5 2026-01-02"),
            trade("BUY 50 A 16 FEE 5 2026-02-02"),
            trade("SELL 60 A 20 FEE 5 2026-03-02"),
        ];
        let held = positions(&trades).unwrap();
        close(held[0].realised, 1195.0 - 724.0);
        close(held[0].shares, 90.0);
        close(held[0].cost, 1086.0);
        close(held[0].average_cost().unwrap(), 1810.0 / 150.0);
        close(held[0].gain(15.0), 1350.0 - 1086.0);
        close(held[0].gain_share(15.0).unwrap(), 264.0 / 1086.0);
    }

    #[test]
    fn money_in_equals_cost_plus_gains_whatever_the_trades() {
        let mut seed = 7u64;
        let mut random = move |below: u64| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) % below
        };
        for _ in 0..300 {
            let mut trades = Vec::new();
            let mut shares = 0u64;
            for index in 0..20 {
                let price = 1 + random(200);
                let sell = shares > 0 && random(2) == 0;
                let count = 1 + random(if sell { shares } else { 50 });
                let count = if sell { count.min(shares) } else { count };
                shares = if sell { shares - count } else { shares + count };
                let side = if sell { "SELL" } else { "BUY" };
                let day = 1 + index;
                trades.push(trade(&format!(
                    "{side} {count} A {price} FEE {} 2026-01-{day:02}",
                    random(3)
                )));
            }
            let held = positions(&trades).unwrap();
            let paid: f64 = trades.iter().map(Trade::paid).sum();
            close(held[0].cost - held[0].realised, paid);
            close(held[0].shares, shares as f64);
            assert!(held[0].cost >= 0.0);
        }
    }

    #[test]
    fn overselling_is_refused_and_currencies_stay_apart() {
        assert!(positions(&[trade("BUY 1 A 5"), trade("SELL 2 A 5")]).is_err());
        assert!(positions(&[trade("BUY 1 A 5 USD"), trade("SELL 1 A 5 CAD")]).is_err());
        let held = positions(&[trade("BUY 1 A 5 USD"), trade("BUY 2 A 7 CAD")]).unwrap();
        assert_eq!(held.len(), 2);
        // Sold out: nothing left over, and no average of nothing.
        let held = positions(&[
            trade("BUY 0.3 A 5"),
            trade("SELL 0.1 A 5"),
            trade("SELL 0.2 A 5"),
        ]);
        let held = held.unwrap();
        assert_eq!((held[0].shares, held[0].cost), (0.0, 0.0));
        assert_eq!(held[0].average_cost(), None);
    }

    fn flows(list: &[(&str, f64)]) -> Vec<Flow> {
        list.iter()
            .map(|(on, amount)| Flow {
                day: day(on),
                amount: *amount,
            })
            .collect()
    }

    #[test]
    fn the_money_weighted_return_matches_known_cases() {
        // 100 grows to 121 in two years of 365 days: 10% a year.
        let two = money_weighted(&flows(&[("2021-01-01", -100.0), ("2023-01-01", 121.0)])).unwrap();
        close(two.yearly.unwrap(), 0.1);
        close(two.total, 0.21);
        // Microsoft's XIRR example: 37.34% (documented as 0.373362535).
        let excel = money_weighted(&flows(&[
            ("2008-01-01", -10_000.0),
            ("2008-03-01", 2_750.0),
            ("2008-10-30", 4_250.0),
            ("2009-02-15", 3_250.0),
            ("2009-04-01", 2_750.0),
        ]))
        .unwrap();
        assert!((excel.yearly.unwrap() - 0.373362535).abs() < 1e-6);
        // Three weeks up 5% is 5%, with no yearly figure made of it.
        let short =
            money_weighted(&flows(&[("2026-01-01", -100.0), ("2026-01-22", 105.0)])).unwrap();
        close(short.total, 0.05);
        assert_eq!(short.yearly, None);
        // One bad day.
        let day = money_weighted(&flows(&[("2026-01-01", -100.0), ("2026-01-02", 80.0)])).unwrap();
        close(day.total, -0.2);
    }

    #[test]
    fn a_money_weighted_return_that_is_not_one_number_is_refused() {
        // -100, +230, -132 a year apart: both 10% and 20% fit.
        let two = flows(&[
            ("2021-01-01", -100.0),
            ("2022-01-01", 230.0),
            ("2023-01-01", -132.0),
        ]);
        assert_eq!(money_weighted(&two), Err("more than one rate fits"));
        assert!(money_weighted(&flows(&[("2021-01-01", -1.0), ("2022-01-01", -1.0)])).is_err());
        assert!(money_weighted(&flows(&[("2021-01-01", -1.0), ("2021-01-01", 2.0)])).is_err());
        assert!(money_weighted(&[]).is_err());
    }

    #[test]
    fn deposits_do_not_move_the_time_weighted_return() {
        // The price doubles, then halves. Buying more at the top loses money
        // but the time-weighted return is still zero.
        let days: Vec<NaiveDate> = (1..=5).map(|d| day(&format!("2026-01-0{d}"))).collect();
        let prices = [10.0, 15.0, 20.0, 12.0, 10.0];
        let price = |_: &str, on: NaiveDate| {
            days.iter()
                .position(|d| *d == on)
                .map(|index| prices[index])
        };
        let one = |_: &str, _: NaiveDate| Some(1.0);
        let trades = [
            trade("BUY 10 A 10 2026-01-01"),
            trade("BUY 100 A 20 2026-01-03"),
        ];
        let values = value_history(&trades, &days, price, one).unwrap();
        close(time_weighted(&values).unwrap().total, 0.0);
        let end = values.last().unwrap();
        let paid: f64 = trades.iter().map(Trade::paid).sum();
        assert!(end.value < paid);
        // Buying and selling at the day's close changes no day's return.
        let steady = value_history(&trades[..1], &days, price, one).unwrap();
        for (a, b) in daily_returns(&steady).iter().zip(daily_returns(&values)) {
            close(a.1, b.1);
        }
    }

    #[test]
    fn a_trade_away_from_the_close_splits_the_day_there() {
        // Held at 10, 100 more bought at 12, close 9: 12/10 x 9/12 - 1 = -10%,
        // the stock's own day, however much was bought.
        let days = [day("2026-01-01"), day("2026-01-02")];
        let price = |_: &str, on: NaiveDate| Some(if on == days[0] { 10.0 } else { 9.0 });
        let one = |_: &str, _: NaiveDate| Some(1.0);
        for more in ["BUY 1 A 12", "BUY 100 A 12", "SELL 10 A 9"] {
            let trades = [
                trade("BUY 10 A 10 2026-01-01"),
                trade(&format!("{more} 2026-01-02")),
            ];
            let values = value_history(&trades, &days, price, one).unwrap();
            close(daily_returns(&values)[1].1, -0.1);
        }
    }

    #[test]
    fn a_missing_price_or_rate_gives_nothing_rather_than_a_loss() {
        let days = [day("2026-01-01"), day("2026-01-02")];
        let trades = [trade("BUY 1 A 10 2026-01-01")];
        let gap = |_: &str, on: NaiveDate| (on == days[0]).then_some(10.0);
        let one = |_: &str, _: NaiveDate| Some(1.0);
        assert_eq!(value_history(&trades, &days, gap, one), None);
        let price = |_: &str, _: NaiveDate| Some(10.0);
        assert_eq!(value_history(&trades, &days, price, |_, _| None), None);
    }

    #[test]
    fn exchange_rates_are_part_of_the_return() {
        // Flat in US dollars, up 10% in Canadian ones.
        let days = [day("2026-01-01"), day("2026-01-02")];
        let trades = [trade("BUY 1 A 10 USD 2026-01-01")];
        let rate = |_: &str, on: NaiveDate| Some(if on == days[0] { 1.3 } else { 1.43 });
        let values = value_history(&trades, &days, |_, _| Some(10.0), rate).unwrap();
        close(time_weighted(&values).unwrap().total, 0.1);
    }

    #[test]
    fn concentration_counts_equal_positions() {
        let of = |list: &[f64]| {
            let list: Vec<_> = list.iter().map(|v| (v.to_string(), *v)).collect();
            concentration(&list)
        };
        close(of(&[5.0, 5.0, 5.0, 5.0]).unwrap().effective, 4.0);
        let skewed = of(&[80.0, 20.0]).unwrap();
        close(skewed.effective, 1.0 / 0.68);
        assert_eq!((skewed.largest.as_str(), skewed.largest_share), ("80", 0.8));
        assert_eq!(of(&[]), None);
        assert_eq!(of(&[0.0]), None);
    }

    #[test]
    fn a_split_since_the_trade_is_noticed() {
        // Nvidia's 10-for-1: bought at 1200, shown today as 120.
        let old = trade("BUY 1 NVDA 1200 2024-06-05");
        assert!(
            price_warning(&old, 118.0, 122.0)
                .unwrap()
                .contains("10-for-1")
        );
        let reverse = trade("BUY 1 A 2 2024-06-05");
        assert!(
            price_warning(&reverse, 19.5, 20.5)
                .unwrap()
                .contains("1-for-10")
        );
        assert_eq!(price_warning(&trade("BUY 1 A 20"), 19.5, 20.5), None);
        assert!(
            price_warning(&trade("BUY 1 A 26"), 19.5, 20.5)
                .unwrap()
                .contains("outside")
        );
    }

    #[test]
    fn the_book_keeps_trades_and_refuses_ones_that_do_not_add_up() {
        let dir = std::env::temp_dir().join(format!("rominals-book-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let open = || Book::new(db::open(&dir.join("news.db")).unwrap());
        let book = open();
        book.record(&trade("BUY 10 A 5 2026-01-02")).unwrap();
        book.record(&trade("SELL 4 A 6 2026-01-03")).unwrap();
        assert!(book.record(&trade("SELL 7 A 6")).is_err());
        // Sold before it was bought.
        assert!(book.record(&trade("SELL 1 A 6 2026-01-01")).is_err());
        let saved = open().trades().unwrap();
        assert_eq!(saved.len(), 2);
        assert!(book.remove(saved[0].id).is_err());
        book.remove(saved[1].id).unwrap();
        assert_eq!(open().trades().unwrap().len(), 1);
    }
}
