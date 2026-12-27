//! Alert mode: watches Finnhub news and the RSS feeds, scores each story's impact on the AI
//! cycle, and sends the high scorers, tagged with the companies and sectors
//! they can affect, to a WhatsApp group through OpenClaw.
//!
//! It runs in the background of the dashboard, or on its own with the
//! `alerts` command. The local model server it uses stops with the program.

pub(crate) mod significance;

use crate::api::edgar::is_any_company;
use crate::api::feeds::{self, FeedConfig};
use crate::api::finnhub::FinnhubClient;
use crate::api::google_news::{is_filler, same_headline};
use crate::api::mlx::{ensure_llm_ready, shutdown_mlx_server};
use crate::api::net::Purpose;
use crate::api::news::{NewsItem, fetch_company_news, fetch_market_news};
use crate::api::news_store::{NewsStore, state_dir};
use crate::api::openclaw::{OpenClawSender, SendOutcome};
use crate::env::env_value;
use crate::tui::controls::normalize_ticker;
use chrono::{Local, TimeZone, Utc};
use serde_json::{Value, json};
use significance::{DEFAULT_MIN_SCORE, Rating, Tags};
use std::collections::{HashSet, VecDeque};
use std::error::Error;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::{Duration, Instant};

const DEFAULT_INTERVAL_MINUTES: u64 = 5;
const DEFAULT_MAX_AGE_HOURS: i64 = 6;
const COMPANY_NEWS_LOOKBACK_DAYS: i64 = 2;
const SEEN_CAPACITY: usize = 5000;
/// Sent headlines remembered, so other publishers' versions are skipped.
const RECENT_ALERTS: usize = 50;
const SEND_SPACING: Duration = Duration::from_secs(2);
/// In the dashboard: how often to look for stories its feed thread has saved,
/// and how long to wait when WhatsApp or the model isn't ready.
const BACKGROUND_CHECK: Duration = Duration::from_secs(20);
const RETRY: Duration = Duration::from_secs(60);

struct AlertsConfig {
    watchlist: Vec<String>,
    include_market_news: bool,
    interval: Duration,
    max_age_seconds: i64,
    /// Stories scoring at least this, out of 10, are sent.
    min_score: u8,
    state_dir: PathBuf,
}

pub(crate) fn parse_watchlist(raw: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    raw.split([',', ' ', ';'])
        .filter_map(normalize_ticker)
        .filter(|ticker| seen.insert(ticker.clone()))
        .collect()
}

impl AlertsConfig {
    fn from_env() -> Self {
        let watchlist = env_value("ROMINALS_ALERTS_WATCHLIST")
            .map(|raw| parse_watchlist(&raw))
            .unwrap_or_default();
        let include_market_news = env_value("ROMINALS_ALERTS_MARKET_NEWS")
            .map(|raw| {
                !matches!(
                    raw.to_ascii_lowercase().as_str(),
                    "0" | "false" | "no" | "off"
                )
            })
            .unwrap_or(true);
        let interval_minutes = env_value("ROMINALS_ALERTS_INTERVAL_MINUTES")
            .and_then(|raw| raw.parse::<u64>().ok())
            .filter(|minutes| *minutes > 0)
            .unwrap_or(DEFAULT_INTERVAL_MINUTES);
        let max_age_hours = env_value("ROMINALS_ALERTS_MAX_AGE_HOURS")
            .and_then(|raw| raw.parse::<i64>().ok())
            .filter(|hours| *hours > 0)
            .unwrap_or(DEFAULT_MAX_AGE_HOURS);
        let min_score = env_value("ROMINALS_ALERTS_MIN_SCORE")
            .and_then(|raw| raw.parse::<u8>().ok())
            .filter(|score| (1..=10).contains(score))
            .unwrap_or(DEFAULT_MIN_SCORE);
        Self {
            watchlist,
            include_market_news,
            interval: Duration::from_secs(interval_minutes * 60),
            max_age_seconds: max_age_hours * 3600,
            min_score,
            state_dir: state_dir(),
        }
    }
}

/// News ids already handled, kept on disk so a restart never re-sends.
struct SeenStore {
    path: PathBuf,
    order: VecDeque<i64>,
    ids: HashSet<i64>,
}

