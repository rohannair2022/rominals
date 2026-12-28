//! RSS and Atom feeds from `feeds.txt`, as extra sources of market news.
//!
//! Only what the feed itself says is used; article pages are never fetched.
//! Each site is asked for one feed at a time, and a 403 or 429 pauses all of
//! that site's feeds.

use super::edgar;
use super::finance::is_finance;
use super::google_news;
use super::news::{NewsItem, is_blocked};
use super::news_store::{DueFeed, FeedBatch, NewsStore, state_dir};
use crate::env::env_value;
use chrono::{DateTime, Local, NaiveDateTime, Utc};
use reqwest::header::{ETAG, HeaderMap, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED};
use reqwest::{Client, StatusCode, Url};
use std::borrow::Cow;
use std::error::Error;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio::time::MissedTickBehavior;

const DEFAULT_INTERVAL_SECONDS: u64 = 300;
const MIN_INTERVAL_SECONDS: u64 = 60;
/// How often to look for feeds that are due and for articles that another
/// copy of Rominals has saved.
const LONGEST_TICK: Duration = Duration::from_secs(30);
/// How long a claimed feed is held while it is fetched. If Rominals is closed
/// before the round is over, the feed is due again after this, rather than
/// after a whole interval.
const CLAIM_HOLD: Duration = Duration::from_secs(60);
const MAX_CONCURRENT: usize = 8;
const FEED_TIMEOUT: Duration = Duration::from_secs(20);
/// A site with many feeds gets this long per round, so that a slow one can't
/// hold up the news from the others. The rest wait for the next round.
const SITE_TIME: Duration = Duration::from_secs(40);
/// Between two requests to one site. The SEC allows ten a second.
const SITE_PAUSE: Duration = Duration::from_millis(120);
const MAX_SUMMARY_CHARS: usize = 500;
/// A story dated further ahead than this has a wrong date.
const MAX_CLOCK_SKEW_SECONDS: i64 = 5 * 60;

pub struct FeedConfig {
    pub feeds: Vec<String>,
    pub interval: Duration,
    user_agent: String,
}

impl FeedConfig {
    /// Fails when there is no `feeds.txt`.
    pub fn from_env() -> io::Result<Self> {
        let path = feeds_file()?;
        let text = std::fs::read_to_string(&path)
            .map_err(|err| io::Error::other(format!("Could not read {}: {err}", path.display())))?;
        let watchlist: Vec<String> = env_value("ROMINALS_ALERTS_WATCHLIST")
            .unwrap_or_default()
            .split([',', ' ', ';'])
            .filter_map(crate::tui::controls::normalize_ticker)
            .collect();
        let mut feeds = parse_feed_list(&text, &watchlist);
        if !google_news::enabled() {
            feeds.retain(|url| host(url) != "news.google.com");
        }
        let seconds = env_value("ROMINALS_FEEDS_INTERVAL_SECONDS")
            .and_then(|raw| raw.parse::<u64>().ok())
            .unwrap_or(DEFAULT_INTERVAL_SECONDS)
            .max(MIN_INTERVAL_SECONDS);
        Ok(Self {
            feeds,
            interval: Duration::from_secs(seconds),
            user_agent: user_agent(),
        })
    }

    fn client(&self) -> reqwest::Result<Client> {
        Client::builder()
            .user_agent(&self.user_agent)
            .timeout(FEED_TIMEOUT)
            .build()
    }
}

/// Says who is asking, with a contact address when one is set.
pub(super) fn user_agent() -> String {
    let name = concat!("Rominals/", env!("CARGO_PKG_VERSION"));
    env_value("ROMINALS_USER_AGENT").unwrap_or_else(|| match env_value("ROMINALS_CONTACT_EMAIL") {
        Some(email) => format!("{name} ({email})"),
        None => name.to_string(),
    })
}

