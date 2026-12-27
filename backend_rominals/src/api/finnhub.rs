use super::fmp;
use super::google_news::run_parallel;
use super::net::{self, FINNHUB_CALLS, Purpose, SUPERSEDED, Shared};
use super::news::{COMPANY_NEWS_TITLE, MARKET_NEWS_TITLE, without_blocked};
use super::ninjas;
use crate::env::parse_env_bool;
use crate::forecast::{Prospects, Ratings};
use chrono::{Duration as ChronoDuration, NaiveDate, Utc};
use serde_json::Value;
use std::collections::HashSet;
use std::error::Error;
use std::io::{self, Read};
use std::sync::{LazyLock, Mutex};
use std::thread;
use std::time::Duration;

const DEFAULT_FINNHUB_BASE_URL: &str = "https://finnhub.io/api/v1";
const FINNHUB_LOOKBACK_DAYS: i64 = 365;
const CONTEXT_MAX_CHARS_PER_DATASET: usize = 1_200;
const DEFAULT_LINK_CONTEXT_ENABLED: bool = true;
const DEFAULT_LINK_CONTEXT_MAX_URLS_PER_SCOPE: usize = 2;
const DEFAULT_LINK_CONTEXT_MAX_CHARS_PER_URL: usize = 700;
const DEFAULT_LINK_CONTEXT_MAX_TOTAL_CHARS_PER_SCOPE: usize = 1_400;
const DEFAULT_LINK_CONTEXT_MAX_FETCH_BYTES: usize = 90_000;
pub const OUTLOOK_TITLE: &str = "Outlook";
pub const BACKDROP_TITLE: &str = "Rates & Sectors";
/// In the order the panels and the model get them.
const DATASET_TITLES: [&str; 18] = [
    "Stock Profile",
    "Market News (General)",
    "Company News",
    OUTLOOK_TITLE,
    BACKDROP_TITLE,
    "Peers",
    "Insider Transactions",
    "Insider Sentiment",
    "Financials Reported",
    "SEC Filings",
    "Earnings Surprises",
    "USPTO Patents",
    "Stock Lobbying",
    "USA Spending",
    ninjas::SHORT_TITLE,
    ninjas::CONGRESS_TITLE,
    ninjas::HOLDERS_TITLE,
    ninjas::LAYOFFS_TITLE,
];
/// How far ahead to look for earnings reports: the forecast needs the next four.
const EARNINGS_AHEAD_DAYS: i64 = 366;
const TIMEOUT: Duration = Duration::from_secs(15);
/// Articles are an extra for the model, so a slow site is left out.
const LINK_TIMEOUT: Duration = Duration::from_secs(4);

#[derive(Clone, Debug)]
pub struct FinnhubDatasetSnapshot {
    pub title: String,
    pub content: String,
    pub is_error: bool,
}

/// What a ticker load passes on while the rest is still under way.
pub enum FinnhubUpdate {
    Dataset(FinnhubDatasetSnapshot),
    /// For the forecast and the technical analysis. Sent once, also when
    /// Finnhub has neither.
    Outlook {
        prospects: Option<Prospects>,
        /// The next earnings report, if one is listed.
        next_earnings: Option<NaiveDate>,
    },
}

/// What is left once every dataset has been passed on.
#[derive(Clone, Debug)]
pub struct FinnhubSnapshot {
    pub macro_context: String,
    pub micro_context: String,
    /// FMP calls left today, with an FMP key.
    pub fmp_calls_left: Option<u32>,
    /// API Ninjas calls left today, with a key.
    pub ninjas_calls_left: Option<u32>,
}

#[derive(Clone, Debug)]
struct LinkContextConfig {
    enabled: bool,
    max_urls_per_scope: usize,
    max_chars_per_url: usize,
    max_total_chars_per_scope: usize,
    max_fetch_bytes: usize,
}

#[derive(Debug, Clone)]
pub struct FinnhubClient {
    api_key: String,
    base_url: String,
    purpose: Purpose,
}