impl SeenStore {
    /// Returns the store and whether it existed before.
    fn load(path: PathBuf) -> (Self, bool) {
        let existing: Option<Vec<i64>> = fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|value| serde_json::from_value(value["seen"].clone()).ok());
        let existed = existing.is_some();
        let order: VecDeque<i64> = existing.unwrap_or_default().into();
        let ids = order.iter().copied().collect();
        (Self { path, order, ids }, existed)
    }

    fn contains(&self, id: i64) -> bool {
        self.ids.contains(&id)
    }

    fn insert(&mut self, id: i64) {
        if self.ids.insert(id) {
            self.order.push_back(id);
            while self.order.len() > SEEN_CAPACITY {
                if let Some(old) = self.order.pop_front() {
                    self.ids.remove(&old);
                }
            }
        }
    }

    fn save(&self) -> std::io::Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, json!({"seen": self.order}).to_string())?;
        fs::rename(tmp, &self.path)
    }
}

#[derive(Clone)]
struct Logger {
    path: PathBuf,
    /// Also print each line. Off in the dashboard, which owns the screen.
    print: bool,
}

impl Logger {
    fn log(&self, line: &str) {
        let stamped = format!("{} {line}", Local::now().format("%Y-%m-%d %H:%M:%S"));
        if self.print {
            println!("{stamped}");
        }
        if let Some(parent) = self.path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            let _ = writeln!(file, "{stamped}");
        }
    }
}

fn format_alert(item: &NewsItem, rating: &Rating, tags: &Tags) -> String {
    let when = Utc
        .timestamp_opt(item.time(), 0)
        .single()
        .map(|time| time.with_timezone(&Local).format("%b %d %H:%M").to_string())
        .unwrap_or_default();
    let mut text = format!(
        "*AI cycle impact: {}/10*\n{}\n",
        rating.score, item.headline
    );
    for (label, value) in [
        ("Why it matters", rating.reason.clone()),
        ("Companies", tags.companies.join(", ")),
        ("Sectors", tags.sectors.join(", ")),
    ] {
        if !value.is_empty() {
            text.push_str(&format!("{label}: {value}\n"));
        }
    }
    text.push_str(&format!("{} · {when}", item.source));
    if !item.url.is_empty() {
        text.push_str(&format!("\n{}", item.url));
    }
    text
}

/// For the watchlist in the dashboard, which owns the screen.
pub fn log_to_file(line: &str) {
    Logger {
        path: state_dir().join("alerts.log"),
        print: false,
    }
    .log(line);
}

/// Returns the stories, oldest first, and whether every feed answered.
fn collect_news(
    client: &FinnhubClient,
    config: &AlertsConfig,
    logger: &Logger,
) -> (Vec<NewsItem>, bool) {
    let mut items = Vec::new();
    let mut complete = true;
    if config.include_market_news {
        match fetch_market_news(client) {
            // Finnhub now and then answers with an empty list.
            Ok(found) if found.is_empty() => {
                complete = false;
                logger.log("market news came back empty");
            }
            Ok(found) => items.extend(found),
            Err(err) => {
                complete = false;
                logger.log(&format!("market news fetch failed: {err}"));
            }
        }
    }
    for symbol in &config.watchlist {
        match fetch_company_news(client, symbol, COMPANY_NEWS_LOOKBACK_DAYS) {
            Ok(found) => items.extend(found.into_iter().map(|mut item| {
                if item.related.is_empty() {
                    item.related = symbol.clone();
                }
                item
            })),
            Err(err) => {
                complete = false;
                logger.log(&format!("{symbol} news fetch failed: {err}"));
            }
        }
    }
    let mut unique = HashSet::new();
    items.retain(|item| unique.insert(item.id));
    items.sort_by_key(|item| item.datetime);
    (items, complete)
}

