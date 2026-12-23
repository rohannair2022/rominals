//! Finnhub news items in a typed form, for ask mode and alerts.

use super::finnhub::FinnhubClient;
use chrono::{Duration as ChronoDuration, Utc};
use serde_json::Value;
use std::error::Error;
use std::time::Duration;

/// How often the dashboard looks for new Finnhub stories.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(60);
pub const MARKET_NEWS_TITLE: &str = "Market News (General)";
pub const COMPANY_NEWS_TITLE: &str = "Company News";

#[derive(Clone, Debug, PartialEq)]
pub struct NewsItem {
    pub id: i64,
    /// Unix seconds.
    pub datetime: i64,
    pub headline: String,
    pub summary: String,
    pub source: String,
    pub url: String,
    /// Ticker(s) Finnhub ties the story to; empty for general market news.
    pub related: String,
    pub category: String,
}

impl NewsItem {
    pub fn age_seconds(&self, now_unix: i64) -> i64 {
        now_unix.saturating_sub(self.datetime)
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
    fn parse_news_handles_non_array() {
        assert!(parse_news(&json!({"error": "x"})).is_empty());
    }
}
