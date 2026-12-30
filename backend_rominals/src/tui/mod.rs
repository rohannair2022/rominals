mod analysts_tab;
pub(crate) mod candles;
pub(crate) mod controls;
mod datasets;
mod evidence_tab;
mod explain;
mod health;
pub(crate) mod indicators;
mod journal_tab;
mod keymap;
mod palette;
mod portfolio_tab;
#[cfg(test)]
mod preview;
mod radar;
#[cfg(test)]
mod regression;
mod risk_view;
mod screener_tab;
mod state;
mod technical;
mod theme;
mod valuation_tab;
mod view;
mod watchlist;

use crate::alerts;
use crate::analysts;
use crate::api::feeds::{self, FeedConfig};
use crate::api::finnhub::{
    FinnhubClient, FinnhubDatasetSnapshot, FinnhubSnapshot, FinnhubUpdate, fetch_finnhub_snapshot,
    sentiment_dataset,
};
use crate::api::fmp;
use crate::api::google_news;
use crate::api::massive;
use crate::api::mlx::{
    AnalysisUpdate, SummaryUpdate, analyze_company_workers, llm_backend_label,
    preload_worker_models, shutdown_mlx_server,
};
use crate::api::net::{Load, Purpose};
use crate::api::news;
use crate::api::news_store::NewsStore;
use crate::api::ninjas;
use crate::api::yahoo::{
    CandleRange, DailyHistory, Meta, QuoteSnapshot, fetch_daily_history, fetch_quote_or_last,
    fetch_two_years, stale_history,
};
use crate::env::env_value;
use crate::facts::{self, Found};
use crate::forecast::{Forecast, Prospects};
use crate::guard::Sheet;
use crate::holdings::{self, Change, Report};
use crate::market;
use crate::quant::{self, Outlook};
use crate::screener::{self, Ask, Detail, Row, Scope, Screen};
use crate::technical::{BENCHMARK, Earnings, Facts, Summary, analyze, summarize};
use crate::watch::notes::{self, ChartNote, NotesRequest};
use crate::watch::{self, WatchEvent};
use chrono::{Local, NaiveDate, Utc};
use crossterm::cursor;
use crossterm::event::{self};
use crossterm::execute;
use crossterm::terminal;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use state::{App, MAX_NEWS_ROWS, MainTab, SummaryStatus};
use std::error::Error;
use std::io;
use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};
use theme::Theme;
use valuation_tab::Valued;
use view::draw_ui;

const YAHOO_STREAM_POLL_INTERVAL: Duration = Duration::from_secs(2);
/// How often the chart on screen is searched for new moves.
/// How often the positions are priced while they are on screen.
const PORTFOLIO_INTERVAL: Duration = Duration::from_secs(60);
const NOTES_INTERVAL: Duration = Duration::from_secs(2 * 60);

struct MlxShutdownGuard;

impl Drop for MlxShutdownGuard {
    fn drop(&mut self) {
        shutdown_mlx_server();
    }
}

