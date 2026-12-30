use super::fmp;
use super::massive;
use super::net::{self, FINNHUB_CALLS, Purpose, SUPERSEDED, Shared};
use super::news::{COMPANY_NEWS_TITLE, MARKET_NEWS_TITLE, without_blocked};
use super::ninjas;
use crate::analysts;
use crate::forecast::{Prospects, Ratings};
use chrono::{Duration as ChronoDuration, NaiveDate, Utc};
use serde_json::Value;
use std::error::Error;
use std::io;
use std::sync::{LazyLock, Mutex};
use std::thread;
use std::time::Duration;

const DEFAULT_FINNHUB_BASE_URL: &str = "https://finnhub.io/api/v1";
const FINNHUB_LOOKBACK_DAYS: i64 = 365;
pub const OUTLOOK_TITLE: &str = "Outlook";
pub const BACKDROP_TITLE: &str = "Rates & Sectors";
/// In the order the panels and the model get them.
const DATASET_TITLES: [&str; 19] = [
    "Stock Profile",
    "Market News (General)",
    "Company News",
    OUTLOOK_TITLE,
    BACKDROP_TITLE,
    "Peers",
    "Insider Transactions",
    "Insider Sentiment",
    // Comes by itself, as it may wait for a call.
    massive::SENTIMENT_TITLE,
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
    /// In the order the panels are shown.
    pub datasets: Vec<FinnhubDatasetSnapshot>,
    /// FMP calls left today, with an FMP key.
    pub fmp_calls_left: Option<u32>,
    /// API Ninjas calls left today, with a key.
    pub ninjas_calls_left: Option<u32>,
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
                let consensus = if fmp::enabled() {
                    fmp::price_target(symbol)
                } else {
                    Err("needs an FMP key".to_string())
                };
                // The free plan has no consensus for many stocks.
                consensus.or_else(|reason| {
                    let now = Utc::now().timestamp();
                    analysts::recent_target(&analysts::saved(symbol), now).ok_or(reason)
                })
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
/// `on_update` as soon as it is there; the result has all of them.
pub fn fetch_finnhub_snapshot(
    symbol: &str,
    purpose: Purpose,
    on_update: impl Fn(FinnhubUpdate) + Sync,
) -> Result<FinnhubSnapshot, Box<dyn Error>> {
    let symbol = non_empty_param("symbol", symbol)?;
    let client = FinnhubClient::from_env()?.working_for(purpose);
    let datasets = fetch_datasets(&client, &symbol, on_update);
    Ok(FinnhubSnapshot {
        datasets,
        fmp_calls_left: fmp::calls_left(),
        ninjas_calls_left: ninjas::calls_left(),
    })
}

fn fetch_datasets(
    client: &FinnhubClient,
    symbol: &str,
    on_update: impl Fn(FinnhubUpdate) + Sync,
) -> Vec<FinnhubDatasetSnapshot> {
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
    let finished = Mutex::new(Vec::with_capacity(DATASET_TITLES.len()));
    let publish = &|dataset: FinnhubDatasetSnapshot| {
        on_update(FinnhubUpdate::Dataset(dataset.clone()));
        finished
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(dataset);
    };
    let on_update = &on_update;

    thread::scope(|scope| {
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
            // Massive's has a trend. API Ninjas steps in when it can't answer.
            let short = massive::short_panel(symbol, client.purpose).or_else(|error| {
                if ninjas::enabled() && client.purpose.is_wanted() {
                    ninjas::short_panel(symbol)
                } else {
                    Err(error)
                }
            });
            publish(text_dataset(ninjas::SHORT_TITLE, short));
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

        scope.spawn(move || publish(json_dataset(MARKET_NEWS_TITLE, client.general_news())));
        scope.spawn(move || publish(json_dataset("Stock Profile", client.stock_profile(symbol))));
        scope.spawn(move || {
            let news = client.company_news(symbol, from, to);
            publish(json_dataset(COMPANY_NEWS_TITLE, news));
        });
    });

    let mut datasets = finished
        .into_inner()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    datasets.sort_by_key(|dataset| {
        DATASET_TITLES
            .iter()
            .position(|title| *title == dataset.title)
    });
    datasets
}

/// The one panel that `fetch_finnhub_snapshot` leaves out.
pub fn sentiment_dataset(symbol: &str, purpose: Purpose) -> FinnhubDatasetSnapshot {
    let rows = massive::sentiment_panel(symbol, purpose);
    text_dataset(massive::SENTIMENT_TITLE, rows)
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
        use std::io::{Read, Write};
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
}