pub fn run_alerts() -> Result<(), Box<dyn Error>> {
    struct ShutdownGuard;
    impl Drop for ShutdownGuard {
        fn drop(&mut self) {
            shutdown_mlx_server();
        }
    }
    let _guard = ShutdownGuard;

    let config = AlertsConfig::from_env();
    let sender = OpenClawSender::from_env()?;
    let client = FinnhubClient::from_env()?.working_for(Purpose::Background);
    let logger = Logger {
        path: config.state_dir.join("alerts.log"),
        print: true,
    };

    log_start(&config, &sender, &logger);
    if !config.include_market_news && config.watchlist.is_empty() {
        return Err(std::io::Error::other(
            "Nothing to watch: set ROMINALS_ALERTS_WATCHLIST or enable ROMINALS_ALERTS_MARKET_NEWS.",
        )
        .into());
    }
    sender.preflight()?;
    ensure_llm_ready(|status| logger.log(status))?;
    logger.log("Press Ctrl+C to stop. The model server stops with this program.");

    // Sent to after every look at the feeds, so new stories don't wait for
    // the next Finnhub check. Keeping `wake` here keeps the channel open.
    let (wake, woken) = mpsc::channel();
    if config.include_market_news {
        watch_feeds(&logger, wake.clone());
    }
    // Dropping `_watchlist` would stop the watchlist.
    let (_watchlist, woken_by) = mpsc::channel();
    let watch_logger = logger.clone();
    thread::spawn(move || {
        let log_logger = watch_logger.clone();
        let log = move |line: &str| log_logger.log(line);
        let send = crate::watch::sending_enabled();
        if let Err(err) = crate::watch::run(woken_by, send, log, |_| true) {
            watch_logger.log(&format!("watchlist stopped: {err}"));
        }
    });
    let ratings_logger = logger.clone();
    thread::spawn(move || {
        let send = crate::analysts::sending_enabled();
        let log = |line: &str| ratings_logger.log(line);
        if let Err(err) = crate::analysts::run(send, log, |_| true) {
            ratings_logger.log(&format!("analyst ratings stopped: {err}"));
        }
    });
    watch(&client, &sender, &config, &logger, |wait| {
        let _ = woken.recv_timeout(wait);
        true
    })
}

fn log_start(config: &AlertsConfig, sender: &OpenClawSender, logger: &Logger) {
    logger.log(&format!(
        "Watching {}{}{} every {} min. Sending stories that score {}/10 or more via {} to {}{}.",
        if config.include_market_news {
            "market news"
        } else {
            ""
        },
        if config.include_market_news && !config.watchlist.is_empty() {
            " + "
        } else {
            ""
        },
        if config.watchlist.is_empty() {
            String::new()
        } else {
            config.watchlist.join(", ")
        },
        config.interval.as_secs() / 60,
        config.min_score,
        sender.describe(),
        sender.target(),
        if sender.dry_run() { " (dry run)" } else { "" },
    ));
}

/// Whether the dashboard should send alerts: a WhatsApp group is set and
/// ROMINALS_ALERTS doesn't turn them off.
pub fn enabled_in_dashboard() -> bool {
    let off = env_value("ROMINALS_ALERTS").is_some_and(|raw| {
        matches!(
            raw.to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        )
    });
    !off && env_value("ROMINALS_WHATSAPP_GROUP_JID").is_some()
}

/// Sends alerts for as long as the dashboard is open; give it a thread of its
/// own. The dashboard polls the feeds and stops the model server, so this does
/// neither. `on_status` gets `Ok` with the state or `Err` with the problem,
/// and returns false once the dashboard is gone.
pub fn run_in_background(on_status: impl Fn(Result<&str, String>) -> bool) {
    let config = AlertsConfig::from_env();
    let logger = Logger {
        path: config.state_dir.join("alerts.log"),
        print: false,
    };
    let mut reported = String::new();
    loop {
        let result = (|| -> Result<(), Box<dyn Error>> {
            let sender = OpenClawSender::from_env()?;
            let client = FinnhubClient::from_env()?.working_for(Purpose::Background);
            sender.preflight()?;
            ensure_llm_ready(|_| {})?;
            log_start(&config, &sender, &logger);
            reported.clear();
            if !on_status(Ok(if sender.dry_run() { "dry run" } else { "on" })) {
                return Ok(());
            }
            watch(&client, &sender, &config, &logger, |wait| {
                thread::sleep(wait.min(BACKGROUND_CHECK));
                on_status(Ok(if sender.dry_run() { "dry run" } else { "on" }))
            })
        })();
        let Err(err) = result else {
            return;
        };
        let err = err.to_string();
        // Docker can be closed for hours; once in the log is enough.
        if err != reported {
            logger.log(&format!("alerts are waiting: {err}"));
            reported = err.clone();
        }
        if !on_status(Err(err)) {
            return;
        }
        thread::sleep(RETRY);
    }
}

