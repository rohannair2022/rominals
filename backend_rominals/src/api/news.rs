//! News items in a typed form, from Finnhub and the RSS feeds.

use super::finnhub::FinnhubClient;
use chrono::{Duration as ChronoDuration, Utc};
use serde_json::Value;
use std::error::Error;
use std::time::Duration;

/// How often the dashboard looks for new Finnhub stories.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(60);
pub const MARKET_NEWS_TITLE: &str = "Market News (General)";
pub const COMPANY_NEWS_TITLE: &str = "Company News";

/// Sites left out of the news, mostly stock tips and commentary. Their stories are dropped wherever they
/// come from, since Google News and Finnhub also carry them. Written in lower
/// case with only letters and digits, because sources spell the names
/// differently ("SeekingAlpha", "Seeking Alpha").
const BLOCKED_SOURCES: [&str; 13] = [
    "seekingalpha",
    "investingcom",
    "motleyfool",
    "oilprice",
    "benzinga",
    "247wallst",
    "zacks",
    "tipranks",
    "investorplace",
    "simplywallst",
    "gurufocus",
    "stockstory",
    "marketwatch",
];
const BLOCKED_SITES: [&str; 14] = [
    "seekingalpha.com",
    "investing.com",
    "fool.com",
    "fool.ca",
    "oilprice.com",
    "benzinga.com",
    "247wallst.com",
    "zacks.com",
    "tipranks.com",
    "investorplace.com",
    "simplywall.st",
    "gurufocus.com",
    "stockstory.org",
    "marketwatch.com",
];

/// Whether a story comes from one of the blocked sites, by name or by link.
pub fn is_blocked(source: &str, url: &str) -> bool {
    let name: String = source
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect();
    if BLOCKED_SOURCES.iter().any(|site| name.starts_with(site))
        || name.starts_with("themotleyfool")
    {
        return true;
    }
    let host = reqwest::Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_lowercase))
        .unwrap_or_default();
    BLOCKED_SITES.iter().any(|site| {
        host.strip_suffix(site)
            .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
    })
}

