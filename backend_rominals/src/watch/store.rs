//! Moves already reported, in `news.db`, so that a restart or a second copy of
//! Rominals does not report them again.

use super::cause::Cause;
use super::moves::Trigger;
use crate::api::news_store::state_dir;
use chrono::{Local, TimeZone};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;

/// Smaller signals are left out this soon after a stock's last report.
const QUIET_SECONDS: i64 = 60 * 60;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS move_triggers (
    ticker TEXT NOT NULL,
    day TEXT NOT NULL,
    kind TEXT NOT NULL,
    level INTEGER NOT NULL,
    PRIMARY KEY (ticker, day, kind)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS moves (
    id INTEGER PRIMARY KEY,
    ticker TEXT NOT NULL,
    day TEXT NOT NULL,
    at INTEGER NOT NULL,
    waiting INTEGER NOT NULL DEFAULT 0,  -- 1: still to be sent to WhatsApp
    data TEXT NOT NULL                   -- the StockMove, as JSON
);
CREATE INDEX IF NOT EXISTS moves_day ON moves (ticker, day);
";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct StockMove {
    #[serde(default)]
    pub(crate) id: i64,
    pub(crate) ticker: String,
    pub(crate) name: Option<String>,
    /// Trading day, `2026-12-24`.
    pub(crate) day: String,
    pub(crate) at: i64,
    /// When the day's trading began.
    pub(crate) open_at: i64,
    pub(crate) price: f64,
    pub(crate) previous_close: f64,
    pub(crate) change_pct: f64,
    /// The stock's usual daily move before this, in percent.
    #[serde(default)]
    pub(crate) usual_pct: Option<f64>,
    pub(crate) currency: Option<String>,
    /// What set it off, most important first.
    pub(crate) triggers: Vec<String>,
    /// Seen while the market was open. Others are shown but never sent.
    pub(crate) live: bool,
    /// What the indexes were doing.
    pub(crate) market: Option<String>,
    /// For a fund, the main holdings behind the move.
    #[serde(default)]
    pub(crate) holdings: Option<String>,
    /// Whether the news has been searched yet.
    pub(crate) checked: bool,
    pub(crate) problem: Option<String>,
    pub(crate) cause: Option<Cause>,
}

impl StockMove {
    /// The reason in one line.
    pub(crate) fn why(&self) -> String {
        match (&self.cause, &self.problem) {
            (Some(cause), _) => format!("{}: {}", cause.source, cause.headline),
            (None, Some(_)) => "The news could not be checked".to_string(),
            (None, None) if self.checked && self.holdings.is_some() => format!(
                "{}, but no clear news reason found",
                self.holdings.as_deref().unwrap_or_default()
            ),
            (None, None) if self.checked => "No clear news reason found".to_string(),
            (None, None) => "Checking the news...".to_string(),
        }
    }

    /// How the move compares with the stock's usual day.
    pub(crate) fn against_usual(&self) -> Option<String> {
        let usual = self.usual_pct.filter(|usual| *usual > 0.0)?;
        Some(format!(
            "{:.1}x its usual daily move of {usual:.1}%",
            self.change_pct.abs() / usual
        ))
    }

    pub(super) fn message(&self) -> String {
        let mut lines = vec![
            format!(
                "*{} {} {:.1}% today*",
                self.ticker,
                if self.change_pct < 0.0 { "down" } else { "up" },
                self.change_pct.abs()
            ),
            format!(
                "{:.2} {} (last close {:.2})",
                self.price,
                self.currency.as_deref().unwrap_or_default(),
                self.previous_close
            )
            .replace("  ", " "),
        ];
        lines.extend(self.against_usual());
        let signals: Vec<&str> = self
            .triggers
            .iter()
            .map(String::as_str)
            .filter(|text| !text.ends_with("% today"))
            .collect();
        if !signals.is_empty() {
            lines.push(format!("Signals: {}", signals.join("; ")));
        }
        match &self.cause {
            Some(cause) => {
                let time = Local
                    .timestamp_opt(cause.time, 0)
                    .single()
                    .map_or_else(String::new, |time| time.format("%b %d %H:%M").to_string());
                lines.push(format!("Likely why: {}", cause.reason));
                lines.push(format!("{} ({} · {time})", cause.headline, cause.source));
                if !cause.url.is_empty() {
                    lines.push(cause.url.clone());
                }
                if let Some(holdings) = &self.holdings {
                    lines.push(format!("Holdings: {holdings}"));
                }
            }
            None => lines.push(format!("Why: {}", self.why())),
        }
        if let Some(market) = &self.market {
            lines.push(format!("Market: {market}"));
        }
        lines.join("\n")
    }
}