/// Checks Finnhub every interval and scores whatever is waiting, until `wait`
/// returns false. `wait` gets the time left to the next check and may return
/// sooner.
fn watch(
    client: &FinnhubClient,
    sender: &OpenClawSender,
    config: &AlertsConfig,
    logger: &Logger,
    mut wait: impl FnMut(Duration) -> bool,
) -> Result<(), Box<dyn Error>> {
    let mut store = NewsStore::open_default()?;
    let (mut seen, existed) = SeenStore::load(config.state_dir.join("alerts-seen.json"));
    let mut seeding = !existed;
    let mut alerted: VecDeque<String> = VecDeque::new();
    let mut last_check: Option<Instant> = None;

    loop {
        if last_check.is_none_or(|check| check.elapsed() >= config.interval) {
            last_check = Some(Instant::now());
            let (items, complete) = collect_news(client, config, logger);
            if seeding && !complete {
                // Recording a partial list would alert on old stories next time.
                logger.log("First run: could not read every feed, trying again at the next check.");
            } else if let Err(err) = queue_finnhub(items, &mut seen, &mut store, seeding, logger) {
                logger.log(&format!("could not save Finnhub stories: {err}"));
            } else {
                seeding = false;
            }
        }
        score_pending(&mut store, sender, config, &mut alerted, logger);
        let checked = last_check.map_or(Duration::ZERO, |check| check.elapsed());
        if !wait(config.interval.saturating_sub(checked)) {
            return Ok(());
        }
    }
}

/// Polls the RSS feeds on a thread of its own. They only add to Finnhub, so a
/// problem here is logged and alerts carry on.
fn watch_feeds(logger: &Logger, wake: Sender<()>) {
    let feeds = match FeedConfig::from_env() {
        Ok(feeds) => feeds,
        Err(err) => {
            logger.log(&format!("RSS feeds are off: {err}"));
            return;
        }
    };
    logger.log(&format!("Watching {} RSS feeds.", feeds.feeds.len()));
    let logger = logger.clone();
    thread::spawn(move || {
        let result = feeds::run(
            &feeds,
            |line| logger.log(line),
            |_, round| {
                if round.asked > 0 {
                    logger.log(&format!(
                        "RSS: asked {} feeds, {} failed, {} new stories.",
                        round.asked, round.failed, round.new
                    ));
                }
                wake.send(()).is_ok()
            },
        );
        if let Err(err) = result {
            logger.log(&format!("RSS feeds stopped: {err}"));
        }
    });
}

/// Saves the Finnhub stories not handled before and, except on the first run,
/// queues them for scoring. Ones the feeds already had are not queued again.
fn queue_finnhub(
    items: Vec<NewsItem>,
    seen: &mut SeenStore,
    store: &mut NewsStore,
    seeding: bool,
    logger: &Logger,
) -> Result<(), Box<dyn Error>> {
    let fresh: Vec<NewsItem> = items
        .into_iter()
        .filter(|item| !seen.contains(item.id))
        .collect();
    store.save_items(&fresh, !seeding, Utc::now().timestamp())?;
    for item in &fresh {
        seen.insert(item.id);
    }
    if seeding {
        logger.log(&format!(
            "First run: recorded {} existing stories without sending. New stories alert from now on.",
            fresh.len()
        ));
    }
    seen.save()?;
    Ok(())
}