/// `feeds.txt` in this folder or one above it, or above the program itself.
fn feeds_file() -> io::Result<PathBuf> {
    if let Some(path) = env_value("ROMINALS_FEEDS_FILE") {
        return Ok(PathBuf::from(path));
    }
    [std::env::current_dir(), std::env::current_exe()]
        .into_iter()
        .flatten()
        .flat_map(|start| {
            start
                .ancestors()
                .map(|dir| dir.join("feeds.txt"))
                .collect::<Vec<_>>()
        })
        .find(|path| path.is_file())
        .ok_or_else(|| io::Error::other("No feeds.txt found. Set ROMINALS_FEEDS_FILE to its path."))
}

/// One URL per line, `#` for comments. A watchlist replaces the tickers in
/// the Yahoo Finance feed, and `{AI}` stands for each AI company's SEC
/// number.
fn parse_feed_list(text: &str, watchlist: &[String]) -> Vec<String> {
    let mut feeds: Vec<String> = Vec::new();
    for line in text.lines() {
        let line = line.trim().trim_start_matches('\u{feff}');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut url = line.to_string();
        if !watchlist.is_empty()
            && host(line) == "feeds.finance.yahoo.com"
            && let Some((base, query)) = line.split_once('?')
        {
            let pairs: Vec<String> = query
                .split('&')
                .map(|pair| match pair.starts_with("s=") {
                    true => format!("s={}", watchlist.join(",")),
                    false => pair.to_string(),
                })
                .collect();
            url = format!("{base}?{}", pairs.join("&"));
        }
        for url in edgar::expand(&url) {
            if !feeds.contains(&url) {
                feeds.push(url);
            }
        }
    }
    feeds
}

fn host(url: &str) -> String {
    Url::parse(url)
        .ok()
        .and_then(|url| {
            let host = url.host_str()?.to_string();
            Some(match url.port() {
                Some(port) => format!("{host}:{port}"),
                None => host,
            })
        })
        .unwrap_or_default()
}

/// Reads RSS, Atom or the SEC's filing lists into news items. Entries without a headline or a link
/// are skipped; a missing or impossible date becomes 0.
pub fn parse_feed(feed_url: &str, body: &[u8], now: i64) -> Result<Vec<NewsItem>, String> {
    let mut items: Vec<NewsItem> = if edgar::is_filing_list(feed_url) {
        edgar::parse_filings(body, now)?
    } else if host(feed_url) == "news.google.com" {
        // Google puts the real publisher in a tag of its own.
        let text = String::from_utf8_lossy(body);
        if !text.contains("<rss") {
            return Err("the reply was not a feed".to_string());
        }
        google_news::parse_feed("", &text)
            .into_iter()
            .map(|story| NewsItem {
                datetime: story.datetime,
                headline: story.headline,
                source: story.source,
                url: story.url,
                ..NewsItem::default()
            })
            .collect()
    } else {
        let body = zoned_dates(body);
        let feed = feed_rs::parser::parse(&body[..]).map_err(|err| format!("not a feed: {err}"))?;
        let title = feed.title.map(|title| plain_text(&title.content));
        let source = source_name(&host(feed_url), title.as_deref());
        feed.entries
            .into_iter()
            .filter_map(|entry| {
                let link = entry
                    .links
                    .iter()
                    .find(|link| link.rel.as_deref().is_none_or(|rel| rel == "alternate"))
                    .or(entry.links.first())
                    .map(|link| link.href.clone())
                    // Some feeds only give the address as the entry's id.
                    .unwrap_or(entry.id);
                Some(NewsItem {
                    datetime: entry
                        .published
                        .or(entry.updated)
                        .map_or(0, |time| time.timestamp().as_second()),
                    headline: plain_text(&entry.title?.content),
                    summary: entry
                        .summary
                        .map(|text| plain_text(&text.content))
                        .unwrap_or_default(),
                    source: source.clone(),
                    url: link,
                    ..NewsItem::default()
                })
            })
            .collect()
    };
    items.retain(|item| {
        !item.headline.is_empty()
            && item.url.starts_with("http")
            && !is_blocked(&item.source, &item.url)
    });
    for item in &mut items {
        if item.datetime < 0 || item.datetime > now + MAX_CLOCK_SKEW_SECONDS {
            item.datetime = 0;
        }
        item.summary = item.summary.chars().take(MAX_SUMMARY_CHARS).collect();
        item.feed_url = feed_url.to_string();
    }
    Ok(items)
}