pub(super) struct MoveStore {
    db: Connection,
}

impl MoveStore {
    pub(super) fn open_default() -> rusqlite::Result<Self> {
        let dir = state_dir();
        // Opening the file reports the error if this fails.
        let _ = std::fs::create_dir_all(&dir);
        Self::open(&dir.join("news.db"))
    }

    fn open(path: &Path) -> rusqlite::Result<Self> {
        let db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(10))?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.execute_batch(SCHEMA)?;
        Ok(Self { db })
    }

    /// Saves the move if any of its triggers is new today, with those as its
    /// `triggers`. `None` when all of them were reported before.
    pub(super) fn claim(
        &mut self,
        mut stock_move: StockMove,
        triggers: &[Trigger],
    ) -> rusqlite::Result<Option<StockMove>> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (ticker, day) = (&stock_move.ticker, &stock_move.day);
        let mut new = Vec::new();
        for trigger in triggers {
            let known: Option<i64> = tx
                .query_row(
                    "SELECT level FROM move_triggers WHERE ticker = ?1 AND day = ?2 AND kind = ?3",
                    params![ticker, day, trigger.kind],
                    |row| row.get(0),
                )
                .optional()?;
            if known.is_none_or(|level| trigger.level > level) {
                new.push(trigger);
            }
        }
        let last: Option<i64> = tx.query_row(
            "SELECT MAX(at) FROM moves WHERE ticker = ?1 AND day = ?2",
            params![ticker, day],
            |row| row.get(0),
        )?;
        let quiet = last.is_some_and(|last| stock_move.at - last < QUIET_SECONDS);
        if new.is_empty() || (quiet && !new.iter().any(|trigger| trigger.main)) {
            return Ok(None);
        }
        for trigger in &new {
            tx.execute(
                "INSERT OR REPLACE INTO move_triggers (ticker, day, kind, level)
                 VALUES (?1, ?2, ?3, ?4)",
                params![ticker, day, trigger.kind, trigger.level],
            )?;
        }
        stock_move.triggers = new.iter().map(|trigger| trigger.text.clone()).collect();
        tx.execute(
            "INSERT INTO moves (ticker, day, at, data) VALUES (?1, ?2, ?3, ?4)",
            params![
                stock_move.ticker,
                stock_move.day,
                stock_move.at,
                to_json(&stock_move)
            ],
        )?;
        stock_move.id = tx.last_insert_rowid();
        tx.commit()?;
        Ok(Some(stock_move))
    }

    /// Saves what was found out about a move and, with `queue`, has it sent.
    pub(super) fn update(&self, stock_move: &StockMove, queue: bool) -> rusqlite::Result<()> {
        self.db.execute(
            "UPDATE moves SET data = ?1, waiting = MAX(waiting, ?2) WHERE id = ?3",
            params![to_json(stock_move), queue, stock_move.id],
        )?;
        Ok(())
    }

    /// The stock's newest move of that day.
    pub(super) fn latest(&self, ticker: &str, day: &str) -> rusqlite::Result<Option<StockMove>> {
        Ok(self
            .select(
                "ticker = ?1 AND day = ?2 ORDER BY id DESC LIMIT 1",
                params![ticker, day],
            )?
            .pop())
    }

    pub(super) fn waiting(&self, since: i64) -> rusqlite::Result<Vec<StockMove>> {
        self.select("waiting = 1 AND at >= ?1 ORDER BY id", params![since])
    }

    pub(super) fn unexplained(&self, since: i64) -> rusqlite::Result<Vec<StockMove>> {
        let mut moves = self.select("at >= ?1 ORDER BY id", params![since])?;
        moves.retain(|stock_move| stock_move.checked && stock_move.cause.is_none());
        Ok(moves)
    }

    /// Takes a waiting move for sending. False if someone else already did.
    pub(super) fn take(&self, id: i64) -> rusqlite::Result<bool> {
        let changed = self.db.execute(
            "UPDATE moves SET waiting = 0 WHERE id = ?1 AND waiting = 1",
            [id],
        )?;
        Ok(changed == 1)
    }

    fn select(
        &self,
        rest: &str,
        values: impl rusqlite::Params,
    ) -> rusqlite::Result<Vec<StockMove>> {
        let rows: Vec<(i64, String)> = self
            .db
            .prepare(&format!("SELECT id, data FROM moves WHERE {rest}"))?
            .query_map(values, |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, data)| {
                let stock_move: StockMove = serde_json::from_str(&data).ok()?;
                Some(StockMove { id, ..stock_move })
            })
            .collect())
    }
}