enum AnalysisEvent {
    PreloadComplete {
        result: Result<(), String>,
    },
    /// One of the data panels. They come in any order.
    DatasetReady {
        request_id: u64,
        dataset: FinnhubDatasetSnapshot,
    },
    /// Every data panel has been sent.
    FinnhubComplete {
        request_id: u64,
        ticker: String,
        result: Result<FinnhubSnapshot, String>,
    },
    YahooComplete {
        request_id: u64,
        ticker: String,
        range: CandleRange,
        result: Result<QuoteSnapshot, String>,
    },
    OutlookReady {
        request_id: u64,
        outlook: Outlook,
    },
    ForecastReady {
        request_id: u64,
        forecast: Forecast,
    },
    /// Sent twice: at once, and again when the earnings date is known.
    TechnicalReady {
        request_id: u64,
        result: Box<Result<Facts, String>>,
    },
    TechnicalSummary {
        request_id: u64,
        result: Result<Summary, String>,
    },
    /// The regular refresh of the stock on screen.
    QuoteRefreshed {
        ticker: String,
        range: CandleRange,
        result: Result<QuoteSnapshot, String>,
    },
    Watch(WatchEvent),
    Analysts(analysts::Update),
    Radar(Box<ninjas::Panels>),
    Portfolio(Box<Result<Report, String>>),
    Screen(Box<Screen>),
    /// Yahoo's figures for one row of the market.
    ScreenDetail(String, Box<Detail>),
    Valuation {
        ticker: String,
        result: Box<Result<Valued, String>>,
    },
    /// News behind the moves on a chart.
    ChartNotes {
        ticker: String,
        range: CandleRange,
        notes: Vec<ChartNote>,
    },
    /// One story the model judged important. `live` ones came out after the
    /// ticker was loaded.
    MoverFound {
        request_id: u64,
        ticker: String,
        story: google_news::Story,
        live: bool,
    },
    /// Replaces Market Movers, as JSON: when nothing was found or judged.
    MoversComplete {
        request_id: u64,
        ticker: String,
        result: Result<String, String>,
    },
    /// Google News stories for the Market News panel, from the first load.
    HeadlinesFound {
        request_id: u64,
        ticker: String,
        stories: Vec<google_news::Story>,
    },
    /// A live check has finished, with new stories for the Market News panel.
    MoversChecked {
        request_id: u64,
        ticker: String,
        result: Result<Vec<google_news::Story>, String>,
    },
    /// One live check of the Finnhub news panels, by panel title. `None`
    /// means the request failed.
    NewsChecked {
        request_id: u64,
        ticker: String,
        panels: [(&'static str, Option<Vec<serde_json::Value>>); 2],
    },
    /// RSS stories for the Market News panel, whatever ticker is loaded.
    FeedNews {
        items: Vec<news::NewsItem>,
        live: bool,
        status: String,
    },
    /// Whether the background alerts are running, or what they wait for.
    Alerts(Result<String, String>),
    Analysis {
        request_id: u64,
        ticker: String,
        update: AnalysisUpdate,
    },
    Complete {
        request_id: u64,
        ticker: String,
        result: Result<(), String>,
    },
}

fn queue_model_preload(analysis_tx: &Sender<AnalysisEvent>) {
    let tx = analysis_tx.clone();

    thread::spawn(move || {
        let result = preload_worker_models().map_err(|err| err.to_string());

        let _ = tx.send(AnalysisEvent::PreloadComplete { result });
    });
}

/// Fetches what every ticker needs before the first one is loaded. Each answer
/// is kept where it is asked for, so a load that comes sooner waits for the
/// call already under way.
fn prefetch_shared_data() {
    thread::spawn(|| fetch_daily_history(BENCHMARK).is_ok());
    thread::spawn(|| FinnhubClient::from_env().is_ok_and(|client| client.general_news().is_ok()));
    if fmp::enabled() {
        thread::spawn(fmp::market_backdrop);
    }
    if google_news::enabled() {
        thread::spawn(google_news::fetch_topic_stories);
    }
}

/// Collects Google News stories and has the model pick the ones that matter,
/// passing each on as it is picked. Returns the strongest, or the unjudged
/// ones if the model fails, and a watch for stories that come out later.
fn gather_market_movers(
    purpose: Purpose,
    ticker: &str,
    company: Option<&str>,
    topic_stories: Result<Vec<google_news::Story>, String>,
    on_headlines: impl Fn(Vec<google_news::Story>),
    on_pick: impl Fn(&google_news::Story) + Sync,
    on_update: impl Fn(Result<String, String>),
) -> (Vec<google_news::Story>, google_news::Watch) {
    let company_stories = google_news::fetch_company_stories(ticker, company);
    let stories = match (topic_stories, company_stories) {
        (Err(err), Err(_)) => {
            on_update(Err(err));
            return (Vec::new(), google_news::Watch::new(ticker, company, &[]));
        }
        (topics, company) => {
            let mut stories = company.unwrap_or_default();
            stories.extend(topics.unwrap_or_default());
            stories
        }
    };
    let to_json = |stories: &[google_news::Story]| {
        serde_json::to_string(stories).map_err(|err| err.to_string())
    };

    let now = Utc::now().timestamp();
    on_headlines(google_news::latest_headlines(&stories, now));
    let watch = google_news::Watch::new(ticker, company, &stories);
    let candidates = google_news::select_candidates(ticker, company, stories, now);
    let shown = Mutex::new(Vec::new());
    let result = google_news::screen(purpose, ticker, company, &candidates, |story| {
        on_pick(story);
        shown
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(story.clone());
    });
    let shown = shown
        .into_inner()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let movers = match result {
        Ok(picks) => picks,
        // The model stopped part-way: keep what it had picked.
        Err(_) if !shown.is_empty() => shown,
        Err(_) => candidates,
    };
    if movers.is_empty() || movers[0].impact == google_news::Impact::Unrated {
        on_update(to_json(&movers));
    }
    (movers, watch)
}

/// Checks for new stories until another ticker is loaded or the app closes.
fn watch_market_movers(
    mut watch: google_news::Watch,
    load: Load,
    request_id: u64,
    ticker: &str,
    tx: &Sender<AnalysisEvent>,
) {
    let mut wait = google_news::CHECK_INTERVAL;
    let mut last_check = Instant::now();
    loop {
        // Counted from the start of the last check, so slow ones don't add up.
        thread::sleep(wait.saturating_sub(last_check.elapsed()));
        if !load.is_newest() {
            return;
        }
        last_check = Instant::now();
        let result = watch.check(Purpose::Load(load), |story| {
            let _ = tx.send(AnalysisEvent::MoverFound {
                request_id,
                ticker: ticker.to_string(),
                story: story.clone(),
                live: true,
            });
        });
        wait = google_news::wait_after(&result);
        let event = AnalysisEvent::MoversChecked {
            request_id,
            ticker: ticker.to_string(),
            result,
        };
        if tx.send(event).is_err() {
            return;
        }
    }
}

/// Refreshes the Finnhub news panels until another ticker is loaded or the
/// app closes.
fn watch_finnhub_news(load: Load, request_id: u64, ticker: &str, tx: &Sender<AnalysisEvent>) {
    let Ok(client) = FinnhubClient::from_env() else {
        return;
    };
    let client = client.working_for(Purpose::Background);
    let mut last_check = Instant::now();
    loop {
        thread::sleep(news::CHECK_INTERVAL.saturating_sub(last_check.elapsed()));
        if !load.is_newest() {
            return;
        }
        last_check = Instant::now();
        let event = AnalysisEvent::NewsChecked {
            request_id,
            ticker: ticker.to_string(),
            panels: news::fetch_latest_rows(&client, ticker),
        };
        if tx.send(event).is_err() {
            return;
        }
    }
}

/// Shows the saved RSS stories, then polls the feeds until the app closes.
/// Runs on its own thread, so neither the network nor the database can hold
/// up drawing.
fn watch_feeds(tx: &Sender<AnalysisEvent>) -> Result<(), Box<dyn Error>> {
    let config = FeedConfig::from_env()?;
    let limit = MAX_NEWS_ROWS as i64;
    let store = NewsStore::open_default()?;
    let (mut last_id, saved) = store.totals()?;
    tx.send(AnalysisEvent::FeedNews {
        items: store.latest(limit)?,
        live: false,
        status: format!("CHECKING FEEDS  {saved} SAVED "),
    })?;
    drop(store);

    let mut failed = 0;
    feeds::run(&config, feeds::log_to_file, |store, round| {
        if round.asked > 0 {
            failed = round.failed;
        }
        let update = store
            .totals()
            .and_then(|totals| Ok((totals, store.since(last_id, limit)?)));
        let ((newest_id, saved), items) = match update {
            Ok(update) => update,
            Err(err) => {
                feeds::log_to_file(&format!("warning: news database: {err}"));
                return true;
            }
        };
        // Nothing is new when there was nothing before.
        let live = last_id > 0;
        last_id = newest_id;
        let failures = match failed {
            0 => String::new(),
            count => format!("  {count} FAILED"),
        };
        tx.send(AnalysisEvent::FeedNews {
            items,
            live,
            status: format!(
                "LIVE {}  {saved} SAVED{failures} ",
                Local::now().format("%H:%M")
            ),
        })
        .is_ok()
    })
}

fn queue_analysis_request(
    app: &mut App,
    ticker: &str,
    analysis_tx: &Sender<AnalysisEvent>,
    yahoo_range: CandleRange,
) {
    app.analysis_request_id = app.analysis_request_id.saturating_add(1);
    app.analysis_loading = true;
    app.outlook = None;
    app.forecast = None;
    app.reset_technical();
    app.reset_mlx_sections();
    app.reset_summary();
    app.finnhub_status = Some("Fetching this dataset...".to_string());
    app.reset_finnhub_datasets();

    let request_id = app.analysis_request_id;
    let load = Load::start(request_id);
    let ticker = ticker.to_string();
    let comparison_ticker = app.comparison_ticker.clone();
    let tx = analysis_tx.clone();
    thread::spawn(move || {
        run_analysis_request(
            load,
            request_id,
            &ticker,
            comparison_ticker.as_deref(),
            yahoo_range,
            &tx,
        );
    });
}

/// The company's name, the way Yahoo writes it.
fn company_name(meta: &Meta) -> Option<String> {
    meta.long_name.clone().or_else(|| meta.short_name.clone())
}

/// Loads a ticker. Every source has a thread of its own and sends what it
/// finds to the screen at once; only the AI analysis at the end needs it all.
fn run_analysis_request(
    load: Load,
    request_id: u64,
    ticker: &str,
    comparison_ticker: Option<&str>,
    yahoo_range: CandleRange,
    tx: &Sender<AnalysisEvent>,
) {
    let purpose = Purpose::Load(load);
    let (outlook_tx, outlook_rx) = mpsc::channel();
    // Not waited for: with 5 calls a minute it can take a while.
    let (news_tx, symbol) = (tx.clone(), ticker.to_string());
    thread::spawn(move || {
        let dataset = sentiment_dataset(&symbol, purpose);
        let _ = news_tx.send(AnalysisEvent::DatasetReady {
            request_id,
            dataset,
        });
    });

    let (subject, sheet) = thread::scope(|scope| {
        let quote = scope.spawn(|| load_quote(request_id, ticker, yahoo_range, tx));
        let topics = google_news::enabled().then(|| scope.spawn(google_news::fetch_topic_stories));
        let daily = scope.spawn(|| load_daily(request_id, ticker, tx));
        let comparison = scope.spawn(|| {
            let name = comparison_ticker.filter(|name| *name != ticker)?;
            Some((name, fetch_daily_history(name).ok()?))
        });
        let finnhub = scope.spawn(move || load_finnhub(load, request_id, ticker, tx, &outlook_tx));

        // The search needs the company's name.
        let quoted = quote.join().ok().flatten();
        let company = quoted.as_ref().and_then(company_name);
        let subject = google_news::subject(ticker, company.as_deref());
        let movers = topics.map(|topics| {
            scope.spawn(move || {
                let topics = topics
                    .join()
                    .unwrap_or_else(|_| Err("Google News fetch panicked.".to_string()));
                load_movers(load, request_id, ticker, company.as_deref(), topics, tx)
            })
        });

        // Nothing is worked out from a price that is known to be old.
        let price = quoted
            .as_ref()
            .filter(|meta| meta.stale_seconds.is_none())
            .and_then(|meta| meta.regular_market_price);
        // Closed without a message when Finnhub can't be used at all.
        let (prospects, next_earnings) = outlook_rx.recv().unwrap_or_default();
        let (technical, outlook, yearly_move) = match daily.join() {
            Ok(daily) => {
                let mut result = daily.technical(ticker, Earnings::from(next_earnings));
                if let (Ok(facts), Some(age)) = (&mut result, stale_history(ticker)) {
                    facts.notes.push(format!(
                        "Yahoo gave no new daily prices, so these are {} minutes old",
                        age.as_secs() / 60
                    ));
                }
                let technical = result.as_ref().ok().cloned();
                let _ = tx.send(AnalysisEvent::TechnicalReady {
                    request_id,
                    result: Box::new(result),
                });
                if let Some(facts) = technical.clone() {
                    let tx = tx.clone();
                    thread::spawn(move || {
                        // Another ticker may have been loaded in the meantime.
                        if load.is_newest() {
                            let result = summarize(purpose, &facts);
                            let _ = tx.send(AnalysisEvent::TechnicalSummary { request_id, result });
                        }
                    });
                }
                (technical, daily.outlook, daily.yearly_move)
            }
            Err(_) => {
                let _ = tx.send(AnalysisEvent::TechnicalReady {
                    request_id,
                    result: Box::new(Err("The analysis stopped unexpectedly".to_string())),
                });
                (None, None, None)
            }
        };
        let forecast = prospects
            .zip(price)
            .and_then(|(prospects, price)| Forecast::new(&prospects, price, yearly_move));
        if let Some(forecast) = forecast.clone() {
            let _ = tx.send(AnalysisEvent::ForecastReady {
                request_id,
                forecast,
            });
        }

        let datasets = finnhub.join().unwrap_or_default();
        let movers = movers
            .and_then(|movers| movers.join().ok())
            .unwrap_or_default();
        let comparison = comparison.join().ok().flatten();
        let sheet: Sheet = facts::sheet(&Found {
            ticker,
            today: Utc::now().date_naive(),
            meta: quoted.as_ref(),
            technical: technical.as_ref(),
            outlook: outlook.as_ref(),
            forecast: forecast.as_ref(),
            datasets: &datasets,
            movers: &movers,
            ratings: &analysts::saved(ticker),
            comparison: comparison.as_ref().map(|(name, prices)| (*name, prices)),
        });
        (subject, sheet)
    });
    if !load.is_newest() {
        return;
    }

    let result = analyze_company_workers(purpose, &subject, sheet, |update| {
        let _ = tx.send(AnalysisEvent::Analysis {
            request_id,
            ticker: ticker.to_string(),
            update,
        });
    })
    .map_err(|err| err.to_string());
    let _ = tx.send(AnalysisEvent::Complete {
        request_id,
        ticker: ticker.to_string(),
        result,
    });
}

fn load_quote(
    request_id: u64,
    ticker: &str,
    range: CandleRange,
    tx: &Sender<AnalysisEvent>,
) -> Option<Meta> {
    let result = fetch_quote_or_last(ticker, range, Purpose::User).map_err(|err| err.to_string());
    let quoted = result.as_ref().ok().map(|snapshot| snapshot.meta.clone());
    let _ = tx.send(AnalysisEvent::YahooComplete {
        request_id,
        ticker: ticker.to_string(),
        range,
        result,
    });
    quoted
}

/// Five years of daily prices, and what follows from them.
struct Daily {
    history: Result<DailyHistory, String>,
    benchmark: Option<DailyHistory>,
    outlook: Option<Outlook>,
    yearly_move: Option<f64>,
}

impl Daily {
    fn technical(&self, ticker: &str, earnings: Earnings) -> Result<Facts, String> {
        let history = self.history.as_ref().map_err(String::clone)?;
        analyze(ticker, history, self.benchmark.as_ref(), earnings)
    }
}

/// Sends the outlook and a first technical analysis, still without the date
/// of the next earnings report.
fn load_daily(request_id: u64, ticker: &str, tx: &Sender<AnalysisEvent>) -> Daily {
    thread::scope(|scope| {
        let benchmark =
            (ticker != BENCHMARK).then(|| scope.spawn(|| fetch_daily_history(BENCHMARK).ok()));
        let history = fetch_daily_history(ticker).map_err(|err| err.to_string());
        let candles = history
            .as_ref()
            .map(|history| history.candles())
            .unwrap_or_default();
        let outlook = Outlook::new(&candles);
        if let Some(outlook) = outlook.clone() {
            let _ = tx.send(AnalysisEvent::OutlookReady {
                request_id,
                outlook,
            });
        }
        let daily = Daily {
            history,
            benchmark: benchmark.and_then(|handle| handle.join().ok().flatten()),
            outlook,
            yearly_move: quant::yearly_move(&candles),
        };
        let _ = tx.send(AnalysisEvent::TechnicalReady {
            request_id,
            result: Box::new(daily.technical(ticker, Earnings::Checking)),
        });
        daily
    })
}

/// Fills the data panels and returns what is in them. What the
/// forecast needs goes to `outlook` as soon as it is there.
fn load_finnhub(
    load: Load,
    request_id: u64,
    ticker: &str,
    tx: &Sender<AnalysisEvent>,
    outlook: &Sender<(Option<Prospects>, Option<NaiveDate>)>,
) -> Vec<FinnhubDatasetSnapshot> {
    let result = fetch_finnhub_snapshot(ticker, Purpose::Load(load), |update| match update {
        FinnhubUpdate::Dataset(dataset) => {
            let _ = tx.send(AnalysisEvent::DatasetReady {
                request_id,
                dataset,
            });
        }
        FinnhubUpdate::Outlook {
            prospects,
            next_earnings,
        } => {
            let _ = outlook.send((prospects, next_earnings));
        }
    })
    .map_err(|err| err.to_string());
    let datasets = result
        .as_ref()
        .map(|snapshot| snapshot.datasets.clone())
        .unwrap_or_default();
    let _ = tx.send(AnalysisEvent::FinnhubComplete {
        request_id,
        ticker: ticker.to_string(),
        result,
    });
    if !datasets.is_empty() {
        let tx = tx.clone();
        let ticker = ticker.to_string();
        thread::spawn(move || watch_finnhub_news(load, request_id, &ticker, &tx));
    }
    datasets
}

/// Finds the news that moves the stock, and goes on watching for more.
fn load_movers(
    load: Load,
    request_id: u64,
    ticker: &str,
    company: Option<&str>,
    topics: Result<Vec<google_news::Story>, String>,
    tx: &Sender<AnalysisEvent>,
) -> Vec<google_news::Story> {
    let (movers, watch) = gather_market_movers(
        Purpose::Load(load),
        ticker,
        company,
        topics,
        |stories| {
            let _ = tx.send(AnalysisEvent::HeadlinesFound {
                request_id,
                ticker: ticker.to_string(),
                stories,
            });
        },
        |story| {
            let _ = tx.send(AnalysisEvent::MoverFound {
                request_id,
                ticker: ticker.to_string(),
                story: story.clone(),
                live: false,
            });
        },
        |result| {
            let _ = tx.send(AnalysisEvent::MoversComplete {
                request_id,
                ticker: ticker.to_string(),
                result,
            });
        },
    );
    // On its own thread, so checks don't wait for the analysis.
    let tx = tx.clone();
    let ticker = ticker.to_string();
    thread::spawn(move || watch_market_movers(watch, load, request_id, &ticker, &tx));
    movers
}

fn fetch_and_store_quote(
    app: &mut App,
    ticker: &str,
    analysis_tx: &Sender<AnalysisEvent>,
    run_analysis: bool,
) {
    app.active_ticker = Some(ticker.to_string());
    app.prune_yahoo_live_prices(Utc::now().timestamp_millis());

    if run_analysis {
        app.error = None;
        app.chart_notes.clear();
        app.quote = None;
        app.yahoo_candles.clear();
        app.yahoo_live_prices.clear();
        queue_analysis_request(app, ticker, analysis_tx, app.yahoo_range);
        return;
    }

    // On its own thread, so that a slow answer can't hold up the keys.
    let (ticker, range) = (ticker.to_string(), app.yahoo_range);
    let wanted = Some((ticker.clone(), range));
    if app.quote_in_flight == wanted {
        return;
    }
    app.quote_in_flight = wanted;
    let tx = analysis_tx.clone();
    thread::spawn(move || {
        let result =
            fetch_quote_or_last(&ticker, range, Purpose::User).map_err(|err| err.to_string());
        let _ = tx.send(AnalysisEvent::QuoteRefreshed {
            ticker,
            range,
            result,
        });
    });
}

fn apply_analysis_event(app: &mut App, event: AnalysisEvent) {
    match event {
        AnalysisEvent::PreloadComplete { result } => {
            if app.analysis_loading {
                return;
            }

            if let Err(err) = result {
                app.error = Some(format!("{} preload warning: {err}", llm_backend_label()));
            }
        }
        AnalysisEvent::DatasetReady {
            request_id,
            dataset,
        } => {
            if request_id == app.analysis_request_id {
                app.apply_dataset(dataset);
            }
        }
        AnalysisEvent::FinnhubComplete {
            request_id,
            ticker,
            result,
        } => {
            if request_id != app.analysis_request_id
                || app.active_ticker.as_deref() != Some(ticker.as_str())
            {
                return;
            }

            match result {
                Ok(snapshot) => {
                    app.finnhub_status = Some(
                        "Finnhub datasets loaded. Use the Finnhub tab to inspect each endpoint."
                            .to_string(),
                    );
                    app.fmp_calls_left = snapshot.fmp_calls_left;
                    app.ninjas_calls_left = snapshot.ninjas_calls_left;
                }
                Err(err) => {
                    app.finnhub_status = Some(format!("Finnhub unavailable: {err}"));
                }
            }
        }
        AnalysisEvent::YahooComplete {
            request_id,
            ticker,
            range,
            result,
        } => {
            if request_id != app.analysis_request_id
                || range != app.yahoo_range
                || app.active_ticker.as_deref() != Some(ticker.as_str())
            {
                return;
            }

            match result {
                Ok(snapshot) => {
                    // An old price is no point on the live line.
                    if snapshot.meta.stale_seconds.is_none()
                        && let Some(price) = snapshot.meta.regular_market_price
                    {
                        app.push_yahoo_live_price(Utc::now().timestamp_millis(), price);
                    }
                    app.quote = Some(snapshot.meta);
                    app.yahoo_candles = snapshot.candles;
                }
                Err(err) => {
                    app.error = Some(format!("Quote error: {err}"));
                    app.quote = None;
                    app.yahoo_candles.clear();
                    app.yahoo_live_prices.clear();
                }
            }
        }
        AnalysisEvent::OutlookReady {
            request_id,
            outlook,
        } => {
            if request_id == app.analysis_request_id {
                app.outlook = Some(outlook);
            }
        }
        AnalysisEvent::ForecastReady {
            request_id,
            forecast,
        } => {
            if request_id == app.analysis_request_id {
                app.forecast = Some(forecast);
            }
        }
        AnalysisEvent::TechnicalReady { request_id, result } => {
            if request_id == app.analysis_request_id {
                app.technical = Some(*result);
            }
        }
        AnalysisEvent::TechnicalSummary { request_id, result } => {
            if request_id == app.analysis_request_id {
                app.technical_summary = Some(result);
            }
        }
        AnalysisEvent::QuoteRefreshed {
            ticker,
            range,
            result,
        } => {
            let refreshed = Some((ticker, range));
            if app.quote_in_flight == refreshed {
                app.quote_in_flight = None;
            }
            // Another stock or range may have been chosen in the meantime.
            if refreshed
                != app
                    .active_ticker
                    .clone()
                    .map(|active| (active, app.yahoo_range))
            {
                return;
            }
            match result {
                Ok(snapshot) => {
                    // An old price is no point on the live line.
                    if snapshot.meta.stale_seconds.is_none()
                        && let Some(price) = snapshot.meta.regular_market_price
                    {
                        app.push_yahoo_live_price(Utc::now().timestamp_millis(), price);
                    }
                    app.error = None;
                    app.quote = Some(snapshot.meta);
                    app.yahoo_candles = snapshot.candles;
                }
                Err(err) => app.error = Some(format!("Quote error: {err}")),
            }
        }
        // The main loop handles these, because they can ring the bell.
        AnalysisEvent::Watch(_) => {}
        AnalysisEvent::Analysts(update) => app.set_analysts(update),
        AnalysisEvent::Portfolio(result) => app.set_portfolio(*result),
        AnalysisEvent::ScreenDetail(ticker, detail) => {
            app.screen_details.insert(ticker, *detail);
        }
        // The other stocks may have been chosen in the meantime.
        AnalysisEvent::Screen(screen) if screen.scope != app.screen_scope => {}
        AnalysisEvent::Screen(screen) => {
            app.screen = Some(*screen);
            let last = app.screened().len().saturating_sub(1);
            app.screen_selected = app.screen_selected.min(last);
        }
        AnalysisEvent::Valuation { ticker, result } => {
            if app.valuation_asked.as_ref() == Some(&ticker) {
                app.valuation_asked = None;
                app.valuation_scroll = 0;
                app.valuation = Some((ticker, *result));
            }
        }
        AnalysisEvent::Radar(panels) => {
            app.radar = Some(*panels);
            app.ninjas_calls_left = ninjas::calls_left();
        }
        AnalysisEvent::ChartNotes {
            ticker,
            range,
            notes,
        } => {
            if app.active_ticker.as_deref() == Some(ticker.as_str()) && range == app.yahoo_range {
                app.chart_notes = notes;
            }
        }
        AnalysisEvent::MoverFound {
            request_id,
            ticker,
            story,
            live,
        } => {
            if request_id == app.analysis_request_id
                && app.active_ticker.as_deref() == Some(ticker.as_str())
            {
                app.add_market_mover(&story, live);
            }
        }
        AnalysisEvent::MoversComplete {
            request_id,
            ticker,
            result,
        } => {
            if request_id == app.analysis_request_id
                && app.active_ticker.as_deref() == Some(ticker.as_str())
            {
                app.set_market_movers(result);
            }
        }
        AnalysisEvent::HeadlinesFound {
            request_id,
            ticker,
            stories,
        } => {
            if request_id == app.analysis_request_id
                && app.active_ticker.as_deref() == Some(ticker.as_str())
            {
                app.add_google_headlines(&stories, false);
            }
        }
        AnalysisEvent::MoversChecked {
            request_id,
            ticker,
            result,
        } => {
            if request_id == app.analysis_request_id
                && app.active_ticker.as_deref() == Some(ticker.as_str())
            {
                app.movers_live = Some(match result {
                    Ok(headlines) => {
                        app.add_google_headlines(&headlines, true);
                        format!("LIVE {} ", Local::now().format("%H:%M"))
                    }
                    Err(err)
                        if google_news::wait_after::<()>(&Err(err.clone()))
                            > google_news::CHECK_INTERVAL =>
                    {
                        "PAUSED 15 MIN BY GOOGLE ".to_string()
                    }
                    Err(_) => "LAST CHECK FAILED, RETRYING ".to_string(),
                });
            }
        }
        AnalysisEvent::NewsChecked {
            request_id,
            ticker,
            panels,
        } => {
            if request_id == app.analysis_request_id
                && app.active_ticker.as_deref() == Some(ticker.as_str())
            {
                app.news_live = Some(if panels.iter().all(|(_, rows)| rows.is_some()) {
                    format!("LIVE {} ", Local::now().format("%H:%M"))
                } else {
                    "LAST CHECK FAILED, RETRYING ".to_string()
                });
                for (title, rows) in panels {
                    if let Some(rows) = rows {
                        app.add_news(title, rows, true);
                    }
                }
            }
        }
        AnalysisEvent::FeedNews {
            items,
            live,
            status,
        } => {
            app.add_feed_news(&items, live);
            app.feeds_live = Some(status);
        }
        AnalysisEvent::Alerts(status) => app.alerts = Some(status),
        AnalysisEvent::Analysis {
            request_id,
            ticker,
            update,
        } => {
            if request_id != app.analysis_request_id
                || app.active_ticker.as_deref() != Some(ticker.as_str())
            {
                return;
            }

            match update {
                AnalysisUpdate::Chunk(section) => {
                    if let Some(slot) = app.mlx_sections.get_mut(section.index) {
                        slot.title = section.title;
                        let content = slot.content.get_or_insert_with(String::new);
                        content.push_str(&section.chunk);
                    }
                }
                AnalysisUpdate::Section(section) => {
                    if let Some(slot) = app.mlx_sections.get_mut(section.index) {
                        slot.title = section.title;
                        slot.content = Some(section.content);
                    }
                }
                AnalysisUpdate::Summary(SummaryUpdate::Started { worker_title }) => {
                    app.summary.status = SummaryStatus::Condensing { worker_title };
                }
                AnalysisUpdate::Summary(SummaryUpdate::Chunk(chunk)) => {
                    app.summary.content.push_str(&chunk);
                }
                AnalysisUpdate::Summary(SummaryUpdate::Complete(Ok(text))) => {
                    app.summary.content = text;
                    app.summary.status = SummaryStatus::Ready;
                }
                AnalysisUpdate::Summary(SummaryUpdate::Complete(Err(err))) => {
                    app.summary.status = SummaryStatus::Failed(err);
                }
            }
        }
        AnalysisEvent::Complete {
            request_id,
            ticker,
            result,
        } => {
            if request_id != app.analysis_request_id
                || app.active_ticker.as_deref() != Some(ticker.as_str())
            {
                return;
            }

            app.analysis_loading = false;
            if let Err(err) = result {
                app.summary.status = SummaryStatus::Failed(err.clone());
                app.error = Some(format!("Analysis error: {err}"));
            }
        }
    }
}

/// Returns true when the bell should ring for a watchlist move.
fn drain_analysis_events(app: &mut App, analysis_rx: &Receiver<AnalysisEvent>) -> bool {
    let mut ring = false;
    while let Ok(event) = analysis_rx.try_recv() {
        match event {
            AnalysisEvent::Watch(event) => ring |= app.apply_watch_event(event),
            event => apply_analysis_event(app, event),
        }
    }
    ring
}

/// Starts watching the watchlist. A message to the returned sender makes it
/// read the list again.
fn start_watchlist(tx: &Sender<AnalysisEvent>) -> Sender<()> {
    let (wake, woken) = mpsc::channel();
    let tx = tx.clone();
    thread::spawn(move || {
        let send = alerts::enabled_in_dashboard() && watch::sending_enabled();
        let result = watch::run(woken, send, alerts::log_to_file, move |event| {
            tx.send(AnalysisEvent::Watch(event)).is_ok()
        });
        if let Err(err) = result {
            alerts::log_to_file(&format!("watchlist stopped: {err}"));
        }
    });
    wake
}

fn start_chart_notes(tx: &Sender<AnalysisEvent>) -> Sender<NotesRequest> {
    let (ask, requests) = mpsc::channel();
    let tx = tx.clone();
    thread::spawn(move || {
        notes::run(&requests, |ticker, range, notes| {
            tx.send(AnalysisEvent::ChartNotes {
                ticker: ticker.to_string(),
                range,
                notes,
            })
            .is_ok()
        });
    });
    ask
}

/// The screener's prices are daily ones, so this only catches a new day.
const SCREEN_INTERVAL: Duration = Duration::from_secs(15 * 60);
/// While the market's prices are still coming in.
const SCREEN_LOADING_INTERVAL: Duration = Duration::from_secs(20);
/// Rows that are only scrolled past are not worth a call.
const SCREEN_SETTLED: Duration = Duration::from_millis(300);

/// What the Screener tab needs now, and how soon it needs it again.
fn screen_wanted(app: &App) -> (Ask, Duration) {
    match app.screen_scope {
        Scope::Watchlist => (Ask::Watchlist(app.watchlist.clone()), SCREEN_INTERVAL),
        Scope::Market => {
            let note = app
                .screen
                .as_ref()
                .and_then(|screen| screen.market.as_ref());
            let loading = note.is_some_and(|note| note.days_loaded < note.days_wanted);
            let interval = if loading {
                SCREEN_LOADING_INTERVAL
            } else {
                SCREEN_INTERVAL
            };
            (Ask::Market(app.screen_filter.days_needed()), interval)
        }
    }
}

fn start_screener(tx: &Sender<AnalysisEvent>) -> Sender<Ask> {
    let (ask, asked) = mpsc::channel();
    let tx = tx.clone();
    thread::spawn(move || {
        screener::run(&asked, |screen| {
            tx.send(AnalysisEvent::Screen(Box::new(screen))).is_ok()
        });
    });
    ask
}

/// Which rows on screen Yahoo is asked about, and when.
#[derive(Default)]
struct DetailRequests {
    lacking: Vec<Row>,
    since: Option<Instant>,
    sent: Vec<Row>,
}

impl DetailRequests {
    /// The rows to ask for now: those on screen, once it has stood still and
    /// if one of them is new.
    fn next(&mut self, lacking: &[Row], now: Instant) -> Option<Vec<Row>> {
        if lacking != self.lacking {
            self.lacking = lacking.to_vec();
            self.since = Some(now);
        }
        // Tried again later, a row that failed is new.
        if lacking.is_empty() {
            self.sent.clear();
        }
        let settled = self
            .since
            .is_some_and(|since| now - since >= SCREEN_SETTLED);
        let new = lacking.iter().any(|row| !self.sent.contains(row));
        (settled && new).then(|| {
            self.sent = lacking.to_vec();
            self.sent.clone()
        })
    }
}

fn start_screen_details(tx: &Sender<AnalysisEvent>) -> Sender<Vec<Row>> {
    let (ask, asked) = mpsc::channel();
    let tx = tx.clone();
    thread::spawn(move || {
        screener::run_details(
            &asked,
            |ticker| fetch_two_years(ticker).ok(),
            |ticker, detail| {
                let detail = Box::new(detail);
                tx.send(AnalysisEvent::ScreenDetail(ticker, detail)).is_ok()
            },
        );
    });
    ask
}

fn start_portfolio(tx: &Sender<AnalysisEvent>) -> Sender<Change> {
    let (ask, asked) = mpsc::channel();
    let tx = tx.clone();
    thread::spawn(move || {
        holdings::run(&asked, |result| {
            tx.send(AnalysisEvent::Portfolio(Box::new(result))).is_ok()
        });
    });
    ask
}

/// A panic on the drawing thread would leave the console in raw mode with its
/// message hidden. This puts the console back first. A panic on any other
/// thread only ends that thread, so the screen is left alone.
fn restore_terminal_on_panic() {
    let drawing = thread::current().id();
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if thread::current().id() == drawing {
            let _ = terminal::disable_raw_mode();
            let _ = execute!(io::stdout(), cursor::Show, terminal::LeaveAlternateScreen);
            report(info);
        } else {
            alerts::log_to_file(&format!("a background thread stopped: {info}"));
        }
    }));
}

