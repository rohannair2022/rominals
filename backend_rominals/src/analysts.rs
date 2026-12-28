//! Wall Street ratings: one FMP call an hour, six months of saved ratings,
//! and a flag on the buys worth a look. The free plan gives the ten newest
//! rows of a feed, so this is a sample of the day's ratings, not all of them.
//!
//! The calls take turns between the ratings and the price target feed. Both
//! link to the story they come from, which is how two halves are joined.

use crate::api::fmp;
use crate::api::news_store::state_dir;
use crate::api::openclaw::{OpenClawSender, SendOutcome};
use crate::env::{env_value, parse_env_bool};
use crate::forecast::{TARGET_DAYS, Target};
use crate::watch::load_list;
use chrono::{DateTime, Local, TimeZone, Utc};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::thread;
use std::time::Duration;

const HOUR: i64 = 60 * 60;
const DAY: i64 = 24 * HOUR;
/// One call an hour, across restarts and copies of Rominals.
const CALL_EVERY: i64 = HOUR;
const KEEP: i64 = 183 * DAY;
/// Other firms' ratings this recent count for or against a buy.
const RECENT: i64 = 30 * DAY;
/// Flagged buys stay on top of the list this long.
const ON_TOP: i64 = 7 * DAY;
/// Older ratings are shown but not sent, and a stock is sent once in this time.
const SEND_WITHIN: i64 = DAY;
const CHECK: Duration = Duration::from_secs(30);

const FEEDS: [&str; 2] = [
    "grades-latest-news?page=0&limit=10",
    "price-target-latest-news?page=0&limit=10",
];

/// Points needed for a flag.
const FLAG_SCORE: i32 = 3;
const MIN_PRICE: f64 = 5.0;
/// A usual target is 10-20% up. One that doubles the price is mostly found
/// on speculative stocks, so it says little.
const GOOD_UPSIDE: std::ops::RangeInclusive<f64> = 25.0..=100.0;
const MANY_FIRMS: usize = 3;

const LARGE_FIRMS: [&str; 16] = [
    "goldman",
    "morgan stanley",
    "jp morgan",
    "jpmorgan",
    "bank of america",
    "bofa",
    "b of a",
    "citi",
    "ubs",
    "barclays",
    "wells fargo",
    "deutsche",
    "jefferies",
    "evercore",
    "bernstein",
    "rbc",
];

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS analyst_ratings (
    symbol TEXT NOT NULL,
    url TEXT NOT NULL,           -- of the story; the headline if it has none
    at INTEGER NOT NULL,
    firm TEXT,
    grade TEXT,
    previous TEXT,
    action TEXT,
    target REAL,
    price REAL,                  -- when it was published
    title TEXT NOT NULL,
    source TEXT NOT NULL,
    sending INTEGER NOT NULL DEFAULT 0,   -- 1: waiting, 2: sent or left out
    PRIMARY KEY (symbol, url)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS analyst_ratings_time ON analyst_ratings (at);
CREATE TABLE IF NOT EXISTS analyst_calls (
    id INTEGER PRIMARY KEY CHECK (id = 0),
    calls INTEGER NOT NULL,
    called_at INTEGER NOT NULL,
    problem TEXT
);
";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Side {
    Buy,
    Hold,
    Sell,
}

