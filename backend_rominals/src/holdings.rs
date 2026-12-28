//! What the Portfolio tab shows: the positions at today's prices, in Canadian
//! and US dollars, and how they did against SPY.

use crate::api::yahoo::{self, CandleRange, DailyHistory, percent_change};
use crate::exposure::{self, Exposure, WhatIf};
use crate::journal::{self, Draft, Thesis};
use crate::portfolio::{
    Book, Concentration, Flow, Position, Rate, Trade, concentration, money_weighted, positions,
    price_warning, time_weighted, value_history,
};
use chrono::{Days, Local, NaiveDate};
use std::collections::{BTreeSet, HashMap};
use std::sync::mpsc::Receiver;

pub(crate) const CURRENCIES: [&str; 2] = ["CAD", "USD"];
pub(crate) const MARKET: &str = "SPY";
/// A close may stand in for the days after it over a long weekend, no longer.
const OLDEST_CLOSE_DAYS: u64 = 7;

/// A change to the book, asked for with the keys.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Change {
    Record(Trade),
    /// Only works out what the trade would do. Nothing is written.
    Try(Trade),
    Remove(i64),
    Write(Draft),
    /// Closes the open thesis on a stock, with what happened.
    Close {
        ticker: String,
        outcome: String,
    },
    /// The tab was opened: work the numbers out again.
    Look,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Price {
    pub(crate) now: f64,
    pub(crate) day_percent: Option<f64>,
    pub(crate) currency: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Row {
    pub(crate) position: Position,
    /// `None` without a usable price.
    pub(crate) price: Option<Price>,
    /// Part of all holdings; `None` when any of them has no value.
    pub(crate) weight: Option<f64>,
}

/// Everything in one currency, or `None` where a price or a rate is missing.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Total {
    pub(crate) currency: &'static str,
    pub(crate) value: Option<f64>,
    /// At the exchange rates of the days the shares were bought.
    pub(crate) cost: Option<f64>,
    pub(crate) realised: Option<f64>,
    pub(crate) time_weighted: Option<Rate>,
    pub(crate) money_weighted: Result<Rate, &'static str>,
    /// SPY over the days of `time_weighted`, in the same currency.
    pub(crate) market: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Report {
    pub(crate) rows: Vec<Row>,
    pub(crate) totals: Vec<Total>,
    pub(crate) concentration: Option<Concentration>,
    pub(crate) exposure: Result<Exposure, String>,
    pub(crate) what_if: Option<WhatIf>,
    pub(crate) trades: Vec<Trade>,
    pub(crate) problems: Vec<String>,
    /// The last finished day the returns include.
    pub(crate) returns_to: Option<NaiveDate>,
    pub(crate) at: i64,
    pub(crate) today: NaiveDate,
    pub(crate) theses: Vec<Thesis>,
    /// Prices now of the stocks with an open thesis.
    pub(crate) thesis_prices: HashMap<String, f64>,
    /// SPY's closes, oldest first.
    pub(crate) market: Vec<(NaiveDate, f64)>,
}

impl Report {
    /// How SPY moved from the last close before or on `from` to that of `to`.
    pub(crate) fn market_change(&self, from: NaiveDate, to: NaiveDate) -> Option<f64> {
        let on = |day: NaiveDate| {
            let after = self.market.partition_point(|(date, _)| *date <= day);
            let (date, close) = self.market.get(after.checked_sub(1)?)?;
            (*date + Days::new(OLDEST_CLOSE_DAYS) >= day).then_some(*close)
        };
        Some(on(to)? / on(from)? - 1.0)
    }
}

#[derive(Default)]
pub(crate) struct Prices {
    pub(crate) daily: HashMap<String, DailyHistory>,
    pub(crate) now: HashMap<String, Price>,
}

/// Yahoo's name for the price of one `from` in `to`.
fn pair(from: &str, to: &str) -> String {
    format!("{from}{to}=X")
}

impl Prices {
    /// The last close on or before `day`.
    fn close(&self, ticker: &str, day: NaiveDate) -> Option<f64> {
        let bars = &self.daily.get(ticker)?.bars;
        let after = bars.partition_point(|bar| bar.date <= day);
        let bar = bars.get(after.checked_sub(1)?)?;
        (bar.date + Days::new(OLDEST_CLOSE_DAYS) >= day).then_some(bar.candle.close)
    }

    pub(crate) fn rate(&self, from: &str, to: &str, day: NaiveDate) -> Option<f64> {
        if from == to {
            return Some(1.0);
        }
        self.close(&pair(from, to), day)
            .or_else(|| Some(1.0 / self.close(&pair(to, from), day)?))
            .filter(|rate| rate.is_finite() && *rate > 0.0)
    }

    fn rate_now(&self, from: &str, to: &str) -> Option<f64> {
        if from == to {
            return Some(1.0);
        }
        let now = |name: String| self.now.get(&name).map(|price| price.now);
        now(pair(from, to))
            .or_else(|| Some(1.0 / now(pair(to, from))?))
            .filter(|rate| rate.is_finite() && *rate > 0.0)
    }
}

fn total(
    currency: &'static str,
    rows: &[Row],
    trades: &[Trade],
    prices: &Prices,
    today: NaiveDate,
) -> (Total, Option<NaiveDate>) {
    let value: Option<f64> = rows
        .iter()
        .map(|row| {
            let rate = prices.rate_now(&row.position.currency, currency)?;
            Some(row.position.shares * row.price.as_ref()?.now * rate)
        })
        .sum();
    // The same trades as if paid in this currency, each at its day's rate.
    let converted: Option<Vec<Trade>> = trades
        .iter()
        .map(|trade| {
            let rate = prices.rate(&trade.currency, currency, trade.day)?;
            Some(Trade {
                price: trade.price * rate,
                fee: trade.fee * rate,
                ..trade.clone()
            })
        })
        .collect();
    let held = converted.as_ref().and_then(|trades| positions(trades).ok());
    let sum = |of: fn(&Position) -> f64| held.as_ref().map(|held| held.iter().map(of).sum::<f64>());

    let money = match (&converted, value) {
        (Some(trades), Some(value)) => {
            let mut flows: Vec<Flow> = trades
                .iter()
                .map(|trade| Flow {
                    day: trade.day,
                    amount: -(trade.shares * trade.price + trade.fee),
                })
                .collect();
            flows.push(Flow {
                day: today,
                amount: value,
            });
            money_weighted(&flows)
        }
        _ => Err("a price or rate is missing"),
    };

    let first = trades.iter().map(|trade| trade.day).min();
    let market = prices.daily.get(MARKET);
    let days: Vec<NaiveDate> = market
        .iter()
        .flat_map(|history| &history.bars)
        .map(|bar| bar.date)
        .filter(|day| first.is_some_and(|first| *day >= first))
        .collect();
    let covered = first.zip(market.and_then(|history| history.bars.first()));
    let in_reach = covered.is_some_and(|(first, bar)| first >= bar.date);
    let time_weighted = in_reach
        .then(|| {
            value_history(
                trades,
                &days,
                |ticker, day| prices.close(ticker, day),
                |from, day| prices.rate(from, currency, day),
            )
        })
        .flatten()
        .and_then(|values| time_weighted(&values));
    let market = time_weighted.and_then(|_| {
        let (start, end) = (*days.first()?, *days.last()?);
        let opened = market?.bars.iter().find(|bar| bar.date == start)?;
        let from = opened.candle.open * prices.rate("USD", currency, start)?;
        let to = prices.close(MARKET, end)? * prices.rate("USD", currency, end)?;
        Some(to / from - 1.0)
    });
    (
        Total {
            currency,
            value,
            cost: sum(|position| position.cost),
            realised: sum(|position| position.realised),
            time_weighted,
            money_weighted: money,
            market,
        },
        time_weighted.and_then(|_| days.last().copied()),
    )
}

pub(crate) fn report(
    trades: Vec<Trade>,
    prices: &Prices,
    today: NaiveDate,
    at: i64,
) -> Result<Report, String> {
    let mut problems = Vec::new();
    let mut rows: Vec<Row> = positions(&trades)?
        .into_iter()
        .filter(|position| position.shares > 0.0)
        .map(|position| {
            let price = prices.now.get(&position.ticker).cloned();
            let quoted = price.as_ref().and_then(|price| price.currency.clone());
            // London's prices are in pence, GBp, which is not GBP either.
            let price = match quoted {
                Some(quoted) if quoted != position.currency => {
                    problems.push(format!(
                        "{} is quoted in {quoted} but recorded in {}: not valued",
                        position.ticker, position.currency
                    ));
                    None
                }
                None if price.is_some() => {
                    problems.push(format!("{}: Yahoo gives no currency", position.ticker));
                    None
                }
                _ => price,
            };
            if price.is_none() && !prices.now.contains_key(&position.ticker) {
                problems.push(format!("{}: no price now", position.ticker));
            }
            Row {
                position,
                price,
                weight: None,
            }
        })
        .collect();
    for trade in &trades {
        let bar = prices
            .daily
            .get(&trade.ticker)
            .and_then(|history| history.bars.iter().find(|bar| bar.date == trade.day));
        if let Some(bar) = bar {
            problems.extend(price_warning(trade, bar.candle.low, bar.candle.high));
        }
    }

    let worth: Vec<Option<(String, f64)>> = rows
        .iter()
        .map(|row| {
            let rate = prices.rate_now(&row.position.currency, "USD")?;
            let value = row.position.shares * row.price.as_ref()?.now * rate;
            Some((row.position.ticker.clone(), value))
        })
        .collect();
    let all: Option<Vec<(String, f64)>> = worth.into_iter().collect();
    if let Some(all) = &all {
        let sum: f64 = all.iter().map(|(_, value)| value).sum();
        for (row, (_, value)) in rows.iter_mut().zip(all) {
            row.weight = (sum > 0.0).then(|| value / sum);
        }
    }
    let (totals, ends): (Vec<Total>, Vec<Option<NaiveDate>>) = CURRENCIES
        .into_iter()
        .map(|currency| total(currency, &rows, &trades, prices, today))
        .unzip();
    let exposure = exposure::measure(&rows, prices);
    let mut newest_first = trades;
    newest_first.sort_by_key(|trade| std::cmp::Reverse((trade.day, trade.id)));
    Ok(Report {
        rows,
        totals,
        concentration: all.as_deref().and_then(concentration),
        exposure,
        what_if: None,
        trades: newest_first,
        problems,
        returns_to: ends.into_iter().flatten().max(),
        at,
        today,
        theses: Vec::new(),
        thesis_prices: HashMap::new(),
        market: prices
            .daily
            .get(MARKET)
            .map(|history| {
                let closes = history.bars.iter();
                closes.map(|bar| (bar.date, bar.candle.close)).collect()
            })
            .unwrap_or_default(),
    })
}

/// Asks Yahoo for what the trades need: a day's quote for each stock held, and
/// the daily history, which is shared with the rest of the dashboard.
fn fetch(trades: &[Trade], theses: &[Thesis]) -> Prices {
    let mut tickers: BTreeSet<String> = trades.iter().map(|trade| trade.ticker.clone()).collect();
    let mut held: BTreeSet<String> = positions(trades)
        .unwrap_or_default()
        .into_iter()
        .filter(|position| position.shares > 0.0)
        .map(|position| position.ticker)
        .collect();
    let mut rates: BTreeSet<String> = BTreeSet::from([pair("USD", "CAD")]);
    for trade in trades {
        for to in CURRENCIES {
            if !CURRENCIES.contains(&trade.currency.as_str()) {
                rates.insert(pair(&trade.currency, to));
            }
        }
    }
    tickers.insert(MARKET.to_string());
    let open = theses.iter().filter(|thesis| thesis.outcome.is_none());
    held.extend(open.map(|thesis| thesis.draft.ticker.clone()));
    let mut prices = Prices::default();
    for ticker in tickers.iter().chain(&rates) {
        if let Ok(history) = yahoo::fetch_daily_history(ticker) {
            prices.daily.insert(ticker.clone(), history);
        }
    }
    for ticker in held.iter().chain(&rates) {
        let Ok(quote) = yahoo::fetch_quote_snapshot(ticker, CandleRange::Day) else {
            continue;
        };
        let (now, before) = (
            quote.meta.regular_market_price,
            quote.meta.chart_previous_close,
        );
        if let Some(price) = now.filter(|price| *price > 0.0) {
            prices.now.insert(
                ticker.clone(),
                Price {
                    now: price,
                    day_percent: percent_change(now, before),
                    currency: quote.meta.currency,
                },
            );
        }
    }
    prices
}

/// What the holdings' risk would be with one more trade.
fn try_trade(
    trade: &Trade,
    with_it: Vec<Trade>,
    prices: &Prices,
    today: NaiveDate,
    at: i64,
) -> WhatIf {
    WhatIf {
        trade: trade.clone(),
        after: report(with_it, prices, today, at).and_then(|after| after.exposure),
    }
}

/// Keeps the book on a thread of its own: does what it is asked to, and sends a
/// report after each. Ends when either side is gone.
pub(crate) fn run(asked: &Receiver<Change>, send: impl Fn(Result<Report, String>) -> bool) {
    while let Ok(change) = asked.recv() {
        let work = || -> Result<Report, String> {
            let book = Book::open_default().map_err(|err| err.to_string())?;
            let now = Local::now();
            let price_of = |ticker: &str| {
                let quote = yahoo::fetch_quote_snapshot(ticker, CandleRange::Day).ok()?;
                quote.meta.regular_market_price
            };
            match &change {
                Change::Record(trade) => book.record(trade)?,
                Change::Remove(id) => book.remove(*id)?,
                Change::Write(draft) => {
                    journal::write(book.db(), draft, price_of(&draft.ticker), now.timestamp())?
                }
                Change::Close { ticker, outcome } => journal::close(
                    book.db(),
                    ticker,
                    outcome,
                    price_of(ticker),
                    now.timestamp(),
                )?,
                Change::Try(_) | Change::Look => {}
            }
            let trades = book.trades().map_err(|err| err.to_string())?;
            let theses = journal::load(book.db()).map_err(|err| err.to_string())?;
            let mut tried = trades.clone();
            if let Change::Try(trade) = &change {
                tried.push(trade.clone());
            }
            let prices = if tried.is_empty() && theses.is_empty() {
                Prices::default()
            } else {
                fetch(&tried, &theses)
            };
            let (today, at) = (now.date_naive(), now.timestamp());
            let mut report = report(trades, &prices, today, at)?;
            if let Change::Try(trade) = &change {
                report.what_if = Some(try_trade(trade, tried, &prices, today, at));
            }
            report.theses = theses;
            report.thesis_prices = prices
                .now
                .iter()
                .map(|(ticker, price)| (ticker.clone(), price.now))
                .collect();
            Ok(report)
        };
        if !send(work()) {
            return;
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::api::yahoo::{Candle, DailyBar};
    use crate::portfolio::parse_trade;

    fn day(text: &str) -> NaiveDate {
        text.parse().unwrap()
    }

    fn history(from: &str, closes: &[f64]) -> DailyHistory {
        let bars = closes
            .iter()
            .enumerate()
            .map(|(index, close)| DailyBar {
                date: day(from) + Days::new(index as u64),
                candle: Candle {
                    timestamp: 0,
                    open: *close,
                    high: close * 1.01,
                    low: close * 0.99,
                    close: *close,
                    volume: None,
                },
            })
            .collect();
        DailyHistory {
            splits: None,
            bars,
            today: day("2026-12-24"),
        }
    }

    fn price(now: f64, currency: &str) -> Price {
        Price {
            now,
            day_percent: Some(1.0),
            currency: Some(currency.to_string()),
        }
    }

    pub(crate) fn sample_trades() -> Vec<Trade> {
        let today = day("2026-12-24");
        [
            "BUY 10 AAPL 100 2026-12-20",
            "BUY 20 RY.TO 150 2026-12-21",
            "SELL 5 AAPL 120 2026-12-22",
        ]
        .iter()
        .enumerate()
        .map(|(index, text)| Trade {
            id: index as i64 + 1,
            ..parse_trade(text, today).unwrap()
        })
        .collect()
    }

    /// 300 days on which AAPL moves 1.5 times as much as SPY and RY.TO half.
    pub(crate) fn long_prices() -> (Prices, NaiveDate) {
        let path = |times: f64, last: f64| {
            let mut closes = vec![1.0];
            for step in 0..299 {
                let step = f64::from(step);
                let market = 0.01 * (step * 1.7).sin() + 0.006 * (step * 0.31).cos();
                closes.push(closes[closes.len() - 1] * (1.0 + times * market));
            }
            let scale = last / closes[299];
            closes.iter().map(|close| close * scale).collect::<Vec<_>>()
        };
        let mut prices = Prices::default();
        for (ticker, times, last) in [
            ("AAPL", 1.5, 130.0),
            ("RY.TO", 0.5, 156.0),
            ("SPY", 1.0, 515.0),
            ("USDCAD=X", 0.0, 1.5),
        ] {
            let closes = history("2026-02-28", &path(times, last));
            prices.daily.insert(ticker.into(), closes);
        }
        prices.now.insert("AAPL".into(), price(130.0, "USD"));
        prices.now.insert("RY.TO".into(), price(156.0, "CAD"));
        prices.now.insert("USDCAD=X".into(), price(1.5, "CAD"));
        (prices, day("2026-12-24"))
    }

    pub(crate) fn risky_sample() -> Report {
        let (prices, today) = long_prices();
        let mut found = report(sample_trades(), &prices, today, 1_798_120_000).unwrap();
        let trade = parse_trade("BUY 40 AAPL 130", today).unwrap();
        let mut tried = sample_trades();
        tried.push(trade.clone());
        found.what_if = Some(try_trade(&trade, tried, &prices, today, 0));
        found
    }

    #[test]
    fn selling_more_than_is_held_is_refused_when_only_tried() {
        let (prices, today) = long_prices();
        let trade = parse_trade("SELL 50 AAPL 130", today).unwrap();
        let mut tried = sample_trades();
        tried.push(trade.clone());
        assert!(try_trade(&trade, tried, &prices, today, 0).after.is_err());
    }

    pub(crate) fn sample() -> Report {
        let today = day("2026-12-24");
        let trades: Vec<Trade> = [
            "BUY 10 AAPL 100 2026-12-20",
            "BUY 20 RY.TO 150 FEE 10 2026-12-21",
            "SELL 5 AAPL 120 2026-12-22",
        ]
        .iter()
        .enumerate()
        .map(|(index, text)| Trade {
            id: index as i64 + 1,
            ..parse_trade(text, today).unwrap()
        })
        .collect();
        let mut prices = Prices::default();
        let from = "2026-12-20";
        prices
            .daily
            .insert("AAPL".into(), history(from, &[100.0, 110.0, 120.0, 130.0]));
        prices
            .daily
            .insert("RY.TO".into(), history(from, &[150.0, 150.0, 153.0, 156.0]));
        prices
            .daily
            .insert("SPY".into(), history(from, &[500.0, 505.0, 510.0, 515.0]));
        prices
            .daily
            .insert("USDCAD=X".into(), history(from, &[1.4, 1.4, 1.5, 1.5]));
        prices.now.insert("AAPL".into(), price(130.0, "USD"));
        prices.now.insert("RY.TO".into(), price(156.0, "CAD"));
        prices.now.insert("USDCAD=X".into(), price(1.5, "CAD"));
        let mut report = report(trades, &prices, today, 1_798_120_000).unwrap();
        let draft = crate::journal::parse_thesis(crate::journal::EXAMPLE).unwrap();
        // Noon in UTC, so that every time zone but the last few has the 20th.
        let at = day("2026-12-20").and_hms_opt(12, 0, 0).unwrap().and_utc();
        report.theses = vec![
            Thesis {
                id: 2,
                written_at: at.timestamp(),
                price: Some(100.0),
                draft: draft.clone(),
                outcome: None,
            },
            Thesis {
                id: 1,
                written_at: at.timestamp(),
                price: Some(100.0),
                draft,
                outcome: Some(crate::journal::Outcome {
                    text: "Services grew 4%: wrong".to_string(),
                    at: at.timestamp() + 2 * 86_400,
                    price: Some(80.0),
                }),
            },
        ];
        report.thesis_prices.insert("AAPL".to_string(), 130.0);
        report
    }

    fn close(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-9 * b.abs().max(1.0), "{a} is not {b}");
    }

    #[test]
    fn totals_match_a_hand_worked_example_in_both_currencies() {
        let report = sample();
        assert_eq!(report.problems, Vec::<String>::new());
        let cad = &report.totals[0];
        // 5 x 130 x 1.5 + 20 x 156
        close(cad.value.unwrap(), 975.0 + 3120.0);
        // AAPL: half of 10 x 100 x 1.4; RY: 3010.
        close(cad.cost.unwrap(), 700.0 + 3010.0);
        // 5 x 120 x 1.5 less half of 1400.
        close(cad.realised.unwrap(), 200.0);
        // Day 2: AAPL 1400 to 1540, then RY bought for 3010 and worth 3000.
        let d1 = 1540.0 / 1400.0 * (4540.0 / 4550.0);
        let d2 = (10.0 * 120.0 * 1.5 + 3060.0) / 4540.0;
        let d3 = (5.0 * 130.0 * 1.5 + 3120.0) / (5.0 * 120.0 * 1.5 + 3060.0);
        close(cad.time_weighted.unwrap().total, d1 * d2 * d3 - 1.0);
        close(cad.market.unwrap(), 515.0 * 1.5 / (500.0 * 1.4) - 1.0);
        let usd = &report.totals[1];
        close(usd.value.unwrap(), 650.0 + 2080.0);
        close(usd.market.unwrap(), 0.03);
        close(report.rows[0].weight.unwrap(), 650.0 / 2730.0);
        assert_eq!(report.returns_to, Some(day("2026-12-23")));
    }

    #[test]
    fn a_missing_price_leaves_the_total_empty_and_says_so() {
        let trades = vec![parse_trade("BUY 1 A 5 2026-12-20", day("2026-12-24")).unwrap()];
        let report = report(trades, &Prices::default(), day("2026-12-24"), 0).unwrap();
        for total in &report.totals {
            assert_eq!(
                (total.value, total.time_weighted, total.market),
                (None, None, None)
            );
            assert!(total.money_weighted.is_err());
        }
        assert_eq!(report.rows[0].weight, None);
        assert_eq!(report.problems, ["A: no price now"]);
        // Cost needs no price, only a rate: known in US dollars alone.
        assert_eq!(report.totals[0].cost, None);
        assert_eq!(report.totals[1].cost, Some(5.0));
    }

    #[test]
    fn a_price_in_another_currency_is_not_used() {
        let trades = vec![parse_trade("BUY 1 VOD.L 5 GBP 2026-12-20", day("2026-12-24")).unwrap()];
        let mut prices = Prices::default();
        prices.now.insert("VOD.L".into(), price(80.0, "GBp"));
        let report = report(trades, &prices, day("2026-12-24"), 0).unwrap();
        assert_eq!(report.rows[0].price, None);
        assert!(report.problems[0].contains("quoted in GBp"));
    }

    #[test]
    fn an_empty_book_is_an_empty_report() {
        let report = report(Vec::new(), &Prices::default(), day("2026-12-24"), 0).unwrap();
        assert!(report.rows.is_empty() && report.problems.is_empty());
        assert_eq!(report.totals[0].value, Some(0.0));
    }
}