/// Takes the blocked sites' stories out of a Finnhub news response.
pub fn without_blocked(mut response: Value) -> Value {
    if let Some(rows) = response.as_array_mut() {
        rows.retain(|row| {
            !is_blocked(
                row["source"].as_str().unwrap_or_default(),
                row["url"].as_str().unwrap_or_default(),
            )
        });
    }
    response
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct NewsItem {
    /// Finnhub's id, or the news database's for stories read from it.
    pub id: i64,
    /// When it was published, in UTC Unix seconds. 0 when the feed didn't say.
    pub datetime: i64,
    pub headline: String,
    pub summary: String,
    pub source: String,
    pub url: String,
    /// Ticker(s) Finnhub ties the story to; empty for general market news.
    pub related: String,
    pub category: String,
    /// The RSS or Atom feed it came from; empty for Finnhub.
    pub feed_url: String,
    /// When Rominals first saw it, in UTC Unix seconds. 0 until it is saved.
    pub first_seen_at: i64,
}

impl NewsItem {
    /// When it was published or, failing that, first seen.
    pub fn time(&self) -> i64 {
        if self.datetime > 0 {
            self.datetime
        } else {
            self.first_seen_at
        }
    }

    pub fn age_seconds(&self, now_unix: i64) -> i64 {
        now_unix.saturating_sub(self.time())
    }
}

/// How long ago something happened, like `12m ago`. Empty without a time.
pub fn age(time: i64, now: i64) -> String {
    let minutes = now.saturating_sub(time).max(0) / 60;
    match minutes {
        _ if time <= 0 => String::new(),
        0 => "just now".to_string(),
        1..60 => format!("{minutes}m ago"),
        60..1440 => format!("{}h ago", minutes / 60),
        _ => format!("{}d ago", minutes / 1440),
    }
}

/// Reads a Finnhub `/news` or `/company-news` response. Entries without an
/// id or headline are skipped.
pub fn parse_news(value: &Value) -> Vec<NewsItem> {
    let text = |entry: &Value, key: &str| {
        entry[key]
            .as_str()
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    };
    value
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| {
                    let id = entry["id"].as_i64()?;
                    let headline = text(entry, "headline");
                    if headline.is_empty() {
                        return None;
                    }
                    Some(NewsItem {
                        id,
                        datetime: entry["datetime"].as_i64().unwrap_or(0),
                        headline,
                        summary: text(entry, "summary"),
                        source: text(entry, "source"),
                        url: text(entry, "url"),
                        related: text(entry, "related"),
                        category: text(entry, "category"),
                        ..NewsItem::default()
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn fetch_market_news(client: &FinnhubClient) -> Result<Vec<NewsItem>, Box<dyn Error>> {
    Ok(parse_news(&client.news("general")?))
}

pub fn fetch_company_news(
    client: &FinnhubClient,
    symbol: &str,
    lookback_days: i64,
) -> Result<Vec<NewsItem>, Box<dyn Error>> {
    Ok(parse_news(&recent_company_news(
        client,
        symbol,
        lookback_days,
    )?))
}

/// The latest rows for both news panels, by panel title. `None` marks a failed
/// request; its error is dropped because it can contain the API key.
pub fn fetch_latest_rows(
    client: &FinnhubClient,
    symbol: &str,
) -> [(&'static str, Option<Vec<Value>>); 2] {
    let rows = |result: Result<Value, Box<dyn Error>>| match result {
        Ok(Value::Array(rows)) => Some(rows),
        _ => None,
    };
    [
        (MARKET_NEWS_TITLE, rows(client.news("general"))),
        (
            COMPANY_NEWS_TITLE,
            rows(recent_company_news(client, symbol, 2)),
        ),
    ]
}

fn recent_company_news(
    client: &FinnhubClient,
    symbol: &str,
    lookback_days: i64,
) -> Result<Value, Box<dyn Error>> {
    let today = Utc::now().date_naive();
    let from = today - ChronoDuration::days(lookback_days.max(1));
    client.company_news(
        symbol,
        &from.format("%Y-%m-%d").to_string(),
        &today.format("%Y-%m-%d").to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_news_reads_fields_and_skips_incomplete_entries() {
        let value = json!([
            {"id": 7, "datetime": 1700000000, "headline": " Fed holds rates ",
             "summary": "s", "source": "Reuters", "url": "https://x", "related": "", "category": "top news"},
            {"id": 8, "headline": ""},
            {"headline": "no id"}
        ]);
        let items = parse_news(&value);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, 7);
        assert_eq!(items[0].headline, "Fed holds rates");
        assert_eq!(items[0].source, "Reuters");
        assert_eq!(items[0].age_seconds(1700000060), 60);
    }

    #[test]
    fn blocked_sites_are_matched_by_name_or_link() {
        for (source, url) in [
            ("SeekingAlpha", ""),
            ("Seeking Alpha", ""),
            ("Investing.com", ""),
            ("The Motley Fool", ""),
            ("Motley Fool Canada", ""),
            ("24/7 Wall St.", ""),
            ("MarketWatch", ""),
            ("", "https://www.investing.com/news/1"),
            ("Yahoo", "https://seekingalpha.com/news/1"),
        ] {
            assert!(is_blocked(source, url), "{source} {url}");
        }
        for (source, url) in [
            ("Reuters", "https://www.reuters.com/1"),
            ("CNBC", "https://www.cnbc.com/investing.com"),
            ("Bloomberg", "https://notinvesting.com/1"),
            ("", ""),
        ] {
            assert!(!is_blocked(source, url), "{source} {url}");
        }
    }

    #[test]
    fn finnhub_responses_lose_only_blocked_rows() {
        let rows = json!([
            {"id": 1, "source": "Reuters", "url": "https://finnhub.io/a"},
            {"id": 2, "source": "SeekingAlpha", "url": "https://finnhub.io/b"}
        ]);
        assert_eq!(
            without_blocked(rows),
            json!([{"id": 1, "source": "Reuters", "url": "https://finnhub.io/a"}])
        );
        assert_eq!(
            without_blocked(json!({"error": "x"})),
            json!({"error": "x"})
        );
    }

    #[test]
    fn age_picks_a_readable_unit() {
        assert_eq!(age(0, 1000), "");
        assert_eq!(age(1000, 1030), "just now");
        assert_eq!(age(1000, 1000 + 12 * 60), "12m ago");
        assert_eq!(age(1000, 1000 + 5 * 3600), "5h ago");
        assert_eq!(age(1000, 1000 + 3 * 86400), "3d ago");
        assert_eq!(age(2000, 1000), "just now");
    }

    #[test]
    fn parse_news_handles_non_array() {
        assert!(parse_news(&json!({"error": "x"})).is_empty());
    }
}