/// Firms use their own words for the same three ratings.
pub(crate) fn side(grade: &str) -> Side {
    let grade = grade.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| grade.contains(word));
    if has(&["sell", "underperform", "underweight", "reduce", "negative"]) {
        Side::Sell
    } else if has(&[
        "buy",
        "outperform",
        "overweight",
        "positive",
        "accumulate",
        "top pick",
    ]) || grade == "add"
    {
        Side::Buy
    } else {
        Side::Hold
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Rating {
    pub(crate) symbol: String,
    pub(crate) url: String,
    pub(crate) at: i64,
    pub(crate) firm: Option<String>,
    pub(crate) grade: Option<String>,
    pub(crate) previous: Option<String>,
    /// `upgrade`, `downgrade`, `start` or `keep`.
    pub(crate) action: Option<String>,
    pub(crate) target: Option<f64>,
    pub(crate) price: Option<f64>,
    pub(crate) title: String,
    pub(crate) source: String,
    /// Why it is a buy worth a look. Empty when it is not flagged.
    pub(crate) reasons: Vec<String>,
}

impl Rating {
    /// From a row of either feed.
    fn from_row(row: &Value) -> Option<Self> {
        let text = |key: &str| {
            row[key]
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_string)
        };
        let number = |key: &str| row[key].as_f64().filter(|number| *number > 0.0);
        let title = text("newsTitle")?;
        let (said_action, said_grade) = rating_in(&title);
        let grade = text("newGrade").or(said_grade);
        let action = match text("action").as_deref() {
            Some("upgrade") => Some("upgrade"),
            Some("downgrade") => Some("downgrade"),
            Some("initialise" | "initialize" | "init") => Some("start"),
            Some(_) => Some("keep"),
            None => said_action,
        };
        Some(Self {
            symbol: text("symbol")?.to_uppercase(),
            url: text("newsURL").unwrap_or_else(|| title.clone()),
            at: DateTime::parse_from_rfc3339(row["publishedDate"].as_str()?)
                .ok()?
                .timestamp(),
            firm: text("gradingCompany").or_else(|| text("analystCompany")),
            grade,
            previous: text("previousGrade"),
            action: action.map(str::to_string),
            target: number("priceTarget").or_else(|| target_in(&title)),
            price: number("priceWhenPosted"),
            title,
            source: text("newsPublisher").unwrap_or_default(),
            reasons: Vec::new(),
        })
    }

    pub(crate) fn side(&self) -> Option<Side> {
        self.grade.as_deref().map(side)
    }

    /// From the price when it was published to the target, in percent.
    pub(crate) fn upside(&self) -> Option<f64> {
        Some((self.target? / self.price? - 1.0) * 100.0)
    }

    pub(crate) fn flagged(&self) -> bool {
        !self.reasons.is_empty()
    }

    /// What the firm did, in a few words.
    pub(crate) fn what(&self) -> String {
        let grade = self.grade.as_deref().unwrap_or("rating not given");
        match (self.action.as_deref(), &self.previous) {
            (Some("upgrade"), Some(previous)) => format!("up from {previous} to {grade}"),
            (Some("upgrade"), None) => format!("up to {grade}"),
            (Some("downgrade"), Some(previous)) => format!("down from {previous} to {grade}"),
            (Some("downgrade"), None) => format!("down to {grade}"),
            (Some("start"), _) => format!("starts at {grade}"),
            _ => grade.to_string(),
        }
    }

    fn message(&self) -> String {
        let mut lines = vec![format!(
            "*{}* {}: {}",
            self.symbol,
            self.firm.as_deref().unwrap_or("Unknown firm"),
            self.what()
        )];
        if let (Some(target), Some(price), Some(upside)) = (self.target, self.price, self.upside())
        {
            lines.push(format!(
                "Target {target:.2}, {upside:+.0}% from {price:.2} when published"
            ));
        }
        lines.push(format!("Why flagged: {}", self.reasons.join("; ")));
        if self.url.starts_with("http") {
            lines.push(self.url.clone());
        }
        lines.join("\n")
    }

    /// Points for a buy, with what earned them. `others` are the ratings of
    /// the same stock.
    fn judge(&self, others: &[&Rating], watched: bool) -> Vec<String> {
        let affordable = self.price.is_none_or(|price| price >= MIN_PRICE);
        if self.side() != Some(Side::Buy)
            || self.action.as_deref() == Some("downgrade")
            || !affordable
        {
            return Vec::new();
        }
        let mut score = 0;
        let mut reasons = Vec::new();
        let mut add = |points: i32, reason: String| {
            score += points;
            reasons.push(reason);
        };
        match self.action.as_deref() {
            Some("upgrade") => add(3, "upgraded to a buy".to_string()),
            Some("start") => add(2, "new coverage with a buy".to_string()),
            _ => {}
        }
        if self.title.contains("PT Raised") {
            add(1, "price target raised".to_string());
        }
        if let Some(upside) = self.upside().filter(|up| GOOD_UPSIDE.contains(up)) {
            add(1, format!("target is {upside:.0}% above the price"));
        }
        if let Some(firm) = &self.firm {
            let name = firm.to_lowercase();
            if LARGE_FIRMS.iter().any(|large| name.starts_with(large)) {
                add(1, format!("{firm} is a large firm"));
            }
        }
        // Only what was known when this one came out.
        let recent = || {
            others
                .iter()
                .filter(|other| other.at <= self.at && self.at - other.at <= RECENT)
        };
        let firms: HashSet<&str> = recent()
            .filter(|other| other.side() == Some(Side::Buy))
            .filter_map(|other| other.firm.as_deref())
            .collect();
        if firms.len() >= MANY_FIRMS {
            add(2, format!("{} firms said buy in 30 days", firms.len()));
        }
        if watched {
            add(1, "on your watchlist".to_string());
        }
        if recent().any(|other| other.action.as_deref() == Some("downgrade")) {
            score -= 2;
            reasons.push("but another firm downgraded it in 30 days".to_string());
        }
        if score >= FLAG_SCORE {
            reasons
        } else {
            Vec::new()
        }
    }
}

