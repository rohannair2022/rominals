mod analysts_tab;
pub(crate) mod candles;
pub(crate) mod controls;
mod datasets;
pub(crate) mod indicators;
mod radar;
mod state;
mod technical;
mod theme;
mod view;
mod watchlist;

use crate::alerts;
use crate::analysts;
use crate::api::feeds::{self, FeedConfig};
use crate::api::finnhub::{FinnhubClient, FinnhubSnapshot, fetch_finnhub_snapshot};
use crate::api::fmp;
use crate::api::google_news;
use crate::api::mlx::{
    AnalysisUpdate, SummaryUpdate, analyze_company_workers, llm_backend_label,
    preload_worker_models, shutdown_mlx_server,
};
use crate::api::news;
use crate::api::news_store::NewsStore;
use crate::api::ninjas;
use crate::api::yahoo::{
    CandleRange, QuoteSnapshot, build_analysis_context, fetch_daily_history, fetch_quote_snapshot,
};
use crate::forecast::Forecast;
use crate::quant::{self, Outlook};
use crate::technical::{BENCHMARK, Earnings, Facts, Summary, analyze, summarize};
use crate::watch::notes::{self, ChartNote, NotesRequest};
use crate::watch::{self, WatchEvent};
use chrono::{Local, Utc};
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
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};
use view::draw_ui;

const YAHOO_STREAM_POLL_INTERVAL: Duration = Duration::from_secs(2);
/// How often the chart on screen is searched for new moves.
const NOTES_INTERVAL: Duration = Duration::from_secs(2 * 60);

/// The newest ticker load; news watchers for older ones stop.
static LATEST_REQUEST: AtomicU64 = AtomicU64::new(0);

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
    FinnhubStatus {
        request_id: u64,
        ticker: String,
        text: String,
    },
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

