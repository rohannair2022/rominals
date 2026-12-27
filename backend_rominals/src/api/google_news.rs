//! Market-moving headlines from Google News' RSS search, weighted towards the
//! AI trade. This only adds to Finnhub: any failure here leaves the rest of
//! the analysis unchanged.
//!
//! Three filters keep it to news that can move prices: the topic searches,
//! the publisher and headline rules below, and a final pass by the local
//! model (`screen`).
//!
//! Google's robots.txt disallows automated access to the RSS search path.
//! Results are cached for `CACHE_TTL`, and ROMINALS_GOOGLE_NEWS=off turns
//! this off.

use super::funds::Fund;
use crate::alerts::significance::ai_company;
use crate::api::mlx::{answer_field, complete_in_form};
use crate::api::net::{self, Purpose};
use crate::guard::made_up;
use chrono::{DateTime, Utc};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

const RSS_SEARCH_URL: &str = "https://news.google.com/rss/search";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const CACHE_TTL: Duration = Duration::from_secs(15 * 60);
/// Google starts refusing when every topic is searched four at a time.
const PARALLEL_SEARCHES: usize = 2;
const PARALLEL_JUDGES: usize = 4;
const MAX_AGE_SECONDS: i64 = 48 * 60 * 60;
const MAX_COMPANY_STORIES: usize = 6;
/// For a fund, whose stories are about several companies.
const MAX_FUND_STORIES: usize = 12;
const MAX_CANDIDATES: usize = 72;
/// Strongest stories given to the AI summary; the panel shows every pick.
const MAX_PICKS: usize = 12;
const SCREEN_MAX_TOKENS: u32 = 80;
/// Out of 10; see `parse_judgement`.
const MIN_SCORE: u8 = 6;
/// For stories found by searching for the company itself.
const MIN_SCORE_COMPANY: u8 = 5;
/// Live updates: a few searches per check, so every topic comes round about
/// every six minutes without a burst that Google would block.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(60);
const PAUSE_WHEN_BLOCKED: Duration = Duration::from_secs(15 * 60);
const TOPICS_PER_CHECK: usize = 5;
/// Google also turns up older stories late; those are not news.
const NEW_STORY_SECONDS: i64 = 2 * 60 * 60;
/// Google stories added to the Market News panel at a time.
const MAX_HEADLINES: usize = 60;
/// The topic of stories found by searching for the company.
pub const COMPANY_TOPIC: &str = "COMPANY";

struct Topic {
    name: &'static str,
    query: &'static str,
    /// Most stories from this topic that reach the model.
    limit: usize,
}

const fn topic(name: &'static str, limit: usize, query: &'static str) -> Topic {
    Topic { name, query, limit }
}

/// What to search for. The AI trade comes first and gets most of the room.
const TOPICS: [Topic; 30] = [
    topic(
        "AI CHIPS",
        3,
        r#"(Nvidia OR AMD OR Broadcom OR TSMC) ("AI chip" OR "AI chips" OR guidance OR orders)"#,
    ),
    topic(
        "AI SPENDING",
        3,
        r#"("AI spending" OR "AI capex" OR "data center spending") (Microsoft OR Amazon OR Alphabet OR Meta OR Oracle)"#,
    ),
    topic(
        "EXPORT CURBS",
        5,
        r#"("export controls" OR "export curbs" OR "export bill" OR "chip bill" OR "import ban") (chip OR chips OR semiconductor)"#,
    ),
    topic(
        "OPTICS",
        3,
        r#""optical transceiver" OR "co-packaged optics" OR "silicon photonics" OR "optical networking" stocks"#,
    ),
    topic(
        "MEMORY",
        4,
        r#"("SK Hynix" OR Micron OR Samsung OR SanDisk) (HBM OR DRAM OR "memory chips" OR export OR ban OR license OR curbs OR China)"#,
    ),
    topic(
        "AI SERVERS",
        2,
        r#"("AI server" OR "AI servers") (Dell OR "Super Micro" OR Foxconn OR Vertiv OR Arista)"#,
    ),
    topic(
        "AI CLOUD",
        2,
        r#"(CoreWeave OR Nebius OR Oracle) (financing OR debt OR contract OR "AI cloud")"#,
    ),
    topic(
        "AI POWER",
        2,
        r#""data center" (electricity OR nuclear OR "power grid" OR "power demand")"#,
    ),
    topic(
        "AI LABS",
        2,
        "(OpenAI OR Anthropic OR xAI) (funding OR valuation OR compute OR revenue)",
    ),
    topic(
        "AI SENTIMENT",
        3,
        r#""AI bubble" OR "AI trade" OR "AI stocks""#,
    ),
    topic(
        "CHIP EQUIPMENT",
        2,
        r#"(ASML OR "Applied Materials" OR "Lam Research") (orders OR China OR outlook)"#,
    ),
    topic(
        "AI REGULATION",
        2,
        r#"(AI OR Nvidia OR Google OR Microsoft) (antitrust OR "AI regulation" OR "AI bill")"#,
    ),
    topic("TAIWAN", 1, "Taiwan China (military OR TSMC OR blockade)"),
    topic(
        "FED",
        2,
        r#""Federal Reserve" (rates OR "rate cut" OR "rate hike" OR FOMC)"#,
    ),
    topic(
        "ECONOMY",
        1,
        r#"(inflation OR "jobs report" OR GDP OR "consumer prices") "US economy""#,
    ),
    topic(
        "TARIFFS",
        1,
        "tariffs (Trump OR China) (stocks OR imports OR trade)",
    ),
    topic(
        "OIL & WAR",
        1,
        r#""oil prices" (Iran OR "Middle East" OR OPEC OR Russia)"#,
    ),
    topic(
        "RATES & CREDIT",
        2,
        r#"("Treasury yields" OR "credit markets") (stocks OR investors)"#,
    ),
    topic(
        "WALL STREET",
        2,
        r#"("S&P 500" OR Nasdaq OR "Wall Street") (selloff OR plunge OR rally OR record)"#,
    ),
    topic(
        "EARNINGS",
        3,
        r#"("cuts forecast" OR "raises forecast" OR "profit warning" OR "quarterly results") shares"#,
    ),
    topic(
        "BIG TECH",
        2,
        "(Apple OR Microsoft OR Amazon OR Alphabet OR Meta OR Tesla) (results OR layoffs OR lawsuit OR investigation)",
    ),
    topic(
        "DEALS",
        2,
        r#"("to acquire" OR merger OR takeover) billion"#,
    ),
    topic(
        "WASHINGTON",
        2,
        r#"("White House" OR Congress) ("executive order" OR shutdown OR sanctions OR "tax bill")"#,
    ),
    topic(
        "JOBS",
        1,
        r#"("jobless claims" OR payrolls OR unemployment OR layoffs) US economy"#,
    ),
    topic(
        "CENTRAL BANKS",
        1,
        r#"("Bank of Japan" OR ECB OR "Bank of England") rates"#,
    ),
    topic(
        "CHINA",
        1,
        "China economy (stimulus OR property OR exports OR yuan)",
    ),
    topic(
        "BANKS",
        1,
        r#"(JPMorgan OR "Goldman Sachs" OR "regional banks") (losses OR results OR defaults)"#,
    ),
    topic(
        "CYBER & OUTAGES",
        1,
        "(cyberattack OR outage) (shares OR customers) company",
    ),
    topic("IPOS", 1, "IPO (AI OR tech OR chip) billion"),
    topic(
        "CRYPTO",
        1,
        "Bitcoin (plunge OR surge OR ETF OR regulation)",
    ),
];