/// `$21` in "PT Raised to $21 at Roth".
fn target_in(title: &str) -> Option<f64> {
    let (_, rest) = title.split_once("PT ")?;
    let (_, rest) = rest.split_once('$')?;
    let number: String = rest
        .chars()
        .take_while(|letter| letter.is_ascii_digit() || matches!(letter, '.' | ','))
        .filter(|letter| *letter != ',')
        .collect();
    number.trim_end_matches('.').parse().ok()
}

/// What a headline like "Leerink Reiterates Outperform Rating on Abivax" says.
fn rating_in(title: &str) -> (Option<&'static str>, Option<String>) {
    const GRADES: [&str; 23] = [
        "Strong Buy",
        "Market Outperform",
        "Sector Outperform",
        "Market Perform",
        "Sector Perform",
        "Peer Perform",
        "Equal Weight",
        "Equalweight",
        "Equal-Weight",
        "Sector Weight",
        "Outperform",
        "Underperform",
        "Overweight",
        "Underweight",
        "In-Line",
        "Accumulate",
        "Neutral",
        "Perform",
        "Positive",
        "Negative",
        "Reduce",
        "Hold",
        "Buy",
    ];
    // The rating follows these words; company names come in between.
    let kinds = [
        (" Reiterates ", "", "keep"),
        (" Starts ", " at ", "start"),
        (" Initiates ", " at ", "start"),
        (" Upgrades ", " to ", "upgrade"),
        (" Downgrades ", " to ", "downgrade"),
    ];
    for (verb, before, action) in kinds {
        let Some((_, rest)) = title.split_once(verb) else {
            continue;
        };
        let rest = match before {
            "" => rest,
            _ => rest.rsplit_once(before).map_or("", |(_, rest)| rest),
        };
        let grade = GRADES
            .iter()
            .chain(&["Sell"])
            .find(|grade| rest.starts_with(**grade));
        return (Some(action), grade.map(|grade| grade.to_string()));
    }
    (None, None)
}

/// Flags the buys and puts the recent ones first, then the newest.
fn arrange(mut ratings: Vec<Rating>, watchlist: &[String], now: i64) -> Vec<Rating> {
    let reasons: Vec<Vec<String>> = {
        let mut by_symbol: HashMap<&str, Vec<&Rating>> = HashMap::new();
        for rating in &ratings {
            by_symbol.entry(&rating.symbol).or_default().push(rating);
        }
        ratings
            .iter()
            .map(|rating| {
                let watched = watchlist.contains(&rating.symbol);
                rating.judge(&by_symbol[rating.symbol.as_str()], watched)
            })
            .collect()
    };
    for (rating, reasons) in ratings.iter_mut().zip(reasons) {
        rating.reasons = reasons;
    }
    ratings.sort_by_key(|rating| {
        let on_top = rating.flagged() && now - rating.at <= ON_TOP;
        (!on_top, -rating.at)
    });
    ratings
}