/// Some feeds write `2026-12-23 16:05:01`, in UTC but without saying so,
/// which the parser would drop. This adds the zone.
fn zoned_dates(body: &[u8]) -> Cow<'_, [u8]> {
    const TAG: &str = "<pubDate>";
    const LENGTH: usize = "2026-12-23 16:05:01".len();
    let Ok(text) = std::str::from_utf8(body) else {
        return Cow::Borrowed(body);
    };
    let mut parts = text.split(TAG);
    let mut zoned = parts.next().unwrap_or_default().to_string();
    for part in parts {
        zoned.push_str(TAG);
        match part.split_at_checked(LENGTH) {
            Some((date, rest))
                if rest.starts_with('<')
                    && NaiveDateTime::parse_from_str(date, "%Y-%m-%d %H:%M:%S").is_ok() =>
            {
                zoned.push_str(&date.replace(' ', "T"));
                zoned.push('Z');
                zoned.push_str(rest);
            }
            _ => zoned.push_str(part),
        }
    }
    Cow::Owned(zoned.into_bytes())
}

/// Short publisher name for the news panel.
fn source_name(host: &str, title: Option<&str>) -> String {
    const NAMES: [(&str, &str); 15] = [
        ("finance.yahoo.com", "Yahoo Finance"),
        ("cnbc.com", "CNBC"),
        ("ft.com", "Financial Times"),
        ("financialpost.com", "Financial Post"),
        ("bloomberg.com", "Bloomberg"),
        ("nytimes.com", "New York Times"),
        ("theguardian.com", "The Guardian"),
        ("fortune.com", "Fortune"),
        ("coindesk.com", "CoinDesk"),
        ("federalreserve.gov", "Federal Reserve"),
        ("ecb.europa.eu", "ECB"),
        ("bankofengland.co.uk", "Bank of England"),
        ("sec.gov", "SEC"),
        ("bea.gov", "BEA"),
        ("news.google.com", "Google News"),
    ];
    NAMES
        .iter()
        .find(|(site, _)| host == *site || host.ends_with(&format!(".{site}")))
        .map(|(_, name)| name.to_string())
        .or(title.filter(|title| !title.is_empty()).map(str::to_string))
        .unwrap_or_else(|| host.to_string())
}

/// Text without tags, entities or line breaks. Feeds often escape twice.
fn plain_text(html: &str) -> String {
    let mut text = String::with_capacity(html.len());
    let decoded = decode_entities(html);
    let mut rest = decoded.as_str();
    while let Some(start) = rest.find('<') {
        text.push_str(&rest[..start]);
        let tag = &rest[start..];
        // "<" is only a tag when a name, "/" or "!" follows it.
        let is_tag = tag[1..].starts_with(|next: char| next.is_alphabetic() || "/!".contains(next));
        match tag.find('>') {
            Some(end) if is_tag => {
                text.push(' ');
                rest = &tag[end + 1..];
            }
            _ => {
                text.push('<');
                rest = &tag[1..];
            }
        }
    }
    text.push_str(rest);
    decode_entities(&text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn decode_entities(text: &str) -> String {
    let mut decoded = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("&#") {
        decoded.push_str(&rest[..start]);
        let entity = &rest[start + 2..];
        let character = entity.find(';').filter(|end| *end <= 8).and_then(|end| {
            let digits = &entity[..end];
            let code = match digits.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => digits.parse().ok()?,
            };
            Some((char::from_u32(code)?, end))
        });
        match character {
            Some((character, end)) => {
                decoded.push(character);
                rest = &entity[end + 1..];
            }
            None => {
                decoded.push_str("&#");
                rest = entity;
            }
        }
    }
    decoded.push_str(rest);
    google_news::decode_named_entities(&decoded)
}

#[derive(Debug)]
pub enum FeedError {
    /// 403 or 429: the site doesn't want this request now.
    Refused {
        status: u16,
        retry_after: Option<i64>,
    },
    Failed(String),
}

impl std::fmt::Display for FeedError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::Refused { status, .. } => write!(f, "HTTP {status}, refused by the site"),
            Self::Failed(reason) => f.write_str(reason),
        }
    }
}

