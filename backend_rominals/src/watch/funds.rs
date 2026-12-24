//! Funds on the watchlist. They rarely have news of their own, so a move is
//! explained by the holdings behind it, and leveraged funds get a wider limit.

use super::cause::{self, Cause, News, Shift};
use super::{PARALLEL_QUOTES, StockMove, watch_quote};
use crate::alerts::significance::ai_company;
use crate::api::google_news::{run_parallel, short_company_name};
use crate::api::yahoo::{CandleRange, fetch_quote_snapshot};
use chrono::Utc;

/// Holdings whose news is searched, biggest move first.
const SEARCHED: usize = 3;
const SHOWN: usize = 4;
/// Older prices are from an earlier day, such as before a Korean holiday.
const MAX_AGE_SECONDS: i64 = 24 * 60 * 60;

pub(super) struct Fund {
    ticker: &'static str,
    /// How many times the day's move of its index it aims for.
    pub(super) leverage: f64,
    /// Main holdings, as Yahoo tickers. Weights change too often to keep, so
    /// what counts is which of these moved.
    holdings: &'static [&'static str],
}

/// Holdings as published in the second half of 2026; DRAM's from April.
const FUNDS: [Fund; 4] = [
    Fund {
        ticker: "SOXL",
        leverage: 3.0,
        holdings: &["MU", "AMD", "NVDA", "AVGO", "MRVL", "INTC", "AMAT", "LRCX"],
    },
    Fund {
        ticker: "TQQQ",
        leverage: 3.0,
        holdings: &[
            "AAPL", "NVDA", "MSFT", "GOOGL", "AMZN", "AVGO", "MU", "META", "TSLA", "AMD",
        ],
    },
    Fund {
        ticker: "DRAM",
        leverage: 1.0,
        holdings: &["MU", "000660.KS", "005930.KS", "SNDK"],
    },
    Fund {
        ticker: "CHPX",
        leverage: 1.0,
        holdings: &["MU", "TSM", "NVDA", "AVGO", "AMD", "ASML"],
    },
];

pub(super) fn find(ticker: &str) -> Option<&'static Fund> {
    FUNDS.iter().find(|fund| fund.ticker == ticker)
}

struct Holding {
    ticker: &'static str,
    name: Option<String>,
    change_pct: f64,
}

impl Holding {
    /// `MU -8.1%`. Korean tickers are numbers, so those go by name.
    fn label(&self) -> String {
        let name = match &self.name {
            Some(name) if self.ticker.starts_with(|c: char| c.is_ascii_digit()) => {
                short_company_name(name)
            }
            _ => self.ticker.to_string(),
        };
        format!("{name} {:+.1}%", self.change_pct)
    }
}

/// The holdings that moved the fund's way at least as much as its index did,
/// biggest move first.
fn drivers(fund_change: f64, leverage: f64, mut holdings: Vec<Holding>) -> Vec<Holding> {
    let least = fund_change.abs() / leverage;
    holdings.retain(|holding| {
        holding.change_pct.signum() == fund_change.signum() && holding.change_pct.abs() >= least
    });
    holdings.sort_by(|left, right| right.change_pct.abs().total_cmp(&left.change_pct.abs()));
    holdings
}

/// The holdings behind a fund's move, as text, and the news behind them.
pub(super) fn explain(
    fund: &Fund,
    stock_move: &StockMove,
) -> (Option<String>, Result<Option<Cause>, String>) {
    let now = Utc::now().timestamp();
    let holdings = run_parallel(PARALLEL_QUOTES, fund.holdings.len(), |index| {
        let ticker = fund.holdings[index];
        let snapshot = fetch_quote_snapshot(ticker, CandleRange::Day).ok()?;
        if now - snapshot.candles.last()?.timestamp > MAX_AGE_SECONDS {
            return None;
        }
        Some(Holding {
            ticker,
            change_pct: watch_quote(&snapshot)?.change_pct,
            name: ai_company(ticker)
                .map(str::to_string)
                .or(snapshot.meta.long_name)
                .or(snapshot.meta.short_name),
        })
    });
    let drivers = drivers(
        stock_move.change_pct,
        fund.leverage,
        holdings.into_iter().flatten().collect(),
    );
    let labels: Vec<String> = drivers.iter().take(SHOWN).map(Holding::label).collect();
    let shown = (!labels.is_empty()).then(|| labels.join(", "));

    let mut news = News::default();
    for holding in drivers.iter().take(SEARCHED) {
        let shift = Shift {
            ticker: holding.ticker.to_string(),
            name: holding.name.clone(),
            percent: holding.change_pct,
            from: cause::previous_close_time(stock_move.open_at),
            until: now,
            anchor: stock_move.at,
            span: "since yesterday's close".to_string(),
        };
        let stories = news.stories(&shift, true);
        match cause::find(&shift, stories) {
            Ok(Some(mut cause)) => {
                cause.reason = format!("{}: {}", holding.label(), cause.reason);
                return (shown, Ok(Some(cause)));
            }
            Ok(None) => {}
            Err(err) => return (shown, Err(err)),
        }
    }
    (shown, Ok(None))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn holding(ticker: &'static str, change_pct: f64) -> Holding {
        Holding {
            ticker,
            name: Some("SK hynix Inc.".to_string()),
            change_pct,
        }
    }

    #[test]
    fn drivers_moved_the_same_way_at_least_as_much_as_the_index() {
        let holdings = vec![
            holding("NVDA", -4.9),
            holding("AMD", 7.0),
            holding("MU", -5.1),
            holding("000660.KS", -9.0),
        ];
        // -15% at three times is -5% for the index.
        let labels: Vec<String> = drivers(-15.0, 3.0, holdings)
            .iter()
            .map(Holding::label)
            .collect();
        assert_eq!(labels, ["SK hynix -9.0%", "MU -5.1%"]);
    }

    /// Explains the funds' moves so far today, however small:
    /// `cargo test live_funds -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs the network and the local model"]
    fn live_funds() {
        for fund in &FUNDS {
            let snapshot = fetch_quote_snapshot(fund.ticker, CandleRange::Day).unwrap();
            let mut stock_move = StockMove {
                change_pct: watch_quote(&snapshot).unwrap().change_pct,
                at: snapshot.candles.last().unwrap().timestamp,
                open_at: snapshot.candles[0].timestamp,
                ..super::super::tests::sample(fund.ticker)
            };
            let (holdings, cause) = explain(fund, &stock_move);
            stock_move.holdings = holdings;
            stock_move.cause = cause.unwrap();
            println!("--\n{}", stock_move.message());
        }
    }
}