pub(crate) fn on_top(rating: &Rating, now: i64) -> bool {
    rating.flagged() && now - rating.at <= ON_TOP
}

/// The state of the hourly call.
#[derive(Clone, Debug, Default, PartialEq)]
struct Calls {
    count: i64,
    at: i64,
    problem: Option<String>,
}

/// The saved ratings of one stock, or none when they can't be read.
pub(crate) fn saved(symbol: &str) -> Vec<Rating> {
    let mut ratings = RatingStore::open_default()
        .and_then(|store| store.all())
        .unwrap_or_default();
    ratings.retain(|rating| rating.symbol == symbol);
    ratings
}

/// The newest target of each firm, for stocks without a consensus. `ratings`
/// are of one stock.
pub(crate) fn recent_target(ratings: &[Rating], now: i64) -> Option<Target> {
    let mut newest: HashMap<String, (i64, f64)> = HashMap::new();
    for rating in ratings {
        let (Some(firm), Some(target)) = (&rating.firm, rating.target) else {
            continue;
        };
        if now - rating.at > TARGET_DAYS * DAY {
            continue;
        }
        let kept = newest
            .entry(firm.to_lowercase())
            .or_insert((rating.at, target));
        if rating.at > kept.0 {
            *kept = (rating.at, target);
        }
    }
    let mut targets: Vec<f64> = newest.into_values().map(|(_, target)| target).collect();
    targets.sort_by(f64::total_cmp);
    let count = targets.len();
    Some(Target {
        low: *targets.first()?,
        high: *targets.last()?,
        average: targets.iter().sum::<f64>() / count as f64,
        median: (targets[(count - 1) / 2] + targets[count / 2]) / 2.0,
        firms: Some(count),
    })
}

struct RatingStore {
    db: Connection,
}