async fn fetch(client: &Client, feed: &DueFeed) -> Result<FeedBatch, FeedError> {
    let mut request = client.get(&feed.url);
    if let Some(etag) = &feed.etag {
        request = request.header(IF_NONE_MATCH, etag);
    }
    if let Some(date) = &feed.last_modified {
        request = request.header(IF_MODIFIED_SINCE, date);
    }
    let failed = |err: reqwest::Error| {
        FeedError::Failed(if err.is_timeout() {
            format!("no answer in {}s", FEED_TIMEOUT.as_secs())
        } else {
            // The outer message is only "error sending request".
            let err = err.without_url();
            let mut cause: &dyn Error = &err;
            while let Some(source) = cause.source() {
                cause = source;
            }
            cause.to_string()
        })
    };
    let response = request.send().await.map_err(failed)?;
    let status = response.status();
    if status == StatusCode::FORBIDDEN || status == StatusCode::TOO_MANY_REQUESTS {
        return Err(FeedError::Refused {
            status: status.as_u16(),
            retry_after: retry_after(response.headers()),
        });
    }
    if status == StatusCode::NOT_MODIFIED {
        return Ok(FeedBatch {
            feed_url: feed.url.clone(),
            items: Vec::new(),
            etag: feed.etag.clone(),
            last_modified: feed.last_modified.clone(),
        });
    }
    if !status.is_success() {
        return Err(FeedError::Failed(format!("HTTP {status}")));
    }
    let header = |name| {
        let value = response.headers().get(name)?;
        Some(value.to_str().ok()?.to_string())
    };
    let (etag, last_modified) = (header(ETAG), header(LAST_MODIFIED));
    let body = response.bytes().await.map_err(failed)?;
    let items = parse_feed(&feed.url, &body, Utc::now().timestamp()).map_err(FeedError::Failed)?;
    Ok(FeedBatch {
        feed_url: feed.url.clone(),
        items,
        etag,
        last_modified,
    })
}

/// `Retry-After` in seconds; the header holds seconds or a date.
fn retry_after(headers: &HeaderMap) -> Option<i64> {
    let value = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?;
    value.trim().parse().ok().or_else(|| {
        let date = DateTime::parse_from_rfc2822(value.trim()).ok()?;
        Some((date.timestamp() - Utc::now().timestamp()).max(0))
    })
}

type Outcome = (String, Result<FeedBatch, FeedError>);

/// Fetches every feed: up to eight sites at once, and one feed at a time from
/// each site. With `stop_early`, a refusal or running out of time ends that
/// site's turn, and the feeds not asked are missing from the result.
async fn fetch_all(client: &Client, feeds: Vec<DueFeed>, stop_early: bool) -> Vec<Outcome> {
    let mut sites: Vec<(String, Vec<DueFeed>)> = Vec::new();
    for feed in feeds {
        let host = host(&feed.url);
        match sites.iter_mut().find(|(site, _)| *site == host) {
            Some((_, feeds)) => feeds.push(feed),
            None => sites.push((host, vec![feed])),
        }
    }
    let slots = Arc::new(Semaphore::new(MAX_CONCURRENT));
    let mut tasks = JoinSet::new();
    for (_, feeds) in sites {
        let client = client.clone();
        let slots = Arc::clone(&slots);
        tasks.spawn(async move {
            let mut outcomes: Vec<Outcome> = Vec::new();
            let started = Instant::now();
            for feed in feeds {
                let _slot = slots.acquire().await;
                let result = fetch(&client, &feed).await;
                let refused = matches!(result, Err(FeedError::Refused { .. }));
                outcomes.push((feed.url, result));
                if stop_early && (refused || started.elapsed() > SITE_TIME) {
                    break;
                }
                tokio::time::sleep(SITE_PAUSE).await;
            }
            outcomes
        });
    }
    let mut outcomes = Vec::new();
    while let Some(finished) = tasks.join_next().await {
        // A feed that crashes the parser must not stop the others.
        outcomes.extend(finished.unwrap_or_default());
    }
    outcomes
}