pub(crate) fn run_tui(initial_ticker: Option<String>) -> Result<(), Box<dyn Error>> {
    let _mlx_shutdown_guard = MlxShutdownGuard;
    let mut stdout = io::stdout();
    restore_terminal_on_panic();

    terminal::enable_raw_mode()?;
    execute!(stdout, terminal::EnterAlternateScreen, cursor::Hide)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let run_result = (|| -> Result<(), Box<dyn Error>> {
        let (analysis_tx, analysis_rx) = mpsc::channel::<AnalysisEvent>();
        let mut app = App::default();
        let mut last_stream_poll = Instant::now();
        app.watchlist = watch::load_list();
        app.setting_problems =
            crate::env::problems(std::env::vars_os().filter_map(|(name, value)| {
                Some((name.into_string().ok()?, value.into_string().ok()?))
            }));
        if let Some(first) = app.setting_problems.first() {
            app.error = Some(format!("{first} (Ctrl+P HEALTH)"));
        }
        let no_color = env_value("NO_COLOR").is_some();
        match Theme::from_settings(env_value("ROMINALS_THEME").as_deref(), no_color) {
            Ok(theme) => app.theme = theme,
            Err(problem) => app.error = Some(problem),
        }
        app.fmp_calls_left = fmp::calls_left();
        app.ninjas_calls_left = ninjas::calls_left();
        let mut radar_asked: Option<Instant> = None;
        let wake_watchlist = start_watchlist(&analysis_tx);
        let ask_for_notes = start_chart_notes(&analysis_tx);
        let book = start_portfolio(&analysis_tx);
        let mut portfolio_asked: Option<Instant> = None;
        let screener = start_screener(&analysis_tx);
        let mut screen_asked = None;
        thread::spawn(market::keep_filled);
        let screen_details = start_screen_details(&analysis_tx);
        let mut detail_requests = DetailRequests::default();
        // The whole market comes first where it can be had.
        if massive::enabled() {
            app.switch_screen();
        }
        let mut notes_asked: Option<(String, CandleRange, Instant)> = None;
        let feeds_tx = analysis_tx.clone();
        thread::spawn(move || {
            if let Err(err) = watch_feeds(&feeds_tx) {
                feeds::log_to_file(&format!("RSS feeds stopped: {err}"));
            }
        });

        let analysts_tx = analysis_tx.clone();
        thread::spawn(move || {
            let send = alerts::enabled_in_dashboard() && analysts::sending_enabled();
            let result = analysts::run(send, alerts::log_to_file, |update| {
                analysts_tx.send(AnalysisEvent::Analysts(update)).is_ok()
            });
            if let Err(err) = result {
                alerts::log_to_file(&format!("analyst ratings stopped: {err}"));
            }
        });

        if alerts::enabled_in_dashboard() {
            let alerts_tx = analysis_tx.clone();
            thread::spawn(move || {
                alerts::run_in_background(|status| {
                    let status = status.map(str::to_string);
                    alerts_tx.send(AnalysisEvent::Alerts(status)).is_ok()
                });
            });
        }

        queue_model_preload(&analysis_tx);
        prefetch_shared_data();
        if let Some(ticker) = initial_ticker {
            app.visit(&ticker);
            fetch_and_store_quote(&mut app, &ticker, &analysis_tx, true);
            last_stream_poll = Instant::now();
        } else {
            // The one panel with something to show before a ticker is loaded.
            app.open_market_news();
        }

        loop {
            let moved = drain_analysis_events(&mut app, &analysis_rx);
            if app.update_entry_setup(Utc::now().timestamp()) || moved {
                execute!(io::stdout(), crossterm::style::Print('\x07'))?;
            }
            if app.watchlist_changed {
                app.watchlist_changed = false;
                if let Err(err) = watch::save_list(&app.watchlist) {
                    app.error = Some(format!("The watchlist could not be saved: {err}"));
                }
                let _ = wake_watchlist.send(());
            }
            for change in app.book_changes.drain(..) {
                let _ = book.send(change);
            }
            if app.active_tab != MainTab::Screener {
                screen_asked = None;
            } else {
                let (ask, interval) = screen_wanted(&app);
                if screen_asked
                    .as_ref()
                    .is_none_or(|(asked, time): &(Ask, Instant)| {
                        *asked != ask || time.elapsed() >= interval
                    })
                {
                    if let Ask::Market(days) = ask {
                        market::want(days);
                    }
                    screen_asked = Some((ask.clone(), Instant::now()));
                    let _ = screener.send(ask);
                }
                let lacking = app.screen_lacking.borrow();
                if let Some(rows) = detail_requests.next(&lacking, Instant::now()) {
                    let _ = screen_details.send(rows);
                }
            }
            if let Some((ticker, meta)) = valuation_tab::wanted(&app) {
                app.valuation_asked = Some(ticker.clone());
                let tx = analysis_tx.clone();
                thread::spawn(move || {
                    // Without an answer the tab would say it is reading for ever.
                    let result = std::panic::catch_unwind(|| valuation_tab::load(&ticker, &meta))
                        .unwrap_or_else(|_| Err("The valuation stopped unexpectedly".to_string()));
                    let _ = tx.send(AnalysisEvent::Valuation {
                        ticker,
                        result: Box::new(result),
                    });
                });
            }
            if !matches!(app.active_tab, MainTab::Portfolio | MainTab::Journal) {
                portfolio_asked = None;
            } else if portfolio_asked.is_none_or(|time| time.elapsed() >= PORTFOLIO_INTERVAL) {
                portfolio_asked = Some(Instant::now());
                let _ = book.send(Change::Look);
            }
            // Only fetched while someone is looking, as calls are few.
            if app.active_tab == MainTab::Radar
                && ninjas::enabled()
                && radar_asked
                    .is_none_or(|time| time.elapsed() >= radar::refresh_after(app.radar.as_ref()))
            {
                radar_asked = Some(Instant::now());
                let tx = analysis_tx.clone();
                thread::spawn(move || {
                    let _ = tx.send(AnalysisEvent::Radar(Box::new(ninjas::radar_panels())));
                });
            }
            if let (Some(ticker), Some(meta)) = (&app.active_ticker, &app.quote)
                && !app.yahoo_candles.is_empty()
                && notes_asked.as_ref().is_none_or(|(asked, range, time)| {
                    asked != ticker || *range != app.yahoo_range || time.elapsed() >= NOTES_INTERVAL
                })
            {
                notes_asked = Some((ticker.clone(), app.yahoo_range, Instant::now()));
                let _ = ask_for_notes.send(NotesRequest {
                    ticker: ticker.clone(),
                    name: meta.long_name.clone().or_else(|| meta.short_name.clone()),
                    range: app.yahoo_range,
                    candles: app.yahoo_candles.clone(),
                    previous_close: meta.chart_previous_close,
                });
            }
            let began = Instant::now();
            terminal.draw(|frame| draw_ui(frame, &app))?;
            app.health.drew(began.elapsed());

            if last_stream_poll.elapsed() >= YAHOO_STREAM_POLL_INTERVAL
                && let Some(ticker) = app.active_ticker.clone()
            {
                fetch_and_store_quote(&mut app, &ticker, &analysis_tx, false);
                last_stream_poll = Instant::now();
            }

            if !event::poll(Duration::from_millis(50))? {
                app.input_cursor_visible = !app.input_cursor_visible;
                continue;
            }

            let event = event::read()?;
            let keep_running =
                controls::handle_event(&mut app, event, |app, ticker, run_analysis| {
                    fetch_and_store_quote(app, ticker, &analysis_tx, run_analysis)
                });

            if !keep_running {
                break;
            }
        }

        Ok(())
    })();

    let cleanup_result = (|| -> io::Result<()> {
        terminal::disable_raw_mode()?;
        execute!(
            terminal.backend_mut(),
            cursor::Show,
            terminal::LeaveAlternateScreen
        )?;
        terminal.show_cursor()?;
        Ok(())
    })();

    cleanup_result?;
    run_result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_are_asked_for_once_the_screen_stands_still() {
        let row = |ticker: &str| (ticker.to_string(), "2026-12-24".parse().unwrap(), 1.0);
        let (first, second) = ([row("A"), row("B")], [row("B"), row("C")]);
        let mut requests = DetailRequests::default();
        let start = Instant::now();
        let at = |millis| start + Duration::from_millis(millis);
        assert_eq!(requests.next(&first, at(0)), None);
        // Scrolled on before it was asked for.
        assert_eq!(requests.next(&second, at(200)), None);
        assert_eq!(requests.next(&second, at(400)), None);
        assert_eq!(requests.next(&second, at(500)), Some(second.to_vec()));
        assert_eq!(requests.next(&second, at(900)), None);
        // B has come in; C is still on its way.
        assert_eq!(requests.next(&second[1..], at(1000)), None);
        assert_eq!(requests.next(&second[1..], at(2000)), None);
        assert_eq!(requests.next(&first, at(2100)), None);
        assert_eq!(requests.next(&first, at(2400)), Some(first.to_vec()));
        assert_eq!(requests.next(&[], at(3000)), None);
    }

    /// Loads a ticker the way Enter does, until the Technical tab is full:
    /// `cargo test --release live_ticker_load -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs the network, API keys and the local model"]
    fn live_ticker_load() {
        let ticker = std::env::var("ROMINALS_TEST_TICKERS").unwrap_or_else(|_| "AAPL".into());
        let (tx, rx) = mpsc::channel();
        let mut app = App::default();
        let start = Instant::now();
        let mut shown = false;
        fetch_and_store_quote(&mut app, &ticker, &tx, true);
        while app.technical_summary.is_none() && start.elapsed() < Duration::from_secs(100) {
            drain_analysis_events(&mut app, &rx);
            if app.technical.is_some() && !shown {
                shown = true;
                println!("facts after {:.1?}", start.elapsed());
            }
            thread::sleep(Duration::from_millis(50));
        }
        println!("summary after {:.1?}", start.elapsed());
        let facts = app.technical.unwrap().unwrap();
        println!("{}\n{:#?}", facts.context(), app.technical_summary);
        assert_ne!(facts.earnings, "checking");
        assert!(app.technical_summary.unwrap().is_ok());
    }

    /// Prints when each part of the screen fills, one ticker after another:
    /// `cargo test --release live_load_times -- --ignored --nocapture`.
    /// ROMINALS_TEST_PREFETCH=1 fetches the shared data first, and
    /// ROMINALS_TEST_SWITCH_AFTER=15 loads the next ticker after 15 seconds.
    #[test]
    #[ignore = "needs the network, API keys and the local model"]
    fn live_load_times() {
        let tickers = std::env::var("ROMINALS_TEST_TICKERS").unwrap_or_else(|_| "AAPL,MSFT".into());
        let (tx, rx) = mpsc::channel();
        let mut app = App::default();
        let switch_after: Option<u64> = std::env::var("ROMINALS_TEST_SWITCH_AFTER")
            .ok()
            .and_then(|seconds| seconds.parse().ok());
        // As when Rominals has been open for a while.
        if std::env::var("ROMINALS_TEST_PREFETCH").is_ok() {
            prefetch_shared_data();
            thread::sleep(Duration::from_secs(12));
        }
        for ticker in tickers.split(',') {
            let start = Instant::now();
            let mut seen: Vec<&str> = Vec::new();
            fetch_and_store_quote(&mut app, ticker, &tx, true);
            println!("== {ticker}");
            loop {
                drain_analysis_events(&mut app, &rx);
                let panels = &app.finnhub_datasets[2..];
                let summary_over = matches!(
                    app.summary.status,
                    SummaryStatus::Ready | SummaryStatus::Failed(_)
                );
                let parts = [
                    ("chart", app.quote.is_some()),
                    (
                        "first data panel",
                        panels.iter().any(|slot| slot.content.is_some()),
                    ),
                    (
                        "every data panel",
                        panels.iter().all(|slot| slot.content.is_some()),
                    ),
                    ("5-day outlook", app.outlook.is_some()),
                    ("technical", app.technical.is_some()),
                    ("forecast", app.forecast.is_some()),
                    (
                        "first market mover",
                        app.finnhub_datasets[0].content.is_some(),
                    ),
                    ("technical summary", app.technical_summary.is_some()),
                    (
                        "AI starts writing",
                        app.mlx_sections.iter().any(|slot| slot.content.is_some()),
                    ),
                    ("AI summary done", summary_over),
                ];
                for (part, ready) in parts {
                    if ready && !seen.contains(&part) {
                        seen.push(part);
                        println!("{part:<20}{:>6.2}s", start.elapsed().as_secs_f64());
                    }
                }
                if (summary_over && app.technical_summary.is_some())
                    || start.elapsed() > Duration::from_secs(100)
                {
                    break;
                }
                // Moves on early, like someone looking through a list.
                if !tickers.ends_with(ticker)
                    && switch_after.is_some_and(|wait| start.elapsed().as_secs() >= wait)
                {
                    break;
                }
                thread::sleep(Duration::from_millis(5));
            }
            for slot in app.finnhub_datasets.iter().filter(|slot| slot.is_error) {
                println!(
                    "failed: {}: {:.80}",
                    slot.title,
                    slot.content.as_deref().unwrap_or("")
                );
            }
        }
        assert!(matches!(app.summary.status, SummaryStatus::Ready));
    }
}