impl RatingStore {
    fn open_default() -> rusqlite::Result<Self> {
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

    fn calls(&self) -> rusqlite::Result<Calls> {
        Ok(self
            .db
            .query_row(
                "SELECT calls, called_at, problem FROM analyst_calls",
                [],
                |row| {
                    Ok(Calls {
                        count: row.get(0)?,
                        at: row.get(1)?,
                        problem: row.get(2)?,
                    })
                },
            )
            .optional()?
            .unwrap_or_default())
    }

    /// The feed whose turn it is, or `None` until an hour after the last
    /// call. It is counted before it is made, and a failed one counts too.
    fn claim_call(&mut self, now: i64) -> rusqlite::Result<Option<&'static str>> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT OR IGNORE INTO analyst_calls (id, calls, called_at) VALUES (0, 0, 0)",
            [],
        )?;
        let calls: Option<i64> = tx
            .query_row(
                "UPDATE analyst_calls SET calls = calls + 1, called_at = ?1
                 WHERE called_at <= ?2 RETURNING calls",
                params![now, now - CALL_EVERY],
                |row| row.get(0),
            )
            .optional()?;
        tx.commit()?;
        Ok(calls.map(|calls| FEEDS[(calls - 1) as usize % FEEDS.len()]))
    }

    fn set_problem(&self, problem: Option<&str>) -> rusqlite::Result<()> {
        self.db
            .execute("UPDATE analyst_calls SET problem = ?1", [problem])?;
        Ok(())
    }

    /// Adds new ratings, fills in what the other feed left out, and drops
    /// those older than six months.
    fn save(&mut self, ratings: &[Rating], now: i64) -> rusqlite::Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for rating in ratings {
            // `previous` only comes with the ratings feed, which knows the
            // firm and action best.
            tx.execute(
                "INSERT INTO analyst_ratings
                 (symbol, url, at, firm, grade, previous, action, target, price, title, source)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT (symbol, url) DO UPDATE SET
                 firm = COALESCE(firm, excluded.firm),
                 grade = COALESCE(grade, excluded.grade),
                 previous = COALESCE(previous, excluded.previous),
                 action = COALESCE(action, excluded.action),
                 target = COALESCE(target, excluded.target),
                 price = COALESCE(price, excluded.price)",
                params![
                    rating.symbol,
                    rating.url,
                    rating.at,
                    rating.firm,
                    rating.grade,
                    rating.previous,
                    rating.action,
                    rating.target,
                    rating.price,
                    rating.title,
                    rating.source
                ],
            )?;
        }
        tx.execute("DELETE FROM analyst_ratings WHERE at < ?1", [now - KEEP])?;
        tx.commit()
    }

    fn all(&self) -> rusqlite::Result<Vec<Rating>> {
        self.db
            .prepare(
                "SELECT symbol, url, at, firm, grade, previous, action, target, price, title,
                 source FROM analyst_ratings",
            )?
            .query_map([], |row| {
                Ok(Rating {
                    symbol: row.get(0)?,
                    url: row.get(1)?,
                    at: row.get(2)?,
                    firm: row.get(3)?,
                    grade: row.get(4)?,
                    previous: row.get(5)?,
                    action: row.get(6)?,
                    target: row.get(7)?,
                    price: row.get(8)?,
                    title: row.get(9)?,
                    source: row.get(10)?,
                    reasons: Vec::new(),
                })
            })?
            .collect()
    }

    /// Queues the new flagged buys for WhatsApp. On the `first` call they are
    /// only marked, as nobody was waiting for them.
    fn queue(&mut self, ratings: &[Rating], first: bool, now: i64) -> rusqlite::Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for rating in ratings
            .iter()
            .filter(|rating| rating.flagged() && now - rating.at <= SEND_WITHIN)
        {
            let told: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM analyst_ratings
                 WHERE symbol = ?1 AND url <> ?2 AND sending > 0 AND at > ?3)",
                params![rating.symbol, rating.url, now - SEND_WITHIN],
                |row| row.get(0),
            )?;
            tx.execute(
                "UPDATE analyst_ratings SET sending = ?3
                 WHERE symbol = ?1 AND url = ?2 AND sending = 0",
                params![rating.symbol, rating.url, if first || told { 2 } else { 1 }],
            )?;
        }
        tx.commit()
    }

    fn any_waiting(&self, now: i64) -> rusqlite::Result<bool> {
        self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM analyst_ratings WHERE sending = 1 AND at > ?1)",
            [now - SEND_WITHIN],
            |row| row.get(0),
        )
    }

    /// Takes a waiting rating for sending. False if it isn't waiting, or
    /// another copy of Rominals took it.
    fn take(&self, rating: &Rating) -> rusqlite::Result<bool> {
        let changed = self.db.execute(
            "UPDATE analyst_ratings SET sending = 2
             WHERE symbol = ?1 AND url = ?2 AND sending = 1",
            params![rating.symbol, rating.url],
        )?;
        Ok(changed == 1)
    }
}

/// What the tab shows.
pub(crate) struct Update {
    pub(crate) ratings: Vec<Rating>,
    pub(crate) status: Result<String, String>,
}

/// Whether flagged buys go to WhatsApp as well as on screen.
pub(crate) fn sending_enabled() -> bool {
    env_value("ROMINALS_WHATSAPP_GROUP_JID").is_some()
        && env_value("ROMINALS_ANALYST_ALERTS")
            .and_then(|raw| parse_env_bool(&raw))
            .unwrap_or(true)
}

fn status(calls: &Calls) -> Result<String, String> {
    let time = |at: i64| {
        Local
            .timestamp_opt(at, 0)
            .single()
            .map_or_else(String::new, |time| time.format("%H:%M").to_string())
    };
    let next = time(calls.at + CALL_EVERY);
    match &calls.problem {
        Some(problem) => Err(format!("{problem}. Next try {next}")),
        None => Ok(format!("CHECKED {}  NEXT {next}", time(calls.at))),
    }
}