/// What one round did, for the caller's log or panel.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Round {
    pub asked: usize,
    pub failed: usize,
    pub new: usize,
}

/// Fetches the feeds that are due and saves what they say.
async fn poll_once(
    client: &Client,
    config: &FeedConfig,
    store: &mut NewsStore,
    warn: &impl Fn(&str),
) -> rusqlite::Result<Round> {
    let started = Utc::now().timestamp();
    let due = store.claim_due(&config.feeds, CLAIM_HOLD, started)?;
    if due.is_empty() {
        return Ok(Round::default());
    }
    let mut round = Round {
        asked: due.len(),
        ..Round::default()
    };
    let asked: Vec<String> = due.iter().map(|feed| feed.url.clone()).collect();
    let outcomes = fetch_all(client, due, true).await;
    // Before the refusals below, which set later times.
    store.set_next_poll(&asked, started + config.interval.as_secs() as i64)?;
    let mut batches = Vec::new();
    for (url, result) in outcomes {
        match result {
            Ok(mut batch) => {
                batch.items.retain(is_finance);
                batches.push(batch);
            }
            Err(err) => {
                round.failed += 1;
                warn(&format!("warning: feed {url}: {err}"));
                if let FeedError::Refused { retry_after, .. } = err {
                    let site = host(&url);
                    let feeds: Vec<String> = config
                        .feeds
                        .iter()
                        .filter(|other| host(other) == site)
                        .cloned()
                        .collect();
                    let wait = store.back_off(&feeds, retry_after, Utc::now().timestamp())?;
                    warn(&format!("  leaving {site} alone for {} min", wait / 60));
                }
            }
        }
    }
    round.new = store.save_feeds(&batches, Utc::now().timestamp())?;
    Ok(round)
}

fn runtime() -> io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
}

/// Polls the feeds for as long as `after_round` returns true. It runs on the
/// calling thread, so give it one of its own. `after_round` is also called
/// when no feed was due, because another copy may have saved articles.
pub fn run(
    config: &FeedConfig,
    warn: impl Fn(&str),
    mut after_round: impl FnMut(&NewsStore, &Round) -> bool,
) -> Result<(), Box<dyn Error>> {
    let mut store = NewsStore::open_default()?;
    let client = config.client()?;
    runtime()?.block_on(async {
        let mut timer = tokio::time::interval(config.interval.min(LONGEST_TICK));
        timer.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            timer.tick().await;
            let round = poll_once(&client, config, &mut store, &warn)
                .await
                .unwrap_or_else(|err| {
                    warn(&format!("warning: news database: {err}"));
                    Round::default()
                });
            if !after_round(&store, &round) {
                return Ok(());
            }
        }
    })
}

/// Appends to a log in the state folder; the dashboard can't print.
pub fn log_to_file(line: &str) {
    let path = state_dir().join("feeds.log");
    if let Ok(mut file) = open_log(&path) {
        let _ = writeln!(file, "{} {line}", Local::now().format("%Y-%m-%d %H:%M:%S"));
    }
}

fn open_log(path: &Path) -> io::Result<std::fs::File> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
}

