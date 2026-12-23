//! Alert mode: watches Finnhub news, scores each story's impact on the AI
//! cycle, and sends the high scorers, tagged with the companies and sectors
//! they can affect, to a WhatsApp group through OpenClaw. Runs without the dashboard; the local
//! model server it uses starts with it and stops when it exits.

mod significance;

use crate::api::finnhub::FinnhubClient;
use crate::api::google_news::{is_filler, same_headline};
use crate::api::mlx::{ensure_llm_ready, shutdown_mlx_server};
use crate::api::news::{NewsItem, fetch_company_news, fetch_market_news};
use crate::api::openclaw::{OpenClawSender, SendOutcome};
use crate::tui::controls::normalize_ticker;
use chrono::{Local, TimeZone, Utc};
use serde_json::{Value, json};
use significance::{DEFAULT_MIN_SCORE, Rating, Tags};
use std::collections::{HashSet, VecDeque};
use std::error::Error;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

const DEFAULT_INTERVAL_MINUTES: u64 = 5;
const DEFAULT_MAX_AGE_HOURS: i64 = 6;
const COMPANY_NEWS_LOOKBACK_DAYS: i64 = 2;
const SEEN_CAPACITY: usize = 5000;
/// Sent headlines remembered, so other publishers' versions are skipped.
const RECENT_ALERTS: usize = 50;
const SEND_SPACING: Duration = Duration::from_secs(2);

struct AlertsConfig {
    watchlist: Vec<String>,
    include_market_news: bool,
    interval: Duration,
    max_age_seconds: i64,
    /// Stories scoring at least this, out of 10, are sent.
    min_score: u8,
    state_dir: PathBuf,
}

fn env_value(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn parse_watchlist(raw: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    raw.split([',', ' ', ';'])
        .filter_map(normalize_ticker)
        .filter(|ticker| seen.insert(ticker.clone()))
        .collect()
}

fn default_state_dir() -> PathBuf {
    if let Some(dir) = env_value("ROMINALS_STATE_DIR") {
        return PathBuf::from(dir);
    }
    let base = env_value("LOCALAPPDATA")
        .or_else(|| env_value("XDG_STATE_HOME"))
        .map(PathBuf::from)
        .or_else(|| env_value("HOME").map(|home| Path::new(&home).join(".local/state")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("rominals")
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
            state_dir: default_state_dir(),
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

struct Logger {
    path: PathBuf,
}

impl Logger {
    fn log(&self, line: &str) {
        let stamped = format!("{} {line}", Local::now().format("%Y-%m-%d %H:%M:%S"));
        println!("{stamped}");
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
        .timestamp_opt(item.datetime, 0)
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
    let client = FinnhubClient::from_env()?;
    let logger = Logger {
        path: config.state_dir.join("alerts.log"),
    };

    logger.log(&format!(
        "Rominals alert mode. Watching {}{}{} every {} min. Sending stories that score {}/10 or more via {} to {}{}.",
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
    if !config.include_market_news && config.watchlist.is_empty() {
        return Err(std::io::Error::other(
            "Nothing to watch: set ROMINALS_ALERTS_WATCHLIST or enable ROMINALS_ALERTS_MARKET_NEWS.",
        )
        .into());
    }
    sender.preflight()?;
    ensure_llm_ready(|status| logger.log(status))?;
    logger.log("Press Ctrl+C to stop. The model server stops with this program.");

    let (mut seen, existed) = SeenStore::load(config.state_dir.join("alerts-seen.json"));
    let mut seeding = !existed;
    let mut alerted: VecDeque<String> = VecDeque::new();

    loop {
        let (items, complete) = collect_news(&client, &config, &logger);
        let now = Utc::now().timestamp();
        let fresh: Vec<&NewsItem> = items
            .iter()
            .filter(|item| !seen.contains(item.id))
            .collect();

        if seeding && !complete {
            // Recording a partial list would alert on old stories next time.
            logger.log("First run: could not read every feed, trying again at the next check.");
            thread::sleep(config.interval);
            continue;
        }
        if seeding {
            for item in &fresh {
                seen.insert(item.id);
            }
            logger.log(&format!(
                "First run: recorded {} existing stories without sending. New stories alert from now on.",
                fresh.len()
            ));
            seeding = false;
        } else {
            let mut checked = 0usize;
            let mut sent = 0usize;
            for item in fresh {
                // Mark first, so a crash or uncertain send never repeats it.
                seen.insert(item.id);
                if let Err(err) = seen.save() {
                    logger.log(&format!("could not save seen ids: {err}"));
                }
                if item.age_seconds(now) > config.max_age_seconds || is_filler(&item.headline) {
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
            logger.log(&format!("Checked {checked} new stories, sent {sent}."));
        }
        if let Err(err) = seen.save() {
            logger.log(&format!("could not save seen ids: {err}"));
        }
        thread::sleep(config.interval);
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