/// Publishers whose news reporting is worth acting on, matched on the whole
/// name. Lower numbers win when a topic has more stories than it may keep.
const PUBLISHERS: [(&str, u8); 34] = [
    ("reuters", 0),
    ("bloomberg", 0),
    ("bloomberg.com", 0),
    ("wsj", 0),
    ("the wall street journal", 0),
    ("financial times", 0),
    ("ap news", 0),
    ("cnbc", 0),
    ("barron's", 1),
    ("the new york times", 1),
    ("the washington post", 1),
    ("bbc", 1),
    ("nbc news", 1),
    ("axios", 1),
    ("politico", 1),
    ("the information", 1),
    ("nikkei asia", 1),
    ("south china morning post", 1),
    ("investor's business daily", 1),
    ("the economist", 1),
    ("business insider", 2),
    ("yahoo finance", 2),
    ("nasdaq", 2),
    ("cnn", 2),
    ("fortune", 2),
    ("fox business", 2),
    ("digitimes", 2),
    ("techcrunch", 2),
    ("the verge", 2),
    ("tom's hardware", 2),
    ("data center dynamics", 2),
    ("dcd", 2),
    ("utility dive", 2),
    ("manufacturing dive", 2),
];

/// Phrases that mark stock tips, listicles and quote pages, not news.
const FILLER: [&str; 33] = [
    "prediction:",
    "i'd buy",
    "stock a buy",
    "screaming buy",
    "price i expect",
    "set you up for life",
    "should you buy",
    "time to buy",
    "stocks to buy",
    "stock to buy",
    "better buy",
    "best ai stock",
    "is it worth",
    "worth buying",
    "a buy now",
    "buy the dip",
    "on the dip",
    "price prediction",
    "price target",
    "market cap",
    "stock price, ",
    "holdings",
    "opinion |",
    "opinion:",
    "op-ed",
    "take profits",
    "hard to call",
    "cramer",
    "here's why",
    "what to know",
    "millionaire",
    "if you invested",
    " vs. ",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Impact {
    Up,
    Down,
    Mixed,
    /// The model has not judged this story.
    Unrated,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Story {
    pub topic: String,
    /// Unix seconds.
    pub datetime: i64,
    pub headline: String,
    pub source: String,
    pub url: String,
    pub impact: Impact,
    pub reason: String,
}

struct CachedSearch {
    fetched: Instant,
    /// Failures are kept too, so a block by Google is not hammered.
    result: Result<Vec<Story>, String>,
}

static CACHE: Mutex<Option<HashMap<String, CachedSearch>>> = Mutex::new(None);

pub fn enabled() -> bool {
    !std::env::var("ROMINALS_GOOGLE_NEWS").is_ok_and(|raw| {
        matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

/// Stories for every market topic. Fails only when every search failed. Once
/// Google refuses one, only saved results are used for the rest.
pub fn fetch_topic_stories() -> Result<Vec<Story>, String> {
    /// A ticker loaded while the searches run at startup waits for those.
    static SEARCHING: Mutex<()> = Mutex::new(());
    let _one_at_a_time = SEARCHING.lock();
    let refused = AtomicBool::new(false);
    let results = run_parallel(PARALLEL_SEARCHES, TOPICS.len(), |index| {
        let topic = &TOPICS[index];
        if refused.load(Ordering::Relaxed) && cached(topic.query).is_none() {
            return Err("Google News is refusing searches.".to_string());
        }
        let result = search(topic.name, topic.query);
        if is_refusal(&result) {
            refused.store(true, Ordering::Relaxed);
        }
        result
    });
    let mut stories = Vec::new();
    let mut last_error = None;
    let mut any_worked = false;
    for result in results {
        match result {
            Ok(found) => {
                any_worked = true;
                stories.extend(found);
            }
            Err(err) => last_error = Some(err),
        }
    }
    match last_error {
        Some(err) if !any_worked => Err(err),
        _ => Ok(stories),
    }
}

pub fn fetch_company_stories(ticker: &str, company: Option<&str>) -> Result<Vec<Story>, String> {
    company_search(ticker, company, search)
}

/// Searches for the company or, for a fund, its holdings. Fails only when
/// every search did.
fn company_search(
    ticker: &str,
    company: Option<&str>,
    search: impl Fn(&str, &str) -> Result<Vec<Story>, String> + Sync,
) -> Result<Vec<Story>, String> {
    let queries = company_queries(ticker, company);
    let results = run_parallel(PARALLEL_SEARCHES, queries.len(), |index| {
        search(COMPANY_TOPIC, &queries[index])
    });
    if results.iter().all(Result::is_err) {
        return results.into_iter().next().unwrap_or_else(|| Ok(Vec::new()));
    }
    Ok(results.into_iter().flatten().flatten().collect())
}

fn company_queries(ticker: &str, company: Option<&str>) -> Vec<String> {
    let mut queries = vec![company_query(ticker, company)];
    queries.extend(Fund::find(ticker).map(Fund::queries).unwrap_or_default());
    queries
}

/// The same without the cache, for when minutes matter.
pub fn fetch_company_stories_now(
    ticker: &str,
    company: Option<&str>,
) -> Result<Vec<Story>, String> {
    company_search(ticker, company, search_now)
}

fn company_query(ticker: &str, company: Option<&str>) -> String {
    let by_ticker = format!("\"{ticker} stock\"");
    match company.map(short_company_name) {
        Some(name) if !name.is_empty() => format!("\"{name}\" OR {by_ticker}"),
        _ => by_ticker,
    }
}

/// Whether a headline names the company, by ticker or by name.
pub fn headline_names(headline: &str, ticker: &str, company: Option<&str>) -> bool {
    /// First words that many companies share.
    const COMMON: [&str; 14] = [
        "advanced",
        "american",
        "applied",
        "bank",
        "first",
        "general",
        "global",
        "international",
        "national",
        "super",
        "taiwan",
        "texas",
        "united",
        "western",
    ];
    let spaced = |text: &str| {
        let words: Vec<&str> = text
            .split(|letter: char| !letter.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .collect();
        format!(" {} ", words.join(" "))
    };
    let headline = spaced(headline);
    // "SHOP.TO" and "BTC-USD" are "SHOP" and "BTC" in headlines.
    let symbol = ticker.split(['.', '-']).next().unwrap_or(ticker);
    if symbol.len() > 1 && headline.contains(&format!(" {symbol} ")) {
        return true;
    }
    let headline = headline.to_lowercase();
    let has = |name: &str| {
        let name = spaced(name).to_lowercase();
        name.trim().len() > 1 && headline.contains(&name)
    };
    if ai_company(ticker).is_some_and(has) {
        return true;
    }
    company.map(short_company_name).is_some_and(|name| {
        let first = name.split_whitespace().next().unwrap_or_default();
        let distinct = first.len() > 4 && !COMMON.contains(&first.to_lowercase().as_str());
        has(&name) || (distinct && has(first))
    })
}

/// Whether a headline is about the stock or, for a fund, one of its holdings.
pub fn is_about(headline: &str, ticker: &str, company: Option<&str>) -> bool {
    headline_names(headline, ticker, company)
        || Fund::find(ticker).is_some_and(|fund| fund.named_in(headline))
}

/// How prompts introduce a stock: `NVDA (NVIDIA Corporation)`. For a fund it
/// says what is in it, as the model can't know.
pub fn subject(ticker: &str, company: Option<&str>) -> String {
    let holdings =
        Fund::find(ticker).map(|fund| format!("a fund that mainly holds {}", fund.holding_names()));
    let details: Vec<String> = company
        .map(str::to_string)
        .into_iter()
        .chain(holdings)
        .collect();
    if details.is_empty() {
        ticker.to_string()
    } else {
        format!("{ticker} ({})", details.join(", "))
    }
}

/// `Applied Optoelectronics, Inc.` -> `Applied Optoelectronics`, the way
/// headlines write it.
pub fn short_company_name(name: &str) -> String {
    let mut words: Vec<&str> = name
        .split(',')
        .next()
        .unwrap_or_default()
        .split_whitespace()
        .collect();
    while words.len() > 1
        && words.last().is_some_and(|word| {
            matches!(
                word.trim_end_matches('.').to_ascii_lowercase().as_str(),
                "inc"
                    | "corp"
                    | "corporation"
                    | "ltd"
                    | "limited"
                    | "plc"
                    | "co"
                    | "company"
                    | "holdings"
                    | "group"
                    | "n.v"
                    | "nv"
                    | "s.a"
                    | "sa"
                    | "ag"
                    | "se"
            )
        })
    {
        words.pop();
    }
    words.join(" ").replace('"', "")
}

fn lock_cache() -> MutexGuard<'static, Option<HashMap<String, CachedSearch>>> {
    CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn cached(query: &str) -> Option<Result<Vec<Story>, String>> {
    lock_cache()
        .as_ref()
        .and_then(|cache| cache.get(query))
        .filter(|cached| cached.fetched.elapsed() < CACHE_TTL)
        .map(|cached| cached.result.clone())
}

fn search(topic: &str, query: &str) -> Result<Vec<Story>, String> {
    cached(query).unwrap_or_else(|| search_now(topic, query))
}

fn search_now(topic: &str, query: &str) -> Result<Vec<Story>, String> {
    let result = download(query)
        .map(|feed| parse_feed(topic, &feed))
        .map_err(|err| format!("Google News search failed: {err}"));
    let mut cache = lock_cache();
    let cache = cache.get_or_insert_with(HashMap::new);
    cache.retain(|_, cached| cached.fetched.elapsed() < CACHE_TTL);
    cache.insert(
        query.to_string(),
        CachedSearch {
            fetched: Instant::now(),
            result: result.clone(),
        },
    );
    result
}

fn download(query: &str) -> Result<String, Box<dyn Error>> {
    let url = reqwest::Url::parse_with_params(
        RSS_SEARCH_URL,
        [
            ("q", format!("{query} when:2d").as_str()),
            ("hl", "en-US"),
            ("gl", "US"),
            ("ceid", "US:en"),
        ],
    )?;
    let response = net::http()
        .get(url)
        .timeout(REQUEST_TIMEOUT)
        .send()
        .map_err(|err| err.without_url())?;
    if !response.status().is_success() {
        return Err(io::Error::other(format!("HTTP {}", response.status())).into());
    }
    let feed = response.text().map_err(|err| err.without_url())?;
    // A consent or block page comes back as HTML with status 200.
    if !feed.contains("<rss") {
        return Err(io::Error::other("the reply was not a news feed").into());
    }
    Ok(feed)
}

pub fn parse_feed(topic: &str, feed: &str) -> Vec<Story> {
    feed.split("<item>")
        .skip(1)
        .filter_map(|item| {
            let title = tag_text(item, "title")?;
            let source = tag_text(item, "source")?;
            let published = tag_text(item, "pubDate")?;
            // Google appends the publisher to every title.
            let headline = title
                .strip_suffix(&format!(" - {source}"))
                .unwrap_or(&title)
                .trim()
                .to_string();
            if headline.is_empty() {
                return None;
            }
            Some(Story {
                topic: topic.to_string(),
                datetime: DateTime::parse_from_rfc2822(&published).ok()?.timestamp(),
                headline,
                source,
                url: tag_text(item, "link").unwrap_or_default(),
                impact: Impact::Unrated,
                reason: String::new(),
            })
        })
        .collect()
}

fn tag_text(item: &str, tag: &str) -> Option<String> {
    let start = item.find(&format!("<{tag}"))?;
    let rest = &item[start..];
    let rest = &rest[rest.find('>')? + 1..];
    let text = rest[..rest.find(&format!("</{tag}>"))?].trim();
    let text = text
        .strip_prefix("<![CDATA[")
        .and_then(|text| text.strip_suffix("]]>"))
        .unwrap_or(text);
    Some(decode_named_entities(text))
}

pub fn decode_named_entities(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
}

fn publisher_rank(source: &str) -> Option<u8> {
    let source = source.trim().to_lowercase().replace('’', "'");
    PUBLISHERS
        .iter()
        .find(|(name, _)| *name == source)
        .map(|(_, rank)| *rank)
}

pub fn is_filler(headline: &str) -> bool {
    let headline = headline.to_lowercase().replace('’', "'");
    FILLER.iter().any(|phrase| headline.contains(phrase))
}

pub fn key_words(headline: &str) -> HashSet<String> {
    headline
        .to_lowercase()
        .split(|letter: char| !letter.is_alphanumeric())
        .filter(|word| word.len() > 2)
        .map(str::to_string)
        .collect()
}

/// True when two headlines share most of their words.
pub fn same_story(left: &HashSet<String>, right: &HashSet<String>) -> bool {
    let shared = left.intersection(right).count();
    let smaller = left.len().min(right.len());
    smaller > 0 && shared * 10 >= smaller * 6 && shared >= 3
}

/// True when two headlines tell the same story.
pub fn same_headline(left: &str, right: &str) -> bool {
    same_story(&key_words(left), &key_words(right))
}

/// The newest market stories from listed publishers, without repeats, for the
/// Market News panel. The model does not judge these.
pub fn latest_headlines(stories: &[Story], now: i64) -> Vec<Story> {
    let mut latest: Vec<&Story> = stories
        .iter()
        .filter(|story| {
            story.topic != COMPANY_TOPIC
                && now.saturating_sub(story.datetime) <= MAX_AGE_SECONDS
                && publisher_rank(&story.source).is_some()
                && !is_filler(&story.headline)
        })
        .collect();
    latest.sort_by_key(|story| std::cmp::Reverse(story.datetime));
    let mut seen: Vec<HashSet<String>> = Vec::new();
    let mut kept = Vec::new();
    for story in latest {
        let words = key_words(&story.headline);
        if seen.iter().any(|other| same_story(other, &words)) {
            continue;
        }
        seen.push(words);
        kept.push(story.clone());
        if kept.len() == MAX_HEADLINES {
            break;
        }
    }
    kept
}

/// Applies the publisher, age, headline and duplicate rules, then keeps each
/// topic's best stories: those about the stock on screen first, then by
/// publisher and age.
pub fn select_candidates(
    ticker: &str,
    company: Option<&str>,
    stories: Vec<Story>,
    now: i64,
) -> Vec<Story> {
    let company_limit = match Fund::find(ticker) {
        Some(_) => MAX_FUND_STORIES,
        None => MAX_COMPANY_STORIES,
    };
    let mut ranked: Vec<(u8, Story)> = stories
        .into_iter()
        .filter(|story| {
            (0..=MAX_AGE_SECONDS).contains(&now.saturating_sub(story.datetime).max(0))
                && !is_filler(&story.headline)
        })
        .filter_map(|story| Some((publisher_rank(&story.source)?, story)))
        .collect();
    let topic_order = |name: &str| {
        TOPICS
            .iter()
            .position(|topic| topic.name == name)
            .map_or(0, |index| index + 1)
    };
    ranked.sort_by_key(|(rank, story)| {
        (
            topic_order(&story.topic),
            !is_about(&story.headline, ticker, company),
            *rank,
            std::cmp::Reverse(story.datetime),
        )
    });

    let mut seen: Vec<HashSet<String>> = Vec::new();
    let mut kept_per_topic: HashMap<String, usize> = HashMap::new();
    let mut kept = Vec::new();
    for (_, story) in ranked {
        let limit = TOPICS
            .iter()
            .find(|topic| topic.name == story.topic)
            .map_or(company_limit, |topic| topic.limit);
        let count = kept_per_topic.entry(story.topic.clone()).or_default();
        let words = key_words(&story.headline);
        if *count >= limit || seen.iter().any(|other| same_story(other, &words)) {
            continue;
        }
        *count += 1;
        seen.push(words);
        kept.push(story);
        if kept.len() == MAX_CANDIDATES {
            break;
        }
    }
    kept
}

/// Has the local model judge every story for its effect on the stock, and
/// keeps the strongest. Each headline is judged on its own: in a shared list
/// a small model's scores swing with whatever else is on it. `on_pick` gets
/// each story that makes it as soon as it is judged.
pub fn screen(
    purpose: Purpose,
    ticker: &str,
    company: Option<&str>,
    candidates: &[Story],
    on_pick: impl Fn(&Story) + Sync,
) -> Result<Vec<Story>, String> {
    let subject = subject(ticker, company);
    let scored = run_parallel(PARALLEL_JUDGES, candidates.len(), |index| {
        let story = &candidates[index];
        complete_in_form(
            purpose,
            &screen_prompt(ticker, company, story),
            SCREEN_MAX_TOKENS,
            SCREEN_GRAMMAR,
        )
        .map_err(|err| err.to_string())
        .map(|answer| {
            let scored = parse_judgement(&answer, story, &subject);
            if let Some((score, story)) = &scored
                && is_major(*score, story)
            {
                on_pick(story);
            }
            scored
        })
    });
    let scored: Vec<Option<(u8, Story)>> = scored.into_iter().collect::<Result<_, _>>()?;
    let scored: Vec<(u8, Story)> = scored.into_iter().flatten().collect();
    if scored.is_empty() && !candidates.is_empty() {
        return Err("the model's answers could not be read".to_string());
    }
    Ok(strongest(scored))
}

/// Runs `job` for every index on `threads` threads; results keep index order.
pub fn run_parallel<T: Send>(
    threads: usize,
    count: usize,
    job: impl Fn(usize) -> T + Sync,
) -> Vec<T> {
    let next = AtomicUsize::new(0);
    let results = Mutex::new(Vec::with_capacity(count));
    thread::scope(|scope| {
        for _ in 0..threads.min(count) {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    if index >= count {
                        break;
                    }
                    let result = job(index);
                    results
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .push((index, result));
                }
            });
        }
    });
    let mut results = results
        .into_inner()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    results.sort_by_key(|(index, _)| *index);
    results.into_iter().map(|(_, result)| result).collect()
}

fn is_major(score: u8, story: &Story) -> bool {
    let minimum = if story.topic == COMPANY_TOPIC {
        MIN_SCORE_COMPANY
    } else {
        MIN_SCORE
    };
    score >= minimum
}

fn strongest(mut scored: Vec<(u8, Story)>) -> Vec<Story> {
    scored.retain(|(score, story)| is_major(*score, story));
    scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    scored.truncate(MAX_PICKS);
    scored.into_iter().map(|(_, story)| story).collect()
}

/// The form of a judgement. A headline that isn't about an event ends after
/// its first line, so nothing can be read into it.
const SCREEN_GRAMMAR: &str = r#"root ::= "KIND: " ("OPINION" | "PRICE RECAP" | "UNRELATED" | event)
event ::= "EVENT\nWHO: " who "\nMEANS: " text "\nEFFECT: " ("GOOD" | "BAD" | "UNCLEAR") "\nSIZE: " ("BIG" | "CLEAR" | "SMALL")
who ::= "ITSELF" | "CUSTOMER" | "SUPPLIER" | "RIVAL" | "REGULATOR" | "MARKET PRICES" | "WORLD"
text ::= [^\n<>{}]{8,110}
"#;

/// Asks small questions with fixed answers, each building on the one before.
/// Asked straight for a score, a small model calls most news mixed.
fn screen_prompt(ticker: &str, company: Option<&str>, story: &Story) -> String {
    // The headline comes last so the server can reuse the rest from its cache.
    format!(
        "You check one headline for a trader who owns {subject}.\n\
Use only the headline. Never add names, numbers or events that are not in it.\n\
\n\
Answer in this order, one line each:\n\
KIND: EVENT if something happened, was decided or was reported. OPINION if it is advice, a \
prediction by an analyst or investor, a question or a list. PRICE RECAP if it only says how \
{ticker}'s shares moved. UNRELATED if it has no clear link to {ticker}'s business. For anything \
but EVENT, stop here.\n\
WHO: who acts: ITSELF{holdings}, CUSTOMER, SUPPLIER, RIVAL, REGULATOR, MARKET PRICES (prices of \
what the industry sells or uses) or WORLD (war, disaster, economy)\n\
MEANS: under 14 words, what this does to {ticker}'s sales, costs or freedom to operate\n\
EFFECT: GOOD, BAD or UNCLEAR for {ticker}, matching MEANS\n\
War, attacks and halted production are BAD unless {ticker} sells what becomes scarce. When what \
{ticker} itself sells is sold out, scarce or dearer, that is GOOD, also when a rival says so.\n\
SIZE: BIG if it can move the shares several percent, CLEAR if it plainly matters, SMALL if it \
hardly matters\n\
\n\
Headline: {headline} ({source})",
        subject = subject(ticker, company),
        holdings = if Fund::find(ticker).is_some() {
            " (or a company it mainly holds)"
        } else {
            ""
        },
        headline = story.headline,
        source = story.source,
    )
}

/// Words that show a reason is a guess, which is no ground for good or bad.
const GUESSES: [&str; 6] = [
    "could",
    "may",
    "might",
    "possibly",
    "potential",
    "potentially",
];

/// The model can talk itself into a good side of these ("more demand for US
/// chips"). They are never counted as good news.
const DISASTERS: [&str; 16] = [
    "attack",
    "attacks",
    "blockade",
    "bomb",
    "bombing",
    "conflict",
    "earthquake",
    "explosion",
    "invade",
    "invades",
    "invasion",
    "missile",
    "missiles",
    "terror",
    "war",
    "wars",
];

fn has_word(text: &str, words: &[&str]) -> bool {
    text.to_lowercase()
        .split(|letter: char| !letter.is_alphanumeric())
        .any(|word| words.contains(&word))
}

/// Reads a judgement strictly. `None` when a line is missing or has a value
/// that isn't allowed; score 0 for what isn't news about the stock.
fn parse_judgement(answer: &str, story: &Story, subject: &str) -> Option<(u8, Story)> {
    let field = |name| answer_field(answer, name).map(str::to_ascii_uppercase);
    match field("KIND")?.as_str() {
        "EVENT" => {}
        "OPINION" | "PRICE RECAP" | "UNRELATED" => return Some((0, story.clone())),
        _ => return None,
    }
    let (itself, who) = match field("WHO")?.as_str() {
        "ITSELF" => (true, "news from the company itself"),
        "CUSTOMER" => (false, "news about a customer"),
        "SUPPLIER" => (false, "news about a supplier"),
        "RIVAL" => (false, "news about a rival"),
        "REGULATOR" => (false, "a decision by an authority"),
        "MARKET PRICES" => (false, "prices in its industry"),
        "WORLD" => (false, "world events"),
        _ => return None,
    };
    let impact = match field("EFFECT")?.as_str() {
        "GOOD" => Impact::Up,
        "BAD" => Impact::Down,
        "UNCLEAR" => Impact::Mixed,
        _ => return None,
    };
    let score = match field("SIZE")?.as_str() {
        "BIG" => 9,
        "CLEAR" => 7,
        "SMALL" => 3,
        _ => return None,
    };
    let reason = answer_field(answer, "MEANS")?;
    let known = format!("{} {} {subject}", story.headline, story.source);
    let invented = made_up(reason, &known);
    // The model sometimes repeats the form instead of filling it in.
    let echo = ["GOOD", "BAD", "UNCLEAR", "N/A", "under 14"]
        .iter()
        .any(|word| reason.starts_with(word));
    let guess = has_word(reason, &GUESSES);
    let disaster = impact == Impact::Up && has_word(&story.headline, &DISASTERS);
    let story = Story {
        impact: if invented || guess || disaster {
            Impact::Mixed
        } else {
            impact
        },
        // Who acted is all that is left of a reason that can't be used.
        reason: if invented || echo || reason.is_empty() {
            who
        } else {
            reason
        }
        .to_string(),
        ..story.clone()
    };
    Some((score + u8::from(itself), story))
}

/// Keeps looking for stories published after a ticker was loaded.
pub struct Watch {
    ticker: String,
    company: Option<String>,
    seen: HashSet<String>,
    next_topic: usize,
    next_query: usize,
}

impl Watch {
    /// `stories` is everything the first searches returned.
    pub fn new(ticker: &str, company: Option<&str>, stories: &[Story]) -> Self {
        Self {
            ticker: ticker.to_string(),
            company: company.map(str::to_string),
            seen: stories.iter().map(|story| story.headline.clone()).collect(),
            next_topic: 0,
            next_query: 0,
        }
    }

    /// Searches for the company and the next few topics, and passes on new
    /// stories that could move the stock. Returns the new headlines for the
    /// Market News panel. After a failed check the same story can come again.
    pub fn check(
        &mut self,
        purpose: Purpose,
        on_pick: impl Fn(&Story) + Sync,
    ) -> Result<Vec<Story>, String> {
        let company = self.company.as_deref();
        // A fund has several; one at a time keeps the number of searches down.
        let queries = company_queries(&self.ticker, company);
        let query = &queries[self.next_query % queries.len()];
        let mut found = search_now(COMPANY_TOPIC, query)?;
        for step in 0..TOPICS_PER_CHECK {
            let topic = &TOPICS[(self.next_topic + step) % TOPICS.len()];
            found.extend(search_now(topic.name, topic.query)?);
        }
        self.next_topic = (self.next_topic + TOPICS_PER_CHECK) % TOPICS.len();
        self.next_query += 1;

        let now = Utc::now().timestamp();
        let new = self.unseen(&found, now);
        screen(purpose, &self.ticker, company, &new, on_pick)?;
        let mut headlines = latest_headlines(&found, now);
        headlines.retain(|story| !self.seen.contains(&story.headline));
        // Only now, so that a failed check looks at them again.
        self.seen
            .extend(found.into_iter().map(|story| story.headline));
        Ok(headlines)
    }

    fn unseen(&self, found: &[Story], now: i64) -> Vec<Story> {
        let new = found
            .iter()
            .filter(|story| {
                now - story.datetime <= NEW_STORY_SECONDS && !self.seen.contains(&story.headline)
            })
            .cloned()
            .collect();
        select_candidates(&self.ticker, self.company.as_deref(), new, now)
    }
}

/// How long to wait after a check: longer when Google has started refusing.
pub fn wait_after<T>(result: &Result<T, String>) -> Duration {
    if is_refusal(result) {
        PAUSE_WHEN_BLOCKED
    } else {
        CHECK_INTERVAL
    }
}

fn is_refusal<T>(result: &Result<T, String>) -> bool {
    result
        .as_ref()
        .is_err_and(|err| ["429", "403", "503"].iter().any(|code| err.contains(code)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn story(topic: &str, headline: &str, source: &str, datetime: i64) -> Story {
        Story {
            topic: topic.to_string(),
            datetime,
            headline: headline.to_string(),
            source: source.to_string(),
            url: String::new(),
            impact: Impact::Unrated,
            reason: String::new(),
        }
    }

    #[test]
    fn parse_feed_reads_items_and_strips_the_publisher() {
        let feed = r#"<rss><channel><title>x</title><item><title>S&amp;P 500 slides - Barron&#39;s</title><link>https://n/1</link><pubDate>Tue, 22 Dec 2026 23:13:09 GMT</pubDate><source url="https://b">Barron&#39;s</source></item><item><title>No date - X</title><source>X</source></item></channel></rss>"#;
        let stories = parse_feed("FED", feed);
        assert_eq!(stories.len(), 1);
        assert_eq!(stories[0].headline, "S&P 500 slides");
        assert_eq!(stories[0].source, "Barron's");
        assert_eq!(stories[0].datetime, 1_797_981_189);
        assert_eq!(stories[0].url, "https://n/1");
    }

    #[test]
    fn candidates_drop_untrusted_old_filler_and_repeated_stories() {
        let now = 1_000_000;
        let kept = select_candidates(
            "AAOI",
            Some("Applied Optoelectronics, Inc."),
            vec![
                story(
                    "AI CHIPS",
                    "Congress passes bill tightening chip export controls",
                    "CNBC",
                    now - 50,
                ),
                story(
                    "EXPORT CURBS",
                    "Congress passes chip export controls bill",
                    "Reuters",
                    now - 60,
                ),
                story(
                    "AI CHIPS",
                    "Nvidia wins large order from Oracle",
                    "Some Blog",
                    now,
                ),
                story(
                    "AI CHIPS",
                    "Nvidia or AMD: which is the better buy?",
                    "Reuters",
                    now,
                ),
                story(
                    "MEMORY",
                    "Micron raises HBM output",
                    "Reuters",
                    now - MAX_AGE_SECONDS - 1,
                ),
                story(
                    "MEMORY",
                    "Samsung delays new HBM factory line",
                    "Reuters",
                    now,
                ),
                story(
                    "COMPANY",
                    "Applied Optoelectronics signs Microsoft supply deal",
                    "Reuters",
                    now,
                ),
            ],
            now,
        );
        let headlines: Vec<&str> = kept.iter().map(|story| story.headline.as_str()).collect();
        assert_eq!(
            headlines,
            [
                "Applied Optoelectronics signs Microsoft supply deal",
                "Congress passes bill tightening chip export controls",
                "Samsung delays new HBM factory line",
            ]
        );
    }

    #[test]
    fn market_headlines_are_trusted_newest_first_and_not_repeated() {
        let now = 1_000_000;
        let latest = latest_headlines(
            &[
                story("FED", "Fed holds rates steady today", "Reuters", now - 90),
                story(
                    "OIL & WAR",
                    "Oil jumps after pipeline blast",
                    "CNBC",
                    now - 10,
                ),
                story("ECONOMY", "Fed holds rates steady", "CNBC", now - 95),
                story("FED", "Bonds rally on soft data", "Some Blog", now),
                story("COMPANY", "AAOI wins large order", "Reuters", now),
            ],
            now,
        );
        let headlines: Vec<&str> = latest.iter().map(|story| story.headline.as_str()).collect();
        assert_eq!(
            headlines,
            [
                "Oil jumps after pipeline blast",
                "Fed holds rates steady today"
            ]
        );
    }

    #[test]
    fn a_topic_keeps_its_best_publishers_up_to_its_limit() {
        let kept = select_candidates(
            "AAOI",
            Some("Applied Optoelectronics, Inc."),
            vec![
                story(
                    "TAIWAN",
                    "Island drills begin near Taipei harbour",
                    "Yahoo Finance",
                    100,
                ),
                story(
                    "TAIWAN",
                    "Beijing announces blockade exercise",
                    "Reuters",
                    90,
                ),
            ],
            100,
        );
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].source, "Reuters");
    }

    #[test]
    fn judgements_are_read_strictly_and_rank_the_stories() {
        let rates = story("FED", "Fed raises rates", "Reuters", 1);
        let orders = story("COMPANY", "Nvidia cuts orders by 10%", "Reuters", 1);
        let judge = |story: &Story, who: &str, means: &str, effect: &str, size: &str| {
            let answer =
                format!("KIND: EVENT\nWHO: {who}\nMEANS: {means}\nEFFECT: {effect}\nSIZE: {size}");
            parse_judgement(&answer, story, "NVDA (NVIDIA Corporation)")
        };
        let picks = strongest(vec![
            judge(&rates, "WORLD", "borrowing costs more", "UNCLEAR", "CLEAR").unwrap(),
            judge(&orders, "**Itself**", "it sells 10% less.", "Bad", "BIG").unwrap(),
            judge(&rates, "WORLD", "hardly anything", "BAD", "SMALL").unwrap(),
            parse_judgement("KIND: OPINION", &orders, "NVDA").unwrap(),
        ]);
        assert_eq!(picks.len(), 2);
        assert_eq!(picks[0].headline, "Nvidia cuts orders by 10%");
        assert_eq!(picks[0].impact, Impact::Down);
        assert_eq!(picks[0].reason, "it sells 10% less");
        assert_eq!(picks[1].impact, Impact::Mixed);

        // Anything outside the form is no judgement at all.
        assert!(judge(&rates, "SOMEONE", "x", "GOOD", "BIG").is_none());
        assert!(judge(&rates, "WORLD", "x", "GREAT", "BIG").is_none());
        assert!(judge(&rates, "WORLD", "x", "GOOD", "9").is_none());
        assert!(parse_judgement("KIND: EVENT\nEFFECT: GOOD", &rates, "").is_none());
        assert!(parse_judgement("hello", &rates, "").is_none());
    }

    #[test]
    fn a_judgement_with_a_made_up_reason_takes_no_side() {
        let ban = story("CURBS", "US bans chip sales to China", "Reuters", 1);
        let reason = |means: &str| {
            let answer =
                format!("KIND: EVENT\nWHO: REGULATOR\nMEANS: {means}\nEFFECT: BAD\nSIZE: BIG");
            let (_, story) = parse_judgement(&answer, &ban, "NVDA (NVIDIA Corporation)").unwrap();
            (story.impact, story.reason)
        };
        let sound = "NVIDIA loses sales in China";
        assert_eq!(reason(sound), (Impact::Down, sound.to_string()));
        let replaced = (Impact::Mixed, "a decision by an authority".to_string());
        assert_eq!(reason("it loses 20% of sales"), replaced);
        assert_eq!(reason("it loses sales to Huawei"), replaced);
    }

    #[test]
    fn disasters_are_never_good_news_and_guesses_take_no_side() {
        let judge = |headline: &str, means: &str, effect: &str| {
            let story = story("COMPANY", headline, "WSJ", 1);
            let answer =
                format!("KIND: EVENT\nWHO: WORLD\nMEANS: {means}\nEFFECT: {effect}\nSIZE: BIG");
            parse_judgement(&answer, &story, "AAPL (Apple Inc.)")
                .unwrap()
                .1
                .impact
        };
        let taiwan = "Trump warns Chinese invasion of Taiwan \u{2018}inevitable\u{2019}";
        assert_eq!(
            judge(taiwan, "more demand for its chips", "GOOD"),
            Impact::Mixed
        );
        assert_eq!(judge(taiwan, "its suppliers stop", "BAD"), Impact::Down);
        assert_eq!(
            judge("Fed cuts rates", "it could sell more", "GOOD"),
            Impact::Mixed
        );
        assert_eq!(
            judge("Fed cuts rates", "it borrows for less", "GOOD"),
            Impact::Up
        );
        // Whole words only.
        assert_eq!(
            judge("Warner orders phones", "it sells more", "GOOD"),
            Impact::Up
        );
    }

    #[test]
    fn a_weaker_story_is_enough_when_it_is_about_the_company() {
        let weak = |topic| vec![(MIN_SCORE_COMPANY, story(topic, "x", "Reuters", 1))];
        assert_eq!(strongest(weak(COMPANY_TOPIC)).len(), 1);
        assert!(strongest(weak("OPTICS")).is_empty());
    }

    #[test]
    fn a_watch_reports_only_unseen_recent_stories() {
        let now = 1_000_000;
        let old = story("FED", "Fed holds rates steady today", "Reuters", now - 60);
        let watch = Watch::new("AAOI", None, std::slice::from_ref(&old));
        let new = watch.unseen(
            &[
                old,
                story(
                    "AI CHIPS",
                    "Trump signs AI chip export control bill",
                    "Reuters",
                    now - 30,
                ),
                story(
                    "OPTICS",
                    "Lumentum lifts its sales outlook",
                    "Reuters",
                    now - NEW_STORY_SECONDS - 1,
                ),
            ],
            now,
        );
        assert_eq!(new.len(), 1);
        assert_eq!(new[0].headline, "Trump signs AI chip export control bill");
    }

    #[test]
    fn a_watch_backs_off_when_google_blocks_it() {
        assert_eq!(wait_after(&Ok(())), CHECK_INTERVAL);
        assert_eq!(wait_after::<()>(&Err("timed out".into())), CHECK_INTERVAL);
        assert_eq!(
            wait_after::<()>(&Err("HTTP 429 Too Many".into())),
            PAUSE_WHEN_BLOCKED
        );
    }

    #[test]
    fn company_query_uses_the_name_headlines_use() {
        assert_eq!(
            company_query("AAOI", Some("Applied Optoelectronics, Inc.")),
            r#""Applied Optoelectronics" OR "AAOI stock""#
        );
        assert_eq!(short_company_name("NVIDIA Corporation"), "NVIDIA");
        assert_eq!(company_query("SPY", None), r#""SPY stock""#);
    }

    #[test]
    fn a_funds_stories_are_about_its_holdings() {
        assert_eq!(company_queries("NVDA", None).len(), 1);
        assert_eq!(company_queries("DRAM", None).len(), 3);
        assert_eq!(subject("SPY", None), "SPY");
        assert!(subject("DRAM", Some("Roundhill Memory ETF")).contains("mainly holds Micron, SK"));

        // The newer stories of better publishers don't push out the one that
        // names a holding.
        let mut stories: Vec<Story> = ["Rare earths", "Tariff truce", "Dutch tools", "Gulf deal"]
            .iter()
            .chain(&["Senate vote", "Lobby spending"])
            .map(|subject| story("EXPORT CURBS", subject, "Reuters", 100))
            .collect();
        let hynix = "SK hynix sinks on China chip bill";
        stories.push(story("EXPORT CURBS", hynix, "Yahoo Finance", 50));
        let first = |ticker| select_candidates(ticker, None, stories.clone(), 100)[0].clone();
        assert_eq!(first("DRAM").headline, hynix);
        assert_ne!(first("NVDA").headline, hynix);
    }

    fn labelled(text: &str) -> Vec<Vec<&str>> {
        text.lines()
            .skip(1)
            .map(|line| line.split('\t').collect())
            .collect()
    }

    /// The prompts were tuned on these, so a score on them flatters.
    const TUNING: &str = include_str!("../../tests/fixtures/headlines.tsv");
    /// Never look at the misses here to change a prompt. The headlines are
    /// invented, and an agent chose their labels: no person has checked them.
    const HELD_OUT: &str = include_str!("../../tests/fixtures/headlines_heldout.tsv");

    /// Wilson's score interval for `right` of `all`, at 95%.
    fn wilson(right: usize, all: usize) -> (f64, f64) {
        const Z: f64 = 1.959_964;
        if all == 0 {
            return (0.0, 1.0);
        }
        let (n, share) = (all as f64, right as f64 / all as f64);
        let scale = 1.0 + Z * Z / n;
        let middle = (share + Z * Z / (2.0 * n)) / scale;
        let half = Z / scale * (share * (1.0 - share) / n + Z * Z / (4.0 * n * n)).sqrt();
        ((middle - half).max(0.0), (middle + half).min(1.0))
    }

    #[test]
    fn the_interval_matches_known_values() {
        let close = |(low, high): (f64, f64), wanted: (f64, f64)| {
            assert!((low - wanted.0).abs() < 5e-4 && (high - wanted.1).abs() < 5e-4);
        };
        // Worked out by hand from the formula.
        close(wilson(51, 60), (0.7389, 0.9190));
        // With none right the upper end is z^2 / (n + z^2).
        close(wilson(0, 10), (0.0, 0.2775));
        close(wilson(10, 10), (0.7225, 1.0));
        assert_eq!(wilson(0, 0), (0.0, 1.0));
    }

    #[test]
    fn the_held_out_headlines_are_new_and_marked_as_unreviewed() {
        let (tuning, held_out) = (labelled(TUNING), labelled(HELD_OUT));
        assert!(held_out.len() >= 100);
        for case in &held_out {
            assert_eq!(case.len(), 6, "{case:?}");
            assert!(["good", "bad", "unclear", "none"].contains(&case[0]));
            assert_eq!(case[5], "agent-made, unreviewed");
            assert!(
                tuning
                    .iter()
                    .all(|old| old[3] != case[3] && old[1] != case[1])
            );
        }
    }

    /// Counts how often the model gets labelled made-up headlines right:
    /// `cargo test --release live_sentiment -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs the local model"]
    fn live_sentiment() {
        crate::api::mlx::ensure_llm_ready(|_| {}).unwrap();
        let (right, all, opposite) = score_headlines("Tuning set", &labelled(TUNING), true);
        assert!(right * 10 >= all * 8 && opposite <= 3);
    }

    /// The score on headlines the prompts were not tuned on, one at a time so
    /// that a dashboard sharing the server hardly notices:
    /// `cargo test live_held_out -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs the local model"]
    fn live_held_out() {
        crate::api::mlx::ensure_llm_ready(|_| {}).unwrap();
        score_headlines(
            "Held-out set, labels unreviewed",
            &labelled(HELD_OUT),
            false,
        );
    }

    /// How many were right, of how many, and how many the wrong way round.
    fn score_headlines(name: &str, cases: &[Vec<&str>], show_misses: bool) -> (usize, usize, u32) {
        // Only the held-out run hides its misses, and it can wait.
        let (judges, purpose) = if show_misses {
            (PARALLEL_JUDGES, Purpose::User)
        } else {
            (1, Purpose::Background)
        };
        let answers = run_parallel(judges, cases.len(), |index| {
            let case = &cases[index];
            let story = story("COMPANY", case[3], case[4], 1);
            let prompt = screen_prompt(case[1], Some(case[2]), &story);
            let answer =
                complete_in_form(purpose, &prompt, SCREEN_MAX_TOKENS, SCREEN_GRAMMAR).unwrap();
            let (score, story) =
                parse_judgement(&answer, &story, &subject(case[1], Some(case[2]))).unwrap();
            (
                if score < MIN_SCORE {
                    Impact::Unrated
                } else {
                    story.impact
                },
                answer,
            )
        });
        let (mut right, mut opposite) = (0, 0);
        for (case, (impact, answer)) in cases.iter().zip(&answers) {
            let wanted = match case[0] {
                "good" => Impact::Up,
                "bad" => Impact::Down,
                "unclear" => Impact::Mixed,
                _ => Impact::Unrated,
            };
            if *impact == wanted {
                right += 1;
                continue;
            }
            opposite += u32::from(matches!(
                (wanted, impact),
                (Impact::Up, Impact::Down) | (Impact::Down, Impact::Up)
            ));
            if !show_misses {
                continue;
            }
            let answer = answer.replace('\n', " / ");
            println!(
                "{} not {impact:?}: {} {}\n    {answer}",
                case[0], case[1], case[3]
            );
        }
        println!(
            "{name}: {right} of {} right (95% interval {:.0}% to {:.0}%), {opposite} the wrong \
             way round",
            cases.len(),
            wilson(right, cases.len()).0 * 100.0,
            wilson(right, cases.len()).1 * 100.0,
        );
        (right, cases.len(), opposite)
    }

    /// Prints what Market Movers shows for a stock:
    /// `cargo test live_movers -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs the network and the local model"]
    fn live_movers() {
        let ticker = std::env::var("ROMINALS_TEST_TICKERS").unwrap_or_else(|_| "DRAM".into());
        crate::api::mlx::ensure_llm_ready(|_| {}).unwrap();
        let mut stories = fetch_company_stories(&ticker, None).unwrap();
        stories.extend(fetch_topic_stories().unwrap());
        let candidates = select_candidates(&ticker, None, stories, Utc::now().timestamp());
        println!("== {ticker}: {} judged", candidates.len());
        for story in screen(Purpose::User, &ticker, None, &candidates, |_| {}).unwrap() {
            println!(
                "{:?} [{}] {} ({})\n     {}",
                story.impact, story.topic, story.headline, story.source, story.reason
            );
        }
    }
}