/// Collects Google News stories and has the model pick the ones that matter,
/// passing each on as it is picked. Returns the strongest, or the unjudged
/// ones if the model fails, and a watch for stories that come out later.
fn gather_market_movers(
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
    let result = google_news::screen(ticker, company, &candidates, |story| {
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
    request_id: u64,
    ticker: &str,
    tx: &Sender<AnalysisEvent>,
) {
    let mut wait = google_news::CHECK_INTERVAL;
    let mut last_check = Instant::now();
    loop {
        // Counted from the start of the last check, so slow ones don't add up.
        thread::sleep(wait.saturating_sub(last_check.elapsed()));
        if LATEST_REQUEST.load(Ordering::Relaxed) != request_id {
            return;
        }
        last_check = Instant::now();
        let result = watch.check(|story| {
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
fn watch_finnhub_news(request_id: u64, ticker: &str, tx: &Sender<AnalysisEvent>) {
    let Ok(client) = FinnhubClient::from_env() else {
        return;
    };
    let mut last_check = Instant::now();
    loop {
        thread::sleep(news::CHECK_INTERVAL.saturating_sub(last_check.elapsed()));
        if LATEST_REQUEST.load(Ordering::Relaxed) != request_id {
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
    app.finnhub_status = Some("Preparing Finnhub dataset fetch...".to_string());
    app.reset_finnhub_datasets();

    let request_id = app.analysis_request_id;
    LATEST_REQUEST.store(request_id, Ordering::Relaxed);
    let ticker_for_thread = ticker.to_string();
    let comparison_ticker = app.comparison_ticker.clone();
    let tx = analysis_tx.clone();

    thread::spawn(move || {
        let tx_for_finnhub = tx.clone();
        let ticker_for_finnhub = ticker_for_thread.clone();
        let tx_for_yahoo = tx.clone();
        let ticker_for_yahoo_event = ticker_for_thread.clone();
        let ticker_for_yahoo_fetch = ticker_for_thread.clone();
        let mut macro_context = String::new();
        let mut finnhub_micro_context = String::new();
        let mut company = None;
        let mut prospects = None;
        let mut price = None;
        let mut next_earnings = None;
        let topics_handle =
            google_news::enabled().then(|| thread::spawn(google_news::fetch_topic_stories));

        let yahoo_handle = thread::spawn(move || {
            fetch_quote_snapshot(&ticker_for_yahoo_fetch, yahoo_range)
                .map_err(|err| err.to_string())
        });

        let ticker_for_outlook = ticker_for_thread.clone();
        let tx_for_outlook = tx.clone();
        let outlook_handle = thread::spawn(move || {
            let benchmark = (ticker_for_outlook != BENCHMARK).then(|| {
                thread::spawn(|| fetch_daily_history(BENCHMARK).map_err(|err| err.to_string()))
            });
            let history = fetch_daily_history(&ticker_for_outlook).map_err(|err| err.to_string());
            let candles = history
                .as_ref()
                .map(|history| history.candles())
                .unwrap_or_default();
            let outlook = Outlook::new(&candles);
            if let Some(outlook) = outlook.clone() {
                let _ = tx_for_outlook.send(AnalysisEvent::OutlookReady {
                    request_id,
                    outlook,
                });
            }
            let benchmark = benchmark
                .and_then(|handle| handle.join().ok())
                .and_then(Result::ok);
            let technical = move |earnings| {
                analyze(
                    &ticker_for_outlook,
                    history.as_ref().map_err(String::clone)?,
                    benchmark.as_ref(),
                    earnings,
                )
            };
            let _ = tx_for_outlook.send(AnalysisEvent::TechnicalReady {
                request_id,
                result: Box::new(technical(Earnings::Checking)),
            });
            (outlook, quant::yearly_move(&candles), technical)
        });

        let _ = tx_for_finnhub.send(AnalysisEvent::FinnhubStatus {
            request_id,
            ticker: ticker_for_finnhub.clone(),
            text: "Fetching Finnhub datasets...".to_string(),
        });

        match fetch_finnhub_snapshot(&ticker_for_thread) {
            Ok(snapshot) => {
                prospects = snapshot.prospects.clone();
                next_earnings = snapshot.next_earnings;
                macro_context = snapshot.macro_context.clone();
                if !snapshot.micro_context.trim().is_empty() {
                    finnhub_micro_context = snapshot.micro_context.clone();
                }
                let _ = tx_for_finnhub.send(AnalysisEvent::FinnhubComplete {
                    request_id,
                    ticker: ticker_for_finnhub,
                    result: Ok(snapshot),
                });
                let tx = tx.clone();
                let ticker = ticker_for_thread.clone();
                thread::spawn(move || watch_finnhub_news(request_id, &ticker, &tx));
            }
            Err(err) => {
                let _ = tx_for_finnhub.send(AnalysisEvent::FinnhubComplete {
                    request_id,
                    ticker: ticker_for_finnhub,
                    result: Err(err.to_string()),
                });
            }
        }

        let mut micro_context = String::new();
        let yahoo_result = match yahoo_handle.join() {
            Ok(result) => result,
            Err(_) => Err("Yahoo fetch thread panicked.".to_string()),
        };

        match yahoo_result {
            Ok(snapshot) => {
                price = snapshot.meta.regular_market_price;
                micro_context = build_analysis_context(&snapshot.meta);
                company = snapshot
                    .meta
                    .long_name
                    .clone()
                    .or_else(|| snapshot.meta.short_name.clone());
                let _ = tx_for_yahoo.send(AnalysisEvent::YahooComplete {
                    request_id,
                    ticker: ticker_for_yahoo_event,
                    range: yahoo_range,
                    result: Ok(snapshot),
                });
            }
            Err(err) => {
                let _ = tx_for_yahoo.send(AnalysisEvent::YahooComplete {
                    request_id,
                    ticker: ticker_for_yahoo_event,
                    range: yahoo_range,
                    result: Err(err),
                });
            }
        }

        let (outlook, yearly_move) = match outlook_handle.join() {
            Ok((outlook, yearly_move, technical)) => {
                let result = technical(Earnings::from(next_earnings));
                let facts = result.as_ref().ok().cloned();
                let _ = tx.send(AnalysisEvent::TechnicalReady {
                    request_id,
                    result: Box::new(result),
                });
                if let Some(facts) = facts {
                    let tx = tx.clone();
                    thread::spawn(move || {
                        // Another ticker may have been loaded in the meantime.
                        if LATEST_REQUEST.load(Ordering::Relaxed) == request_id {
                            let result = summarize(&facts);
                            let _ = tx.send(AnalysisEvent::TechnicalSummary { request_id, result });
                        }
                    });
                }
                (outlook, yearly_move)
            }
            Err(_) => {
                let _ = tx.send(AnalysisEvent::TechnicalReady {
                    request_id,
                    result: Box::new(Err("The analysis stopped unexpectedly".to_string())),
                });
                (None, None)
            }
        };
        if let Some(outlook) = outlook {
            micro_context = format!("{micro_context}\n\n{}", outlook.context());
        }
        if let (Some(prospects), Some(price)) = (prospects, price)
            && let Some(forecast) = Forecast::new(&prospects, price, yearly_move)
        {
            micro_context = format!("{micro_context}\n\n{}", forecast.context());
            let _ = tx.send(AnalysisEvent::ForecastReady {
                request_id,
                forecast,
            });
        }

        if !finnhub_micro_context.trim().is_empty() {
            if !micro_context.trim().is_empty() {
                micro_context.push_str("\n\n");
            }
            micro_context.push_str(&finnhub_micro_context);
        }

        if let Some(topics) = topics_handle {
            let topics = topics
                .join()
                .unwrap_or_else(|_| Err("Google News fetch panicked.".to_string()));
            let (movers, watch) = gather_market_movers(
                &ticker_for_thread,
                company.as_deref(),
                topics,
                |stories| {
                    let _ = tx.send(AnalysisEvent::HeadlinesFound {
                        request_id,
                        ticker: ticker_for_thread.clone(),
                        stories,
                    });
                },
                |story| {
                    let _ = tx.send(AnalysisEvent::MoverFound {
                        request_id,
                        ticker: ticker_for_thread.clone(),
                        story: story.clone(),
                        live: false,
                    });
                },
                |result| {
                    let _ = tx.send(AnalysisEvent::MoversComplete {
                        request_id,
                        ticker: ticker_for_thread.clone(),
                        result,
                    });
                },
            );
            // On its own thread, so checks don't wait for the analysis.
            let watch_tx = tx.clone();
            let ticker = ticker_for_thread.clone();
            thread::spawn(move || watch_market_movers(watch, request_id, &ticker, &watch_tx));
            // Ahead of the Finnhub data, which is long and cut off.
            for (context, about_company) in
                [(&mut macro_context, false), (&mut micro_context, true)]
            {
                if let Some(block) = google_news::context_block(&movers, about_company) {
                    *context = format!("{block}\n\n{context}").trim_end().to_string();
                }
            }
        }

        let macro_prompt_context = if macro_context.trim().is_empty() {
            None
        } else {
            Some(macro_context)
        };
        let micro_prompt_context = if micro_context.trim().is_empty() {
            None
        } else {
            Some(micro_context)
        };

        let result = analyze_company_workers(
            &ticker_for_thread,
            comparison_ticker.as_deref(),
            macro_prompt_context.as_deref(),
            micro_prompt_context.as_deref(),
            |update| {
                let _ = tx.send(AnalysisEvent::Analysis {
                    request_id,
                    ticker: ticker_for_thread.clone(),
                    update,
                });
            },
        )
        .map_err(|err| err.to_string());
        let _ = tx.send(AnalysisEvent::Complete {
            request_id,
            ticker: ticker_for_thread.clone(),
            result,
        });
    });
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
        let result = fetch_quote_snapshot(&ticker, range).map_err(|err| err.to_string());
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
        AnalysisEvent::FinnhubStatus {
            request_id,
            ticker,
            text,
        } => {
            if request_id != app.analysis_request_id
                || app.active_ticker.as_deref() != Some(ticker.as_str())
            {
                return;
            }

            app.finnhub_status = Some(text);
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
                    app.apply_finnhub_snapshot(snapshot);
                }
                Err(err) => {
                    app.finnhub_status = Some(format!("Finnhub unavailable: {err}"));
                    app.reset_finnhub_datasets();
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
                    if let Some(price) = snapshot.meta.regular_market_price {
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
                    if let Some(price) = snapshot.meta.regular_market_price {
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

pub(crate) fn run_tui(initial_ticker: Option<String>) -> Result<(), Box<dyn Error>> {
    let _mlx_shutdown_guard = MlxShutdownGuard;
    let mut stdout = io::stdout();

    terminal::enable_raw_mode()?;
    execute!(stdout, terminal::EnterAlternateScreen, cursor::Hide)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let run_result = (|| -> Result<(), Box<dyn Error>> {
        let (analysis_tx, analysis_rx) = mpsc::channel::<AnalysisEvent>();
        let mut app = App::default();
        let mut last_stream_poll = Instant::now();
        app.watchlist = watch::load_list();
        app.fmp_calls_left = fmp::calls_left();
        app.ninjas_calls_left = ninjas::calls_left();
        let mut radar_asked: Option<Instant> = None;
        let wake_watchlist = start_watchlist(&analysis_tx);
        let ask_for_notes = start_chart_notes(&analysis_tx);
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

        if let Some(ticker) = initial_ticker {
            fetch_and_store_quote(&mut app, &ticker, &analysis_tx, true);
            last_stream_poll = Instant::now();
        } else {
            // The one panel with something to show before a ticker is loaded.
            app.open_market_news();
            queue_model_preload(&analysis_tx);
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
            terminal.draw(|frame| draw_ui(frame, &app))?;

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
}