/// Makes the hourly call until `on_update` returns false. Give it a thread of
/// its own. Saved ratings are shown at once.
pub(crate) fn run(
    send: bool,
    log: impl Fn(&str),
    on_update: impl Fn(Update) -> bool,
) -> rusqlite::Result<()> {
    let mut store = RatingStore::open_default()?;
    let mut shown: Option<(Calls, Vec<String>)> = None;
    let mut reported = String::new();
    loop {
        let now = Utc::now().timestamp();
        if fmp::enabled()
            && let Some(feed) = store.claim_call(now)?
        {
            let first = store.calls()?.count == 1;
            let problem = match fmp::fetch_uncached(feed) {
                Ok(rows) => {
                    let ratings: Vec<Rating> = rows.iter().filter_map(Rating::from_row).collect();
                    store.save(&ratings, now)?;
                    let all = arrange(store.all()?, &load_list(), now);
                    store.queue(&all, first, now)?;
                    log(&format!(
                        "analyst ratings: {} read, {} saved in all",
                        ratings.len(),
                        all.len()
                    ));
                    None
                }
                Err(err) => {
                    log(&format!("analyst ratings failed: {err}"));
                    Some(err)
                }
            };
            store.set_problem(problem.as_deref())?;
        }

        // Another copy of Rominals may have made the call.
        let latest = (store.calls()?, load_list());
        if shown.as_ref() != Some(&latest) {
            let update = Update {
                ratings: arrange(store.all()?, &latest.1, now),
                status: if fmp::enabled() {
                    status(&latest.0)
                } else {
                    Err("Set ROMINALS_FMP_API_KEY to get ratings".to_string())
                },
            };
            if !on_update(update) {
                return Ok(());
            }
            shown = Some(latest);
        }
        if send && store.any_waiting(now)? {
            send_waiting(&store, now, &log, &mut reported)?;
        }
        thread::sleep(CHECK);
    }
}