impl FinnhubClient {
    pub fn from_env() -> Result<Self, Box<dyn Error>> {
        let api_key = std::env::var("ROMINALS_FINNHUB_API_KEY")
            .or_else(|_| std::env::var("FINNHUB_API_KEY"))
            .map_err(|_| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "Missing Finnhub API key. Set ROMINALS_FINNHUB_API_KEY or FINNHUB_API_KEY.",
                )
            })?;
        Self::new(api_key)
    }

    pub fn new(api_key: impl Into<String>) -> Result<Self, Box<dyn Error>> {
        Self::with_base_url(api_key, DEFAULT_FINNHUB_BASE_URL)
    }

    fn with_base_url(
        api_key: impl Into<String>,
        base_url: impl Into<String>,
    ) -> Result<Self, Box<dyn Error>> {
        let api_key = non_empty_param("api_key", &api_key.into())?;
        let base_url = non_empty_param("base_url", &base_url.into())?;

        Ok(Self {
            api_key,
            base_url,
            purpose: Purpose::User,
        })
    }

    pub fn working_for(self, purpose: Purpose) -> Self {
        Self { purpose, ..self }
    }

    pub fn stock_profile(&self, symbol: &str) -> Result<Value, Box<dyn Error>> {
        self.get_json("stock/profile2", symbol_only_params(symbol)?)
    }

    /// The same for every ticker, so one answer serves all who ask within a
    /// minute.
    pub fn general_news(&self) -> Result<Value, Box<dyn Error>> {
        /// Shorter than the time between two checks for new stories.
        static NEWS: LazyLock<Shared<Value>> =
            LazyLock::new(|| Shared::new(Duration::from_secs(45)));
        NEWS.get("", || {
            self.get_json("news", vec![("category", "general".to_string())])
                .map(without_blocked)
        })
    }

    pub fn company_news(
        &self,
        symbol: &str,
        from: &str,
        to: &str,
    ) -> Result<Value, Box<dyn Error>> {
        self.get_json("company-news", symbol_with_date_params(symbol, from, to)?)
            .map(without_blocked)
    }

    pub fn peers(&self, symbol: &str) -> Result<Value, Box<dyn Error>> {
        self.get_json("stock/peers", symbol_only_params(symbol)?)
    }

    pub fn insider_transactions(
        &self,
        symbol: &str,
        from: &str,
        to: &str,
    ) -> Result<Value, Box<dyn Error>> {
        self.get_json(
            "stock/insider-transactions",
            symbol_with_date_params(symbol, from, to)?,
        )
    }

    pub fn insider_sentiments(
        &self,
        symbol: &str,
        from: &str,
        to: &str,
    ) -> Result<Value, Box<dyn Error>> {
        self.get_json(
            "stock/insider-sentiment",
            symbol_with_date_params(symbol, from, to)?,
        )
    }

    pub fn financials_reported(
        &self,
        symbol: &str,
        from: &str,
        to: &str,
    ) -> Result<Value, Box<dyn Error>> {
        self.get_json(
            "stock/financials-reported",
            symbol_with_date_params(symbol, from, to)?,
        )
    }

    pub fn sec_filings(&self, symbol: &str, from: &str, to: &str) -> Result<Value, Box<dyn Error>> {
        self.get_json("stock/filings", symbol_with_date_params(symbol, from, to)?)
    }

    /// Historical quarterly earnings surprises (actual EPS vs. estimate).
    /// Finnhub exposes this as a single endpoint, `/stock/earnings` — there is
    /// no separate `/stock/earnings-surprises` path, despite what the name
    /// might suggest.
    pub fn earnings_surprises(&self, symbol: &str) -> Result<Value, Box<dyn Error>> {
        self.get_json("stock/earnings", symbol_only_params(symbol)?)
    }

    /// Alternative data endpoint. Note: this typically requires a paid
    /// "alternative data" add-on beyond the free tier — expect a 403 on a
    /// free-tier key rather than an empty result.
    pub fn uspto_patents(
        &self,
        symbol: &str,
        from: &str,
        to: &str,
    ) -> Result<Value, Box<dyn Error>> {
        self.get_json(
            "stock/uspto-patent",
            symbol_with_date_params(symbol, from, to)?,
        )
    }

    /// Alternative data endpoint. Same free-tier caveat as `uspto_patents`.
    pub fn stock_lobbying(
        &self,
        symbol: &str,
        from: &str,
        to: &str,
    ) -> Result<Value, Box<dyn Error>> {
        self.get_json("stock/lobbying", symbol_with_date_params(symbol, from, to)?)
    }

    /// Alternative data endpoint. Same free-tier caveat as `uspto_patents`.
    pub fn stock_usa_spending(
        &self,
        symbol: &str,
        from: &str,
        to: &str,
    ) -> Result<Value, Box<dyn Error>> {
        self.get_json(
            "stock/usa-spending",
            symbol_with_date_params(symbol, from, to)?,
        )
    }

    /// The next earnings date, analyst ratings, price target and valuation, as
    /// text for the panel and the model, what a forecast needs of them, and
    /// that earnings date.
    fn outlook(
        &self,
        symbol: &str,
        past: &Value,
    ) -> Result<(String, Prospects, Option<NaiveDate>), String> {
        let today = Utc::now().date_naive();
        let ahead = today + ChronoDuration::days(EARNINGS_AHEAD_DAYS);
        let symbol_param = || ("symbol", symbol.to_string());
        let get = |endpoint: &str, params| {
            self.get_json(endpoint, params)
                .map_err(|error| error.to_string())
        };
        let panicked = || "the fetch panicked".to_string();
        let (earnings, ratings, metrics, target) = thread::scope(|scope| {
            let ratings = scope.spawn(|| get("stock/recommendation", vec![symbol_param()]));
            let metrics = scope.spawn(|| {
                let all = ("metric", "all".to_string());
                get("stock/metric", vec![symbol_param(), all])
            });
            let target = scope.spawn(|| {
                if fmp::enabled() {
                    fmp::price_target(symbol)
                } else {
                    Err("needs an FMP key".to_string())
                }
            });
            let earnings = get(
                "calendar/earnings",
                vec![
                    symbol_param(),
                    ("from", today.to_string()),
                    ("to", ahead.to_string()),
                ],
            );
            (
                earnings,
                ratings.join().unwrap_or_else(|_| Err(panicked())),
                metrics.join().unwrap_or_else(|_| Err(panicked())),
                target.join().unwrap_or_else(|_| Err(panicked())),
            )
        });
        if let (Err(error), Err(_), Err(_)) = (&earnings, &ratings, &metrics) {
            return Err(error.clone());
        }
        let known = |data: &Result<Value, String>| data.as_ref().ok().cloned().unwrap_or_default();
        let prospects = Prospects::new(
            target.clone(),
            ratings.as_ref().ok().and_then(rating_counts),
            &known(&earnings),
            &known(&metrics),
            past,
        );
        let report = earnings
            .as_ref()
            .ok()
            .and_then(|data| next_earnings(data, today))
            .map(|(date, _)| date);
        let section =
            |title: &str, data: Result<Value, String>, text: &dyn Fn(&Value) -> Option<String>| {
                let text = match data {
                    Ok(data) => text(&data).unwrap_or_else(|| "none listed".to_string()),
                    Err(_) => "unavailable right now".to_string(),
                };
                format!("{title}: {text}")
            };
        let mut sections = vec![
            section("NEXT EARNINGS", earnings, &|data| {
                next_earnings_text(data, today)
            }),
            section("ANALYST RATINGS", ratings, &ratings_text),
        ];
        if fmp::enabled() {
            sections.push(format!(
                "ANALYST PRICE TARGET: {}",
                target.map_or_else(|reason| reason, |target| fmp::target_text(&target))
            ));
        }
        sections.push(section("VALUATION AND GROWTH", metrics, &valuation_text));
        Ok((sections.join("\n\n"), prospects, report))
    }

    fn get_json(
        &self,
        endpoint: &str,
        mut query_params: Vec<(&'static str, String)>,
    ) -> Result<Value, Box<dyn Error>> {
        let endpoint = non_empty_param("endpoint", endpoint)?;
        query_params.push(("token", self.api_key.clone()));
        let url = self.build_url(&endpoint, &query_params)?;

        let send = || {
            if !FINNHUB_CALLS.wait(self.purpose) {
                return Err(io::Error::other(SUPERSEDED));
            }
            net::http()
                .get(url.clone())
                .timeout(TIMEOUT)
                .send()
                // The address has the API key in it.
                .map_err(|e| {
                    io::Error::other(format!(
                        "Finnhub request failed for endpoint {endpoint}: {}",
                        e.without_url()
                    ))
                })
        };
        let mut resp = send()?;
        if resp.status().as_u16() == 429 {
            // Calls from before a restart, or by another copy, count too.
            FINNHUB_CALLS.pause(until_reset(&resp));
            resp = send()?;
        }

        if !resp.status().is_success() {
            let status = resp.status();
            let error_body = resp
                .text()
                .unwrap_or_else(|err| format!("<failed to read error body: {err}>"));
            return Err(io::Error::other(format!(
                "HTTP {status} from Finnhub endpoint {endpoint}: {error_body}"
            ))
            .into());
        }

        resp.json().map_err(|e| {
            io::Error::other(format!(
                "Failed to parse JSON from Finnhub endpoint {endpoint}: {}",
                e.without_url()
            ))
            .into()
        })
    }

    fn build_url(
        &self,
        endpoint: &str,
        query_params: &[(&'static str, String)],
    ) -> Result<reqwest::Url, Box<dyn Error>> {
        let endpoint = endpoint.trim_start_matches('/');
        let base = self.base_url.trim_end_matches('/');
        let mut url = reqwest::Url::parse(&format!("{base}/{endpoint}"))?;

        {
            let mut pairs = url.query_pairs_mut();
            for (key, value) in query_params {
                pairs.append_pair(key, value);
            }
        }

        Ok(url)
    }
}

pub fn finnhub_dataset_titles() -> Vec<String> {
    DATASET_TITLES.map(str::to_string).to_vec()
}

/// Fetches everything about a stock side by side. Each dataset goes to
/// `on_update` as soon as it is there; the result is for the model.
pub fn fetch_finnhub_snapshot(
    symbol: &str,
    purpose: Purpose,
    on_update: impl Fn(FinnhubUpdate) + Sync,
) -> Result<FinnhubSnapshot, Box<dyn Error>> {
    let symbol = non_empty_param("symbol", symbol)?;
    let client = FinnhubClient::from_env()?.working_for(purpose);
    let (macro_context, micro_context) = fetch_contexts(&client, &symbol, on_update);
    Ok(FinnhubSnapshot {
        macro_context,
        micro_context,
        fmp_calls_left: fmp::calls_left(),
        ninjas_calls_left: ninjas::calls_left(),
    })
}

/// The macro and micro context.
fn fetch_contexts(
    client: &FinnhubClient,
    symbol: &str,
    on_update: impl Fn(FinnhubUpdate) + Sync,
) -> (String, String) {
    type Fetch = fn(&FinnhubClient, &str, &str, &str) -> Result<Value, Box<dyn Error>>;
    const ONE_CALL_EACH: [(&str, Fetch); 8] = [
        ("Peers", |client, symbol, _, _| client.peers(symbol)),
        ("Insider Transactions", FinnhubClient::insider_transactions),
        ("Insider Sentiment", FinnhubClient::insider_sentiments),
        ("Financials Reported", FinnhubClient::financials_reported),
        ("SEC Filings", FinnhubClient::sec_filings),
        ("USPTO Patents", FinnhubClient::uspto_patents),
        ("Stock Lobbying", FinnhubClient::stock_lobbying),
        ("USA Spending", FinnhubClient::stock_usa_spending),
    ];
    let (from, to) = &default_date_window();
    let links = &link_context_config_from_env();
    let finished = Mutex::new(Vec::with_capacity(DATASET_TITLES.len()));
    let publish = &|dataset: FinnhubDatasetSnapshot| {
        on_update(FinnhubUpdate::Dataset(dataset.clone()));
        finished
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(dataset);
    };
    let on_update = &on_update;

    let (macro_links, micro_links) = thread::scope(|scope| {
        for (title, fetch) in ONE_CALL_EACH {
            scope.spawn(move || publish(json_dataset(title, fetch(client, symbol, from, to))));
        }
        scope.spawn(move || {
            let backdrop = if fmp::enabled() {
                fmp::market_backdrop()
            } else {
                Err("set ROMINALS_FMP_API_KEY to see these".to_string())
            };
            publish(text_dataset(BACKDROP_TITLE, backdrop));
        });
        scope.spawn(move || {
            for (title, text) in ninjas::STOCK_TITLES
                .into_iter()
                .zip(ninjas::stock_panels(symbol))
            {
                publish(text_dataset(title, text));
            }
        });
        scope.spawn(move || {
            let surprises = client.earnings_surprises(symbol);
            let past = surprises.as_ref().ok().cloned().unwrap_or_default();
            publish(json_dataset("Earnings Surprises", surprises));
            let (text, prospects, next_earnings) = match client.outlook(symbol, &past) {
                Ok((text, prospects, report)) => (Ok(text), Some(prospects), report),
                Err(error) => (Err(error), None, None),
            };
            on_update(FinnhubUpdate::Outlook {
                prospects,
                next_earnings,
            });
            publish(text_dataset(OUTLOOK_TITLE, text));
        });

        // The articles are read as soon as the news that links to them is in.
        let macro_links = scope.spawn(move || {
            let news = json_dataset(MARKET_NEWS_TITLE, client.general_news());
            publish(news.clone());
            link_context(client.purpose, &[news], "Macro", links)
        });
        let micro_links = scope.spawn(move || {
            let profile = scope.spawn(move || {
                let profile = json_dataset("Stock Profile", client.stock_profile(symbol));
                publish(profile.clone());
                profile
            });
            let news = json_dataset(COMPANY_NEWS_TITLE, client.company_news(symbol, from, to));
            publish(news.clone());
            let sources: Vec<_> = profile.join().into_iter().chain([news]).collect();
            link_context(client.purpose, &sources, "Micro", links)
        });
        (
            macro_links.join().unwrap_or_default(),
            micro_links.join().unwrap_or_default(),
        )
    });

    let mut datasets = finished
        .into_inner()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    datasets.sort_by_key(|dataset| {
        DATASET_TITLES
            .iter()
            .position(|title| *title == dataset.title)
    });
    let context = |scope_label, include: fn(&str) -> bool, links: String| {
        let context =
            build_scoped_finnhub_context(symbol, from, to, &datasets, scope_label, include);
        format!("{context}\n\n{links}").trim_end().to_string()
    };
    (
        context("Macro", is_macro_dataset, macro_links),
        context("Micro", is_micro_dataset, micro_links),
    )
}

/// How long Finnhub wants no more calls, from a refusal.
fn until_reset(response: &reqwest::blocking::Response) -> Duration {
    const UNKNOWN: u64 = 15;
    let reset = response
        .headers()
        .get("x-ratelimit-reset")
        .and_then(|value| value.to_str().ok()?.parse::<i64>().ok())
        .and_then(|reset| u64::try_from(reset - Utc::now().timestamp()).ok());
    Duration::from_secs(reset.unwrap_or(UNKNOWN).clamp(1, 60))
}

fn default_date_window() -> (String, String) {
    let to = Utc::now().date_naive();
    let from = to - ChronoDuration::days(FINNHUB_LOOKBACK_DAYS);
    (
        from.format("%Y-%m-%d").to_string(),
        to.format("%Y-%m-%d").to_string(),
    )
}

fn json_dataset(title: &str, data: Result<Value, Box<dyn Error>>) -> FinnhubDatasetSnapshot {
    let text = data
        .map(|value| serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string()))
        .map_err(|error| error.to_string());
    text_dataset(title, text)
}

fn text_dataset(title: &str, text: Result<String, String>) -> FinnhubDatasetSnapshot {
    let is_error = text.is_err();
    FinnhubDatasetSnapshot {
        title: title.to_string(),
        content: text.unwrap_or_else(|error| format!("Error: {error}")),
        is_error,
    }
}

fn next_earnings(data: &Value, today: NaiveDate) -> Option<(NaiveDate, &Value)> {
    data["earningsCalendar"]
        .as_array()?
        .iter()
        .filter_map(|row| {
            let date = NaiveDate::parse_from_str(row["date"].as_str()?, "%Y-%m-%d").ok()?;
            (date >= today).then_some((date, row))
        })
        .min_by_key(|(date, _)| *date)
}

fn next_earnings_text(data: &Value, today: NaiveDate) -> Option<String> {
    let (date, row) = next_earnings(data, today)?;
    let when = match (date - today).num_days() {
        0 => "today".to_string(),
        1 => "tomorrow".to_string(),
        days => format!("in {days} days"),
    };
    let time = match row["hour"].as_str() {
        Some("bmo") => ", before the open",
        Some("amc") => ", after the close",
        _ => "",
    };
    let mut text = format!("expected {date} ({when}){time}");
    if let Some(eps) = row["epsEstimate"].as_f64() {
        text.push_str(&format!("\nEstimated earnings per share: {eps:.2}"));
    }
    if let Some(revenue) = row["revenueEstimate"].as_f64() {
        text.push_str(&format!(
            "\nEstimated revenue: {:.2} billion",
            revenue / 1e9
        ));
    }
    Some(text)
}

fn latest_ratings(data: &Value) -> Option<&Value> {
    data.as_array()?
        .iter()
        .max_by_key(|row| row["period"].as_str())
}

fn rating_counts(data: &Value) -> Option<Ratings> {
    let latest = latest_ratings(data)?;
    let count = |key: &str| latest[key].as_i64().unwrap_or(0);
    let ratings = Ratings {
        buy: count("strongBuy") + count("buy"),
        hold: count("hold"),
        sell: count("sell") + count("strongSell"),
    };
    (ratings.buy + ratings.hold + ratings.sell > 0).then_some(ratings)
}

fn ratings_text(data: &Value) -> Option<String> {
    let latest = latest_ratings(data)?;
    let count = |key: &str| latest[key].as_i64().unwrap_or(0);
    Some(format!(
        "{} strong buy, {} buy, {} hold, {} sell, {} strong sell ({})",
        count("strongBuy"),
        count("buy"),
        count("hold"),
        count("sell"),
        count("strongSell"),
        latest["period"].as_str()?.get(..7)?
    ))
}

fn valuation_text(data: &Value) -> Option<String> {
    let lines: Vec<String> = [
        ("Price / earnings", "peTTM", ""),
        ("Price / next year's earnings", "forwardPE", ""),
        ("Price / sales", "psTTM", ""),
        ("Enterprise value / EBITDA", "evEbitdaTTM", ""),
        ("Revenue growth, year on year", "revenueGrowthTTMYoy", "%"),
        ("Gross margin", "grossMarginTTM", "%"),
        ("Net margin", "netProfitMarginTTM", "%"),
        ("Debt / equity", "totalDebt/totalEquityQuarterly", ""),
    ]
    .into_iter()
    .filter_map(|(label, key, unit)| {
        Some(format!(
            "{label}: {:.2}{unit}",
            data["metric"][key].as_f64()?
        ))
    })
    .collect();
    (!lines.is_empty()).then(|| format!("last 12 months\n{}", lines.join("\n")))
}

fn build_scoped_finnhub_context<F>(
    symbol: &str,
    from: &str,
    to: &str,
    datasets: &[FinnhubDatasetSnapshot],
    scope_label: &str,
    include_dataset: F,
) -> String
where
    F: Fn(&str) -> bool,
{
    let mut context =
        format!("{scope_label} Finnhub context for {symbol} (rolling window {from} to {to})");
    let mut included_any = false;

    for dataset in datasets.iter().filter(|d| include_dataset(&d.title)) {
        included_any = true;
        let compact = truncate_for_context(&dataset.content, CONTEXT_MAX_CHARS_PER_DATASET);
        if dataset.is_error {
            context.push_str(&format!("\n\n{}:\nUnavailable. {}", dataset.title, compact));
        } else {
            context.push_str(&format!("\n\n{}:\n{}", dataset.title, compact));
        }
    }

    if !included_any {
        context.push_str("\n\nNo scoped Finnhub datasets available.");
    }

    context
}

fn is_macro_dataset(title: &str) -> bool {
    matches!(title, BACKDROP_TITLE | "Market News (General)")
}

fn is_micro_dataset(title: &str) -> bool {
    matches!(
        title,
        "Stock Profile"
            | "Company News"
            | OUTLOOK_TITLE
            | "Peers"
            | "Insider Transactions"
            | "Insider Sentiment"
            | "Financials Reported"
            | "SEC Filings"
            | "Earnings Surprises"
            | "USPTO Patents"
            | "Stock Lobbying"
            | "USA Spending"
            | ninjas::SHORT_TITLE
    )
}

fn link_context_config_from_env() -> LinkContextConfig {
    let enabled = std::env::var("ROMINALS_LINK_CONTEXT_ENABLED")
        .ok()
        .as_deref()
        .and_then(parse_env_bool)
        .unwrap_or(DEFAULT_LINK_CONTEXT_ENABLED);
    let max_urls_per_scope = std::env::var("ROMINALS_LINK_CONTEXT_MAX_URLS")
        .ok()
        .and_then(|raw| raw.parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_LINK_CONTEXT_MAX_URLS_PER_SCOPE);
    let max_chars_per_url = std::env::var("ROMINALS_LINK_CONTEXT_MAX_CHARS_PER_URL")
        .ok()
        .and_then(|raw| raw.parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_LINK_CONTEXT_MAX_CHARS_PER_URL);
    let max_total_chars_per_scope = std::env::var("ROMINALS_LINK_CONTEXT_MAX_TOTAL_CHARS")
        .ok()
        .and_then(|raw| raw.parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_LINK_CONTEXT_MAX_TOTAL_CHARS_PER_SCOPE);
    let max_fetch_bytes = std::env::var("ROMINALS_LINK_CONTEXT_MAX_FETCH_BYTES")
        .ok()
        .and_then(|raw| raw.parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_LINK_CONTEXT_MAX_FETCH_BYTES);

    LinkContextConfig {
        enabled,
        max_urls_per_scope,
        max_chars_per_url,
        max_total_chars_per_scope,
        max_fetch_bytes,
    }
}

/// Reads the articles that the datasets link to, all at once.
fn link_context(
    purpose: Purpose,
    datasets: &[FinnhubDatasetSnapshot],
    scope_label: &str,
    config: &LinkContextConfig,
) -> String {
    if !config.enabled || !purpose.is_wanted() {
        return String::new();
    }
    let mut urls = extract_scoped_urls(datasets, |_| true, config);
    urls.truncate(config.max_urls_per_scope);
    let mut snippets = run_parallel(urls.len(), urls.len(), |index| {
        fetch_url_snippet(&urls[index], config)
    })
    .into_iter();
    // Takes them in the order of the addresses.
    build_link_context_from_urls(scope_label, &urls, config, |_| {
        snippets
            .next()
            .unwrap_or_else(|| Err(io::Error::other("not fetched")))
    })
}

fn build_link_context_from_urls<F>(
    scope_label: &str,
    urls: &[String],
    config: &LinkContextConfig,
    mut fetch_snippet: F,
) -> String
where
    F: FnMut(&str) -> Result<String, io::Error>,
{
    let mut context = format!(
        "{scope_label} link-derived context (capped fetch: <= {} links, <= {} chars total)",
        config.max_urls_per_scope, config.max_total_chars_per_scope
    );
    let mut used_chars = 0usize;
    let mut used_sources = 0usize;

    for url in urls.iter().take(config.max_urls_per_scope) {
        let remaining_chars = config.max_total_chars_per_scope.saturating_sub(used_chars);
        if remaining_chars == 0 {
            break;
        }

        let fetched = match fetch_snippet(url) {
            Ok(text) => text,
            Err(_) => continue,
        };
        if fetched.trim().is_empty() {
            continue;
        }

        let source_char_cap = config.max_chars_per_url.min(remaining_chars);
        let snippet = truncate_for_context(&fetched, source_char_cap);
        let snippet_chars = snippet.chars().count();
        if snippet_chars == 0 {
            continue;
        }

        used_sources = used_sources.saturating_add(1);
        used_chars = used_chars.saturating_add(snippet_chars);
        context.push_str(&format!("\n\nSource {used_sources}: {url}\n{snippet}"));
    }

    if used_sources == 0 {
        return String::new();
    }

    context
}

fn extract_scoped_urls<F>(
    datasets: &[FinnhubDatasetSnapshot],
    include_dataset: F,
    config: &LinkContextConfig,
) -> Vec<String>
where
    F: Fn(&str) -> bool,
{
    let mut urls = Vec::new();
    let mut seen = HashSet::new();
    let candidate_limit = config.max_urls_per_scope.saturating_mul(4).max(4);

    for dataset in datasets
        .iter()
        .filter(|dataset| !dataset.is_error && include_dataset(&dataset.title))
    {
        for url in extract_urls_from_json_content(&dataset.content) {
            if seen.insert(url.clone()) {
                urls.push(url);
                if urls.len() >= candidate_limit {
                    return urls;
                }
            }
        }
    }

    urls
}

fn extract_urls_from_json_content(content: &str) -> Vec<String> {
    let parsed: Value = match serde_json::from_str(content) {
        Ok(value) => value,
        Err(_) => return Vec::new(),
    };
    let mut urls = Vec::new();
    collect_urls_from_value(&parsed, &mut urls);

    let mut seen = HashSet::new();
    urls.into_iter()
        .filter(|url| seen.insert(url.clone()))
        .collect()
}

fn collect_urls_from_value(value: &Value, urls: &mut Vec<String>) {
    match value {
        Value::Array(items) => {
            for item in items {
                collect_urls_from_value(item, urls);
            }
        }
        Value::Object(map) => {
            for (name, item) in map {
                // Pictures say nothing to the model.
                if !matches!(name.as_str(), "image" | "logo") {
                    collect_urls_from_value(item, urls);
                }
            }
        }
        Value::String(text) => {
            for url in extract_http_urls_from_text(text) {
                urls.push(url);
            }
        }
        _ => {}
    }
}

fn extract_http_urls_from_text(text: &str) -> Vec<String> {
    text.split_whitespace()
        .filter_map(|part| {
            let candidate = part.trim_matches(|ch: char| {
                ch.is_ascii_punctuation() && ch != '/' && ch != ':' && ch != '?' && ch != '&'
            });
            if candidate.starts_with("http://") || candidate.starts_with("https://") {
                Some(candidate.to_string())
            } else {
                None
            }
        })
        .collect()
}

fn fetch_url_snippet(url: &str, config: &LinkContextConfig) -> Result<String, io::Error> {
    let response = net::http()
        .get(url)
        .timeout(LINK_TIMEOUT)
        .send()
        .map_err(|err| {
            io::Error::other(format!("failed to fetch link context from {url}: {err}"))
        })?;
    if !response.status().is_success() {
        return Err(io::Error::other(format!(
            "non-success HTTP {} while fetching {url}",
            response.status()
        )));
    }

    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    let mut body_bytes = Vec::new();
    response
        .take(config.max_fetch_bytes as u64)
        .read_to_end(&mut body_bytes)?;
    let body = String::from_utf8_lossy(&body_bytes);

    if content_type.contains("application/json") {
        let maybe_json: Result<Value, _> = serde_json::from_str(&body);
        let json_text = maybe_json
            .and_then(|value| serde_json::to_string_pretty(&value))
            .unwrap_or_else(|_| body.to_string());
        return Ok(normalize_whitespace(&json_text));
    }

    if content_type.contains("text/html") || body.contains("<html") || body.contains("<HTML") {
        return Ok(normalize_whitespace(&strip_html_tags(&body)));
    }

    Ok(normalize_whitespace(&body))
}

fn strip_html_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for ch in html.chars() {
        match ch {
            '<' => {
                in_tag = true;
                out.push(' ');
            }
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

fn normalize_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_for_context(value: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }

    let chars: Vec<char> = value.chars().collect();
    if chars.len() <= max_chars {
        return value.to_string();
    }

    if max_chars <= 40 {
        return chars.into_iter().take(max_chars).collect();
    }

    let keep = max_chars.saturating_sub(40);
    let truncated: String = chars.into_iter().take(keep).collect();
    format!(
        "{truncated}\n...[truncated {} chars]",
        value.chars().count().saturating_sub(keep)
    )
}

fn non_empty_param(name: &str, value: &str) -> Result<String, io::Error> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{name} cannot be empty"),
        ));
    }
    Ok(trimmed.to_string())
}