/// Scores every waiting story, from Finnhub and the feeds alike, and sends
/// the important ones.
fn score_pending(
    store: &mut NewsStore,
    sender: &OpenClawSender,
    config: &AlertsConfig,
    alerted: &mut VecDeque<String>,
    logger: &Logger,
) {
    let mut checked = 0usize;
    let mut sent = 0usize;
    loop {
        let article = match store.next_pending() {
            Ok(Some(article)) => article,
            Ok(None) => break,
            Err(err) => {
                logger.log(&format!("could not read new stories: {err}"));
                break;
            }
        };
        let item = &article.item;
        if is_any_company(item) {
            continue;
        }
        let too_old = item.age_seconds(Utc::now().timestamp()) > config.max_age_seconds;
        if !article.first_run && (too_old || is_filler(&item.headline)) {
            continue;
        }
        if alerted
            .iter()
            .any(|headline| same_headline(headline, &item.headline))
        {
            logger.log(&format!("already alerted: {}", item.headline));
            continue;
        }
        checked += 1;
        let rating = match significance::rate(item) {
            Ok(rating) => rating,
            Err(err) => {
                logger.log(&format!("scoring failed for '{}': {err}", item.headline));
                continue;
            }
        };
        // Every score is logged, to help choose the threshold.
        logger.log(&format!(
            "{}/10{} {} ({})",
            rating.score,
            if rating.commentary { " commentary" } else { "" },
            item.headline,
            rating.reason
        ));
        if rating.commentary || rating.score < config.min_score {
            continue;
        }
        if article.first_run {
            logger.log("  not sent: it was already out on the first run");
            continue;
        }
        // An alert without tags is still worth sending.
        let tags = significance::tag(item, &config.watchlist).unwrap_or_else(|err| {
            logger.log(&format!("  tagging failed: {err}"));
            Tags::default()
        });
        alerted.push_back(item.headline.clone());
        if alerted.len() > RECENT_ALERTS {
            alerted.pop_front();
        }
        match sender.send(&format_alert(item, &rating, &tags)) {
            SendOutcome::Sent { .. } => {
                sent += 1;
                logger.log("  sent to WhatsApp");
            }
            SendOutcome::Failed { attempted, detail } => logger.log(&format!(
                "  send failed ({}): {}",
                if attempted {
                    "CLI ran, not retried; check the group"
                } else {
                    "CLI did not start"
                },
                detail.replace('\n', " | ")
            )),
        }
        thread::sleep(SEND_SPACING);
    }
    if checked > 0 {
        logger.log(&format!("Checked {checked} new stories, sent {sent}."));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_watchlist_normalizes_and_dedupes() {
        assert_eq!(
            parse_watchlist("aapl, MSFT;nvda aapl ,, bad!"),
            ["AAPL", "MSFT", "NVDA"]
        );
    }

    #[test]
    fn seen_store_round_trips_and_caps() {
        let dir = std::env::temp_dir().join(format!("rominals-test-{}", std::process::id()));
        let path = dir.join("seen.json");
        let _ = fs::remove_file(&path);
        let (mut store, existed) = SeenStore::load(path.clone());
        assert!(!existed);
        for id in 0..(SEEN_CAPACITY as i64 + 10) {
            store.insert(id);
        }
        assert!(!store.contains(0));
        assert!(store.contains(SEEN_CAPACITY as i64 + 9));
        store.save().unwrap();
        let (reloaded, existed) = SeenStore::load(path);
        assert!(existed);
        assert!(reloaded.contains(SEEN_CAPACITY as i64 + 9));
        assert!(!reloaded.contains(5));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn format_alert_has_score_headline_tags_and_link() {
        let item = NewsItem {
            id: 1,
            datetime: 1_700_000_000,
            headline: "Fed cuts rates".to_string(),
            summary: String::new(),
            source: "Reuters".to_string(),
            url: "https://example.com/a".to_string(),
            related: String::new(),
            category: "top news".to_string(),
            ..NewsItem::default()
        };
        let rating = Rating {
            score: 8,
            commentary: false,
            reason: "Surprise 50bp cut".to_string(),
        };
        let tags = Tags {
            companies: vec!["NVDA".to_string(), "MSFT".to_string()],
            sectors: vec!["Broad market".to_string()],
        };
        let text = format_alert(&item, &rating, &tags);
        assert!(text.starts_with(
            "*AI cycle impact: 8/10*\nFed cuts rates\nWhy it matters: Surprise 50bp cut\n\
             Companies: NVDA, MSFT\nSectors: Broad market\nReuters"
        ));
        assert!(!format_alert(&item, &rating, &Tags::default()).contains("Companies"));
        assert!(text.ends_with("https://example.com/a"));
    }
}