fn send_waiting(
    store: &RatingStore,
    now: i64,
    log: &impl Fn(&str),
    reported: &mut String,
) -> rusqlite::Result<()> {
    let sender = OpenClawSender::from_env().and_then(|sender| {
        sender.preflight()?;
        Ok(sender)
    });
    let sender = match sender {
        Ok(sender) => sender,
        Err(err) => {
            let err = err.to_string();
            if err != *reported {
                log(&format!("analyst alerts are waiting: {err}"));
                *reported = err;
            }
            return Ok(());
        }
    };
    reported.clear();
    // Marked before sending, so that a crash can't post one twice.
    let mut texts = Vec::new();
    for rating in arrange(store.all()?, &load_list(), now) {
        if rating.flagged() && now - rating.at <= SEND_WITHIN && store.take(&rating)? {
            texts.push(rating.message());
        }
    }
    if texts.is_empty() {
        return Ok(());
    }
    let text = format!("*Analyst buys worth a look*\n\n{}", texts.join("\n\n"));
    match sender.send(&text) {
        SendOutcome::Sent { .. } => log(&format!("sent {} analyst buy(s)", texts.len())),
        SendOutcome::Failed { detail, .. } => log(&format!(
            "analyst send failed, not retried: {}",
            detail.replace('\n', " | ")
        )),
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    pub(crate) const NOW: i64 = 1_798_200_000;

    fn store() -> RatingStore {
        RatingStore::open(Path::new(":memory:")).unwrap()
    }

    pub(crate) fn rating(symbol: &str, firm: &str, action: &str, grade: &str) -> Rating {
        Rating {
            symbol: symbol.to_string(),
            url: format!("https://example.com/{symbol}/{firm}"),
            at: NOW - HOUR,
            firm: Some(firm.to_string()),
            grade: Some(grade.to_string()),
            action: Some(action.to_string()),
            price: Some(100.0),
            title: format!("{firm} on {symbol}"),
            source: "StreetInsider".to_string(),
            ..Rating::default()
        }
    }

    pub(crate) fn arranged(ratings: Vec<Rating>) -> Vec<Rating> {
        arrange(ratings, &[], NOW)
    }

    #[test]
    fn firms_words_become_three_sides() {
        for (grade, expected) in [
            ("Strong Buy", Side::Buy),
            ("Sector Outperform", Side::Buy),
            ("Overweight", Side::Buy),
            ("Market Perform", Side::Hold),
            ("Equal Weight", Side::Hold),
            ("Underperform", Side::Sell),
            ("Underweight", Side::Sell),
        ] {
            assert_eq!(side(grade), expected, "{grade}");
        }
    }

    #[test]
    fn headlines_fill_in_what_a_feed_leaves_out() {
        let read = |title| rating_in(title);
        let grade = |grade: &str| Some(grade.to_string());
        assert_eq!(
            read("Leerink Reiterates Outperform Rating on Disc Medicine (IRON)"),
            (Some("keep"), grade("Outperform"))
        );
        assert_eq!(
            read("Freedom Broker Starts Visteon (VC) at Buy"),
            (Some("start"), grade("Buy"))
        );
        assert_eq!(
            read("UBS Downgrades Going to Market (GTM) to Market Perform"),
            (Some("downgrade"), grade("Market Perform"))
        );
        assert_eq!(read("KB Home (KBH) PT Lowered to $44 at RBC"), (None, None));
        assert_eq!(
            target_in("KB Home (KBH) PT Lowered to $44 at RBC"),
            Some(44.0)
        );
        assert_eq!(
            target_in("X (X) PT Raised to $1,250.50 at UBS"),
            Some(1250.5)
        );
        assert_eq!(target_in("Company raises $44 million"), None);
    }

    #[test]
    fn the_two_feeds_become_one_rating() {
        let url = "https://example.com/1";
        let grade = json!({"symbol": "IRON", "publishedDate": "2026-12-24T12:26:00.000Z",
            "newsURL": url, "newsTitle": "News on Disc Medicine", "newGrade": "Outperform",
            "previousGrade": "Neutral", "gradingCompany": "Leerink Partners",
            "action": "upgrade", "priceWhenPosted": 80.0});
        let target = json!({"symbol": "IRON", "publishedDate": "2026-12-24T12:26:00.000Z",
            "newsURL": url, "newsTitle": "News on Disc Medicine", "priceTarget": 120,
            "analystCompany": "Another Name", "priceWhenPosted": 80.1});
        for rows in [[&grade, &target], [&target, &grade]] {
            let mut store = store();
            for row in rows {
                store.save(&[Rating::from_row(row).unwrap()], NOW).unwrap();
            }
            let all = store.all().unwrap();
            assert_eq!(all.len(), 1);
            assert_eq!(all[0].what(), "up from Neutral to Outperform");
            assert!((all[0].upside().unwrap() - 50.0).abs() < 0.5);
        }
        assert!(Rating::from_row(&json!({"symbol": "IRON"})).is_none());
    }

    #[test]
    fn one_call_an_hour_and_the_feeds_take_turns() {
        let mut store = store();
        assert_eq!(store.claim_call(NOW).unwrap(), Some(FEEDS[0]));
        assert_eq!(store.claim_call(NOW + HOUR - 1).unwrap(), None);
        assert_eq!(store.claim_call(NOW + HOUR).unwrap(), Some(FEEDS[1]));
        assert_eq!(store.claim_call(NOW + HOUR + 1).unwrap(), None);
        assert_eq!(store.claim_call(NOW + 9 * HOUR).unwrap(), Some(FEEDS[0]));
        assert_eq!(store.calls().unwrap().count, 3);
    }

    #[test]
    fn ratings_are_kept_for_six_months() {
        let mut store = store();
        let mut old = rating("OLD", "UBS", "keep", "Buy");
        old.at = NOW - 180 * DAY;
        store.save(&[old], NOW).unwrap();
        assert_eq!(store.all().unwrap().len(), 1);
        store.save(&[], NOW + 4 * DAY).unwrap();
        assert!(store.all().unwrap().is_empty());
    }

    #[test]
    fn only_buys_with_enough_behind_them_are_flagged() {
        let flagged = |rating: Rating| arranged(vec![rating])[0].flagged();
        assert!(flagged(rating("A", "Small Firm", "upgrade", "Buy")));
        assert!(flagged(rating("A", "Goldman Sachs", "start", "Buy")));
        assert!(!flagged(rating("A", "Small Firm", "start", "Buy")));
        assert!(!flagged(rating("A", "Goldman Sachs", "keep", "Buy")));
        assert!(!flagged(rating("A", "Goldman Sachs", "upgrade", "Neutral")));
        // Still a buy, but the news is bad.
        assert!(!flagged(rating("A", "Goldman Sachs", "downgrade", "Buy")));
        let priced = |price, target| Rating {
            price: Some(price),
            target: Some(target),
            ..rating("A", "Small Firm", "start", "Buy")
        };
        assert!(flagged(priced(100.0, 140.0)));
        assert!(!flagged(priced(100.0, 300.0)));
        assert!(!flagged(Rating {
            price: Some(2.0),
            ..rating("A", "Small Firm", "upgrade", "Buy")
        }));
    }

    #[test]
    fn other_firms_count_for_and_against_but_not_later_ones() {
        let start = || rating("A", "Third Firm", "start", "Buy");
        let before = |firm, action, grade| Rating {
            at: NOW - 5 * DAY,
            ..rating("A", firm, action, grade)
        };
        let find = |ratings: Vec<Rating>| {
            arranged(ratings)
                .into_iter()
                .find(|rating| rating.firm.as_deref() == Some("Third Firm"))
                .unwrap()
        };
        let agreed = vec![
            start(),
            before("First", "keep", "Buy"),
            before("Second", "keep", "Overweight"),
        ];
        assert!(find(agreed.clone()).reasons.join(" ").contains("3 firms"));
        let mut disputed = agreed.clone();
        disputed.push(before("Fourth", "downgrade", "Hold"));
        assert!(!find(disputed).flagged());
        let mut later = agreed;
        later[1].at = NOW;
        assert!(!find(later).flagged());
    }

    #[test]
    fn a_flagged_buy_is_sent_once_and_never_from_the_first_call() {
        let mut store = store();
        let first = arranged(vec![rating("A", "Small Firm", "upgrade", "Buy")]);
        store.save(&first, NOW).unwrap();
        store.queue(&first, true, NOW).unwrap();
        assert!(!store.any_waiting(NOW).unwrap());

        let next = arranged(vec![
            // A was seen today already.
            rating("A", "Other Firm", "upgrade", "Buy"),
            rating("B", "Small Firm", "upgrade", "Buy"),
            rating("C", "Small Firm", "keep", "Buy"),
        ]);
        store.save(&next, NOW).unwrap();
        store.queue(&next, false, NOW).unwrap();
        let taken = |store: &RatingStore| -> Vec<String> {
            let all = next.iter().filter(|rating| store.take(rating).unwrap());
            all.map(|rating| rating.symbol.clone()).collect()
        };
        assert_eq!(taken(&store), ["B"]);
        store.queue(&next, false, NOW).unwrap();
        assert!(taken(&store).is_empty());
    }

    #[test]
    fn saved_targets_stand_in_for_a_consensus() {
        let with = |firm: &str, days: i64, target: Option<f64>| Rating {
            at: NOW - days * DAY,
            target,
            ..rating("NUAI", firm, "keep", "Buy")
        };
        let ratings = [
            with("Roth Capital", 4, Some(21.0)),
            with("Roth Capital", 30, Some(9.0)),
            with("Alliance", 4, Some(16.0)),
            with("Too Old", 91, Some(500.0)),
            with("No Target", 1, None),
        ];
        let target = recent_target(&ratings, NOW).unwrap();
        assert_eq!((target.low, target.high), (16.0, 21.0));
        assert_eq!((target.average, target.median), (18.5, 18.5));
        assert_eq!(target.firms_text().unwrap(), "latest of 2 firms, 90 days");
        assert_eq!(recent_target(&ratings[3..], NOW), None);
    }

    #[test]
    fn the_message_says_who_what_and_why() {
        let mut buy = rating("VC", "Freedom Broker", "upgrade", "Buy");
        (buy.previous, buy.target) = (Some("Hold".to_string()), Some(130.0));
        assert_eq!(
            arranged(vec![buy])[0].message(),
            "*VC* Freedom Broker: up from Hold to Buy\n\
             Target 130.00, +30% from 100.00 when published\n\
             Why flagged: upgraded to a buy; target is 30% above the price\n\
             https://example.com/VC/Freedom Broker"
        );
    }
}