fn to_json(stock_move: &StockMove) -> String {
    serde_json::to_string(stock_move).unwrap_or_default()
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(crate) fn sample(ticker: &str) -> StockMove {
        StockMove {
            id: 0,
            ticker: ticker.to_string(),
            name: Some("NVIDIA Corporation".to_string()),
            day: "2026-12-24".to_string(),
            at: 1_798_130_000,
            open_at: 1_798_122_600,
            price: 93.8,
            previous_close: 100.0,
            change_pct: -6.2,
            usual_pct: None,
            currency: Some("USD".to_string()),
            triggers: vec!["down 6.2% today".to_string()],
            live: true,
            market: Some("S&P 500 -1.9%".to_string()),
            holdings: None,
            checked: true,
            problem: None,
            cause: None,
        }
    }

    fn trigger(kind: &str, level: i64, main: bool) -> Trigger {
        Trigger {
            kind: kind.to_string(),
            level,
            main,
            text: format!("{kind} {level}"),
        }
    }

    #[test]
    fn a_move_is_claimed_once_and_again_only_when_it_grows() {
        let mut store = MoveStore::open(Path::new(":memory:")).unwrap();
        let mut claim = |at: i64, triggers: &[Trigger]| {
            let stock_move = StockMove {
                at,
                ..sample("NVDA")
            };
            store
                .claim(stock_move, triggers)
                .unwrap()
                .map(|found| found.triggers)
        };
        let down = |level| trigger("down", level, true);
        let rsi = trigger("rsi low", 1, false);
        assert_eq!(claim(0, &[down(1)]).unwrap(), ["down 1"]);
        assert!(claim(30, &[down(1)]).is_none());
        // Too soon for a smaller signal alone, but it may come along.
        assert!(claim(60, &[down(1), rsi.clone()]).is_none());
        assert_eq!(
            claim(90, &[down(2), rsi.clone()]).unwrap(),
            ["down 2", "rsi low 1"]
        );
        // Back to a smaller move.
        assert!(claim(9_000, &[down(1), rsi]).is_none());
        let high = trigger("52w low", 1, false);
        assert_eq!(claim(9_000, &[down(1), high]).unwrap(), ["52w low 1"]);
    }

    #[test]
    fn a_waiting_move_is_taken_by_one_sender() {
        let mut store = MoveStore::open(Path::new(":memory:")).unwrap();
        let mut found = store
            .claim(sample("NVDA"), &[trigger("down", 1, true)])
            .unwrap()
            .unwrap();
        assert!(store.waiting(0).unwrap().is_empty());
        found.market = Some("changed".to_string());
        store.update(&found, true).unwrap();
        assert_eq!(store.waiting(0).unwrap(), [found.clone()]);
        assert!(store.waiting(found.at + 1).unwrap().is_empty());
        assert!(store.take(found.id).unwrap());
        assert!(!store.take(found.id).unwrap());
        // A later recheck does not send it again.
        store.update(&found, false).unwrap();
        assert!(store.waiting(0).unwrap().is_empty());
        assert_eq!(store.latest("NVDA", &found.day).unwrap(), Some(found));
    }

    #[test]
    fn messages_give_the_reason_or_say_there_is_none() {
        let mut stock_move = sample("NVDA");
        stock_move.triggers.push("RSI 18, oversold".to_string());
        let text = stock_move.message();
        assert!(text.starts_with("*NVDA down 6.2% today*\n93.80 USD (last close 100.00)"));
        assert!(text.contains("Signals: RSI 18, oversold\nWhy: No clear news reason found"));
        assert!(text.ends_with("Market: S&P 500 -1.9%"));
        stock_move.usual_pct = Some(2.0);
        let text = stock_move.message();
        assert!(text.contains("100.00)\n3.1x its usual daily move of 2.0%\nSignals"));
        stock_move.holdings = Some("MU -8.1%".to_string());
        assert!(stock_move.message().contains("Why: MU -8.1%, but no clear"));
        stock_move.cause = Some(Cause {
            headline: "US bans chip sales".to_string(),
            source: "Reuters".to_string(),
            url: "https://x".to_string(),
            time: 1_798_129_000,
            reason: "Lost sales".to_string(),
        });
        let text = stock_move.message();
        assert!(text.contains("Likely why: Lost sales\nUS bans chip sales (Reuters"));
        assert!(text.contains("https://x\nHoldings: MU -8.1%\nMarket"));
    }
}