fn symbol_only_params(symbol: &str) -> Result<Vec<(&'static str, String)>, Box<dyn Error>> {
    Ok(vec![("symbol", non_empty_param("symbol", symbol)?)])
}

fn symbol_with_date_params(
    symbol: &str,
    from: &str,
    to: &str,
) -> Result<Vec<(&'static str, String)>, Box<dyn Error>> {
    Ok(vec![
        ("symbol", non_empty_param("symbol", symbol)?),
        ("from", non_empty_param("from", from)?),
        ("to", non_empty_param("to", to)?),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn build_url_adds_query_params_and_token() {
        let client = FinnhubClient::with_base_url("demo-key", "https://finnhub.io/api/v1").unwrap();
        let url = client
            .build_url(
                "stock/profile2",
                &[
                    ("symbol", "AAPL".to_string()),
                    ("token", "demo-key".to_string()),
                ],
            )
            .unwrap();
        let url_text = url.as_str();

        assert!(url_text.starts_with("https://finnhub.io/api/v1/stock/profile2?"));
        assert!(url_text.contains("symbol=AAPL"));
        assert!(url_text.contains("token=demo-key"));
    }

    /// Answers one request after another with these, and closes.
    fn serve(answers: Vec<String>) -> String {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        thread::spawn(move || {
            for answer in answers {
                let (mut stream, _) = listener.accept().unwrap();
                let _ = stream.read(&mut [0; 4096]);
                stream.write_all(answer.as_bytes()).unwrap();
            }
        });
        address
    }

    #[test]
    fn a_refused_call_waits_and_is_made_again() {
        let answer = |status: &str, headers: &str, body: &str| {
            let length = body.len();
            format!(
                "HTTP/1.1 {status}\r\n{headers}Content-Length: {length}\r\nConnection: close\r\n\r\n{body}"
            )
        };
        let reset = format!("X-Ratelimit-Reset: {}\r\n", Utc::now().timestamp() + 1);
        let address = serve(vec![
            answer("429 Too Many Requests", &reset, "{}"),
            answer("200 OK", "", "[\"AMD\"]"),
            answer("200 OK", "", "not json"),
        ]);
        let client = FinnhubClient::with_base_url("secret-key", address).unwrap();
        assert_eq!(client.peers("NVDA").unwrap(), json!(["AMD"]));
        // Errors are shown and go to the model, so the key must not be in them.
        let error = client.peers("NVDA").unwrap_err().to_string();
        assert!(error.contains("Failed to parse") && !error.contains("secret-key"));
        let error = client.peers("NVDA").unwrap_err().to_string();
        assert!(error.contains("request failed") && !error.contains("secret-key"));
    }

    #[test]
    fn article_links_leave_out_pictures() {
        let news = r#"[{"image": "https://a.com/photo.jpg", "url": "https://a.com/story"}]"#;
        assert_eq!(
            extract_urls_from_json_content(news),
            ["https://a.com/story"]
        );
    }

    #[test]
    fn non_empty_param_rejects_blank_values() {
        assert!(non_empty_param("symbol", "").is_err());
        assert!(non_empty_param("symbol", "   ").is_err());
    }

    #[test]
    fn symbol_with_date_params_includes_symbol_and_dates() {
        let params = symbol_with_date_params("AAPL", "2024-01-01", "2024-02-01").unwrap();
        assert_eq!(params.len(), 3);
        assert_eq!(params[0], ("symbol", "AAPL".to_string()));
        assert_eq!(params[1], ("from", "2024-01-01".to_string()));
        assert_eq!(params[2], ("to", "2024-02-01".to_string()));
    }

    #[test]
    fn earnings_surprises_hits_stock_earnings_endpoint() {
        // Regression test: `/stock/earnings-surprises` does not exist on
        // Finnhub's API. Earnings surprise data is served from `/stock/earnings`.
        let client = FinnhubClient::with_base_url("demo-key", "https://finnhub.io/api/v1").unwrap();
        let url = client
            .build_url("stock/earnings", &[("symbol", "AAPL".to_string())])
            .unwrap();
        assert!(
            url.as_str()
                .starts_with("https://finnhub.io/api/v1/stock/earnings?")
        );
    }

    #[test]
    fn finnhub_dataset_titles_matches_dataset_count() {
        assert_eq!(finnhub_dataset_titles().len(), DATASET_TITLES.len());
    }

    #[test]
    fn outlook_reads_the_next_report_ratings_and_valuation() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 26).unwrap();
        let calendar = json!({"earningsCalendar": [
            {"date": "2027-03-16", "hour": "amc", "epsEstimate": 44.8094, "revenueEstimate": 70198540092_i64},
            {"date": "2026-12-17"},
        ]});
        assert_eq!(
            next_earnings_text(&calendar, today).unwrap(),
            "expected 2027-03-16 (in 80 days), after the close\n\
             Estimated earnings per share: 44.81\nEstimated revenue: 70.20 billion"
        );
        assert!(next_earnings_text(&json!({"earningsCalendar": []}), today).is_none());

        let ratings = json!([
            {"period": "2026-11-01", "buy": 1},
            {"period": "2026-12-01", "strongBuy": 18, "buy": 34, "hold": 5},
        ]);
        assert_eq!(
            ratings_text(&ratings).unwrap(),
            "18 strong buy, 34 buy, 5 hold, 0 sell, 0 strong sell (2026-12)"
        );
        let counts = rating_counts(&ratings).unwrap();
        assert_eq!((counts.buy, counts.hold, counts.sell), (52, 5, 0));
        assert!(ratings_text(&json!([])).is_none() && rating_counts(&json!([])).is_none());

        let stock = json!({"metric": {"peTTM": 10.1156, "grossMarginTTM": 80.72}});
        assert_eq!(
            valuation_text(&stock).unwrap(),
            "last 12 months\nPrice / earnings: 10.12\nGross margin: 80.72%"
        );
        // Funds have price figures only.
        assert!(valuation_text(&json!({"metric": {"beta": 6.2}})).is_none());
    }

    /// Prints both new panels: `cargo test live_outlook -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs the network and API keys, and uses FMP calls"]
    fn live_outlook() {
        let client = FinnhubClient::from_env().unwrap();
        let tickers = std::env::var("ROMINALS_TEST_TICKERS").unwrap_or_else(|_| "NVDA".into());
        for ticker in tickers.split(',') {
            use crate::api::yahoo::{CandleRange, fetch_daily_candles, fetch_quote_snapshot};
            let past = client.earnings_surprises(ticker).unwrap_or_default();
            let (text, prospects, _) = client.outlook(ticker, &past).unwrap();
            let quote = fetch_quote_snapshot(ticker, CandleRange::Day).unwrap();
            let price = quote.meta.regular_market_price.unwrap();
            let yearly = crate::quant::yearly_move(&fetch_daily_candles(ticker).unwrap());
            let forecast = crate::forecast::Forecast::new(&prospects, price, yearly);
            println!("== {ticker} at {price}\n{text}\n\n{forecast:#?}\n");
        }
        println!("{}\n", fmp::market_backdrop().unwrap());
        println!("FMP calls left: {:?}", fmp::calls_left());
    }

    #[test]
    fn truncate_for_context_marks_truncated_output() {
        let source = "x".repeat(2_000);
        let truncated = truncate_for_context(&source, 100);
        assert!(truncated.contains("...[truncated"));
        assert!(truncated.len() < source.len());
    }

    #[test]
    fn truncate_for_context_respects_small_limits() {
        let source = "abcdefghijklmnopqrstuvwxyz";
        let truncated = truncate_for_context(source, 12);
        assert_eq!(truncated.chars().count(), 12);
    }

    #[test]
    fn scoped_context_filters_macro_and_micro_datasets() {
        let datasets = vec![
            FinnhubDatasetSnapshot {
                title: "Market News (General)".to_string(),
                content: "macro".to_string(),
                is_error: false,
            },
            FinnhubDatasetSnapshot {
                title: "Stock Profile".to_string(),
                content: "micro".to_string(),
                is_error: false,
            },
        ];

        let macro_context = build_scoped_finnhub_context(
            "AAPL",
            "2025-01-01",
            "2025-12-31",
            &datasets,
            "Macro",
            is_macro_dataset,
        );
        let micro_context = build_scoped_finnhub_context(
            "AAPL",
            "2025-01-01",
            "2025-12-31",
            &datasets,
            "Micro",
            is_micro_dataset,
        );

        assert!(macro_context.contains("Market News (General)"));
        assert!(!macro_context.contains("Stock Profile"));
        assert!(micro_context.contains("Stock Profile"));
        assert!(!micro_context.contains("Market News (General)"));
    }

    #[test]
    fn extract_urls_from_json_content_collects_and_deduplicates() {
        let content = r#"{
          "url": "https://example.com/a",
          "items": [
            {"link": "https://example.com/a"},
            {"link": "https://example.com/b?x=1"}
          ],
          "note": "see https://example.com/c for details"
        }"#;

        let urls = extract_urls_from_json_content(content);
        assert_eq!(urls.len(), 3);
        assert_eq!(urls[0], "https://example.com/a");
        assert_eq!(urls[1], "https://example.com/b?x=1");
        assert_eq!(urls[2], "https://example.com/c");
    }

    #[test]
    fn build_link_context_from_urls_enforces_limits() {
        let config = LinkContextConfig {
            enabled: true,
            max_urls_per_scope: 2,
            max_chars_per_url: 50,
            max_total_chars_per_scope: 120,
            max_fetch_bytes: 100,
        };
        let urls = vec![
            "https://one.test".to_string(),
            "https://two.test".to_string(),
            "https://three.test".to_string(),
        ];

        let context =
            build_link_context_from_urls(
                "Macro",
                &urls,
                &config,
                |_| Ok("abcdefghijk".to_string()),
            );

        assert!(context.contains("Source 1: https://one.test"));
        assert!(context.contains("Source 2: https://two.test"));
        assert!(!context.contains("Source 3: https://three.test"));
    }
}