/// The `check-feeds` command: asks every feed once and prints how it went.
/// Saves nothing.
pub fn check_feeds() -> Result<(), Box<dyn Error>> {
    let config = FeedConfig::from_env()?;
    let client = config.client()?;
    let feeds = config
        .feeds
        .iter()
        .map(|url| DueFeed {
            url: url.clone(),
            ..DueFeed::default()
        })
        .collect();
    let outcomes = runtime()?.block_on(fetch_all(&client, feeds, false));
    let mut failed = 0;
    for url in &config.feeds {
        let result = outcomes.iter().find(|(asked, _)| asked == url);
        match result.map(|(_, result)| result) {
            Some(Ok(batch)) if !batch.items.is_empty() => {
                let newest = batch.items.iter().max_by_key(|item| item.datetime);
                let undated = batch.items.iter().filter(|item| item.datetime == 0).count();
                let note = match undated {
                    0 => String::new(),
                    count => format!(" ({count} undated)"),
                };
                println!("OK   {:>3} items{note}  {url}", batch.items.len());
                if let Some(item) = newest {
                    let age = super::news::age(item.datetime, Utc::now().timestamp());
                    println!("       {} [{}, {age}]", item.headline, item.source);
                }
            }
            other => {
                failed += 1;
                let reason = match other {
                    Some(Ok(_)) => "the feed has no items".to_string(),
                    Some(Err(err)) => err.to_string(),
                    None => "the check crashed".to_string(),
                };
                println!("FAIL   0 items  {url}\n       {reason}");
            }
        }
    }
    println!(
        "\n{} of {} feeds OK",
        config.feeds.len() - failed,
        config.feeds.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::io::Read;
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const NOW: i64 = 1_798_040_000;
    const RSS: &[u8] = include_bytes!("../../tests/fixtures/rss.xml");
    const ATOM: &[u8] = include_bytes!("../../tests/fixtures/atom.xml");
    const GOOGLE: &[u8] = include_bytes!("../../tests/fixtures/google.xml");

    #[test]
    fn rss_items_become_news_items() {
        let items = parse_feed("https://www.cnbc.com/rss", RSS, NOW).unwrap();
        assert_eq!(items.len(), 5);
        assert_eq!(items[0].headline, "Nvidia & AMD rise as chip demand grows");
        assert_eq!(items[0].summary, "Shares rose 3% after the bill’s delay.");
        assert_eq!(items[0].source, "CNBC");
        assert_eq!(items[0].datetime, 1_798_034_400);
        assert_eq!(items[0].feed_url, "https://www.cnbc.com/rss");
    }

    #[test]
    fn missing_and_impossible_dates_are_zero() {
        let items = parse_feed("https://x.com/rss", RSS, NOW).unwrap();
        assert_eq!(items[1].headline, "No date on this one");
        assert_eq!(items[1].datetime, 0);
        assert_eq!(items[2].headline, "Dated next year");
        assert_eq!(items[2].datetime, 0);
        assert_eq!(items[0].source, "Example Business");
        // "2026-12-23 14:00:00", without a zone.
        assert_eq!(items[4].datetime, 1_798_034_400);
    }

    #[test]
    fn atom_entries_become_news_items() {
        let items = parse_feed("https://www.sec.gov/feed", ATOM, NOW).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].headline, "8-K - EXAMPLE CORP (0000000001) (Filer)");
        assert_eq!(
            items[0].url,
            "https://www.sec.gov/Archives/edgar/data/1/a.htm"
        );
        assert_eq!(items[0].summary, "Filed: 2026-12-23 Size: 1 MB");
        assert_eq!(items[0].datetime, 1_798_036_496);
        assert_eq!(items[1].datetime, 0);
    }

    #[test]
    fn google_feeds_name_the_real_publisher() {
        let items = parse_feed("https://news.google.com/rss/x", GOOGLE, NOW).unwrap();
        assert_eq!(items[0].headline, "Fed holds rates");
        assert_eq!(items[0].source, "Reuters");
    }

    #[test]
    fn web_pages_are_not_feeds() {
        let page = b"<!DOCTYPE html><html><body>Are you a robot?</body></html>";
        assert!(parse_feed("https://x.com/rss", page, NOW).is_err());
        assert!(parse_feed("https://news.google.com/rss", page, NOW).is_err());
    }

    #[test]
    fn feed_list_skips_comments_and_uses_the_watchlist() {
        let list = "\u{feff}# Yahoo\r\nhttps://feeds.finance.yahoo.com/h?s=AAPL,NVDA&region=US\r\n\
                    \r\n  # https://off.com/rss - HTTP 403\r\nhttps://a.com/rss?s=1\r\nhttps://a.com/rss?s=1";
        assert_eq!(
            parse_feed_list(list, &["MU".to_string(), "TSM".to_string()]),
            [
                "https://feeds.finance.yahoo.com/h?s=MU,TSM&region=US",
                "https://a.com/rss?s=1"
            ]
        );
        assert!(parse_feed_list(list, &[])[0].contains("s=AAPL,NVDA"));
    }

    #[test]
    fn plain_text_removes_markup_but_keeps_comparisons() {
        assert_eq!(
            plain_text("<p>A&#8217;s &lt;b&gt;big&lt;/b&gt;\n day</p>"),
            "A’s big day"
        );
        assert_eq!(plain_text("P/E < 5 &amp; growing"), "P/E < 5 & growing");
        assert_eq!(plain_text("AT&#T"), "AT&#T");
    }

    /// Answers every request with `status` and `body`; counts the requests.
    fn serve(status: &'static str, body: &'static [u8]) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let count = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&count);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let _ = stream.read(&mut [0; 4096]);
                seen.fetch_add(1, Ordering::SeqCst);
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body);
            }
        });
        (address, count)
    }

    fn config(feeds: Vec<String>) -> FeedConfig {
        FeedConfig {
            feeds,
            interval: Duration::from_secs(300),
            user_agent: "test".to_string(),
        }
    }

    fn poll(config: &FeedConfig, store: &mut NewsStore) -> (Round, Vec<String>) {
        let warnings = RefCell::new(Vec::new());
        let client = config.client().unwrap();
        let round = runtime()
            .unwrap()
            .block_on(poll_once(&client, config, store, &|line| {
                warnings.borrow_mut().push(line.to_string())
            }))
            .unwrap();
        (round, warnings.into_inner())
    }

    #[test]
    fn a_failing_feed_is_reported_and_the_others_still_work() {
        let (good, _) = serve("200 OK", RSS);
        let (broken, _) = serve("500 Internal Server Error", b"");
        let (page, _) = serve("200 OK", b"<html></html>");
        let config = config(vec![broken.clone(), page, good]);
        let mut store = NewsStore::open(Path::new(":memory:")).unwrap();
        let (round, warnings) = poll(&config, &mut store);
        assert_eq!((round.asked, round.failed, round.new), (3, 2, 5));
        assert_eq!(warnings.len(), 2);
        assert!(warnings.iter().any(|line| line.contains(&broken)));
        // Not due again yet, not even the ones that failed.
        assert_eq!(poll(&config, &mut store).0, Round::default());
        let later = Utc::now().timestamp() + 120;
        let due = store.claim_due(&config.feeds, CLAIM_HOLD, later).unwrap();
        assert!(due.is_empty());
    }

    #[test]
    fn a_round_cut_short_is_retried_after_a_minute() {
        let (site, _) = serve("200 OK", RSS);
        let config = config(vec![site]);
        let mut store = NewsStore::open(Path::new(":memory:")).unwrap();
        // Rominals closed 61 seconds ago, after claiming but before saving.
        let closed = Utc::now().timestamp() - 61;
        store.claim_due(&config.feeds, CLAIM_HOLD, closed).unwrap();
        assert_eq!(poll(&config, &mut store).0.new, 5);
    }

    #[test]
    fn a_refusal_stops_all_requests_to_that_site() {
        let (site, requests) = serve("403 Forbidden", b"");
        let feeds = vec![format!("{site}/a"), format!("{site}/b")];
        let config = config(feeds.clone());
        let mut store = NewsStore::open(Path::new(":memory:")).unwrap();
        poll(&config, &mut store);
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        let later = Utc::now().timestamp() + 600;
        let due = store.claim_due(&feeds, config.interval, later).unwrap();
        assert!(due.is_empty());
    }

    #[test]
    fn the_same_story_from_two_sites_is_saved_once() {
        let (first, _) = serve("200 OK", RSS);
        let (second, _) = serve("200 OK", RSS);
        let mut store = NewsStore::open(Path::new(":memory:")).unwrap();
        let (round, _) = poll(&config(vec![first, second]), &mut store);
        assert_eq!(round.new, 5);
    }
}
