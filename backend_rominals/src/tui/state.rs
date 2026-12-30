use super::candles;
use super::health::Health;
use super::indicators::{self, EntrySetup, Overlay};
use super::palette::Popup;
use super::theme::Theme;
use super::valuation_tab::Valued;
use crate::analysts::{Rating, Update};
use crate::api::finnhub::{FinnhubDatasetSnapshot, finnhub_dataset_titles};
use crate::api::google_news::{Story, key_words, same_story};
use crate::api::mlx::worker_section_titles;
use crate::api::news::{MARKET_NEWS_TITLE, NewsItem};
use crate::api::news_store::clean_url;
use crate::api::ninjas::Panels;
use crate::api::yahoo::{Candle, CandleRange, Meta};
use crate::export::{self, Table};
use crate::exposure::WhatIf;
use crate::forecast::Forecast;
use crate::holdings::{Change, Report};
use crate::quant::Outlook;
use crate::screener::{Detail, Filter, Matches, Row, Scope, Screen, Stock};
use crate::technical::{Facts, Summary};
use crate::watch::notes::ChartNote;
use crate::watch::{MAX_TICKERS, StockMove, WatchEvent, WatchQuote};
use chrono::Utc;
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::time::Duration;

/// Most stories a news panel keeps, newest first.
pub(crate) const MAX_NEWS_ROWS: usize = 400;
/// The first entry in the data menu. It comes from Google News; the rest are
/// Finnhub datasets.
pub(crate) const MARKET_MOVERS_TITLE: &str = "Market Movers";

pub(crate) struct MlxSectionState {
    pub(crate) title: String,
    pub(crate) content: Option<String>,
}

pub(crate) struct FinnhubDatasetState {
    pub(crate) title: String,
    pub(crate) content: Option<String>,
    pub(crate) scroll: u16,
    pub(crate) is_error: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct YahooLivePoint {
    pub(crate) timestamp_ms: i64,
    pub(crate) price: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MainTab {
    Market,
    Watchlist,
    Technical,
    Analysts,
    Radar,
    Portfolio,
    Journal,
    Evidence,
    Valuation,
    Screener,
    Summary,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SummaryStatus {
    /// No ticker has been analyzed yet.
    Idle,
    /// The macro and micro workers are still running.
    Waiting,
    /// The named worker finished first and is condensing both outputs.
    Condensing {
        worker_title: String,
    },
    Ready,
    Failed(String),
}

pub(crate) struct SummaryState {
    pub(crate) status: SummaryStatus,
    pub(crate) content: String,
    pub(crate) scroll: u16,
}

pub(crate) struct App {
    pub(crate) active_tab: MainTab,
    /// New stories the user has not opened yet.
    pub(crate) new_movers: usize,
    /// State of the live news checks, for the Market Movers title bar.
    pub(crate) movers_live: Option<String>,
    /// The same for the two Finnhub news panels.
    pub(crate) news_live: Option<String>,
    /// The same for the RSS feeds in Market News.
    pub(crate) feeds_live: Option<String>,
    /// State of the background alerts, or their problem. None when off.
    pub(crate) alerts: Option<Result<String, String>>,
    /// RSS stories, kept apart so that loading a ticker doesn't lose them.
    pub(crate) feed_rows: Vec<Value>,
    /// Furthest the visible panel can scroll, set each time it is drawn.
    pub(crate) scroll_max: Cell<u16>,
    pub(crate) summary: SummaryState,
    pub(crate) input: String,
    pub(crate) input_cursor_visible: bool,
    pub(crate) active_ticker: Option<String>,
    pub(crate) quote: Option<Meta>,
    pub(crate) yahoo_candles: Vec<Candle>,
    pub(crate) yahoo_live_prices: Vec<YahooLivePoint>,
    pub(crate) yahoo_range: CandleRange,
    /// Indicator lines on the price chart.
    pub(crate) overlay: Overlay,
    /// Statistics on the stock's daily prices.
    pub(crate) outlook: Option<Outlook>,
    /// The 12-month price forecast, for the AI summary tab.
    pub(crate) forecast: Option<Forecast>,
    /// Trend, levels and swing setup, or why there are none. `None` while
    /// they are being worked out.
    pub(crate) technical: Option<Result<Facts, String>>,
    /// The model's words on them, or its error.
    pub(crate) technical_summary: Option<Result<Summary, String>>,
    pub(crate) technical_scroll: u16,
    /// Wall Street ratings of the last six months, flagged buys first.
    pub(crate) analysts: Vec<Rating>,
    /// When they were last asked for, or the problem.
    pub(crate) analysts_status: Option<Result<String, String>>,
    pub(crate) analyst_selected: usize,
    /// Shown in the menu bar while it lasts.
    pub(crate) entry_setup: Option<EntrySetup>,
    /// The last setup the bell rang for.
    pub(crate) rung_setup: Option<(String, i64)>,
    pub(crate) analysis_loading: bool,
    pub(crate) analysis_request_id: u64,
    pub(crate) mlx_sections: Vec<MlxSectionState>,
    pub(crate) finnhub_status: Option<String>,
    /// FMP calls left today; `None` without a key.
    pub(crate) fmp_calls_left: Option<u32>,
    pub(crate) ninjas_calls_left: Option<u32>,
    /// The Radar tab's panels, once loaded.
    pub(crate) radar: Option<Panels>,
    pub(crate) finnhub_datasets: Vec<FinnhubDatasetState>,
    pub(crate) active_finnhub_dataset_index: usize,
    pub(crate) comparison_ticker: Option<String>,
    /// Tickers the user follows, in the order they were added.
    pub(crate) watchlist: Vec<String>,
    /// Set by the keys; the main loop then saves the list.
    pub(crate) watchlist_changed: bool,
    pub(crate) watch_selected: usize,
    pub(crate) watch_quotes: HashMap<String, Result<WatchQuote, String>>,
    /// Each stock's newest massive move.
    pub(crate) watch_moves: HashMap<String, StockMove>,
    /// Stocks with a move the user has not looked at yet.
    pub(crate) unseen_moves: Vec<String>,
    /// News behind the moves on the chart, for this ticker and range.
    pub(crate) chart_notes: Vec<ChartNote>,
    /// The quote refresh under way, so that slow ones don't pile up.
    pub(crate) quote_in_flight: Option<(String, CandleRange)>,
    /// The user's positions; `None` until the tab is first opened.
    pub(crate) portfolio: Option<Result<Report, String>>,
    pub(crate) trade_selected: usize,
    pub(crate) journal_scroll: u16,
    pub(crate) evidence_scroll: u16,
    pub(crate) valuation_scroll: u16,
    /// The figures of the watchlist or the market; `None` until they are
    /// worked out.
    pub(crate) screen: Option<Screen>,
    pub(crate) screen_scope: Scope,
    /// Yahoo's figures for rows of the market that have been on screen.
    pub(crate) screen_details: HashMap<String, Detail>,
    /// The rows on screen that still need them, set each time it is drawn.
    pub(crate) screen_lacking: RefCell<Vec<Row>>,
    pub(crate) screen_filter: Filter,
    pub(crate) screen_selected: usize,
    /// The last stock valued, or why it wasn't.
    pub(crate) valuation: Option<(String, Result<Valued, String>)>,
    /// The stock whose accounts are being read.
    pub(crate) valuation_asked: Option<String>,
    /// Delete was pressed once on this trade.
    pub(crate) trade_to_remove: Option<i64>,
    /// Set by the keys; the main loop passes them to the book.
    pub(crate) book_changes: Vec<Change>,
    pub(crate) theme: Theme,
    /// Settings that are misspelled or can't be used.
    pub(crate) setting_problems: Vec<String>,
    /// The last trade that was only tried.
    pub(crate) what_if: Option<WhatIf>,
    pub(crate) health: Health,
    /// Good news for the status line, until the next key.
    pub(crate) notice: Option<String>,
    /// Stocks looked at, oldest first, and the one on screen among them.
    pub(crate) trail: Vec<String>,
    pub(crate) trail_at: usize,
    /// The palette or the help, over everything else.
    pub(crate) popup: Popup,
    pub(crate) error: Option<String>,
}

impl Default for App {
    fn default() -> Self {
        let comparison_ticker = std::env::var("ROMINALS_COMP_TICKER")
            .ok()
            .and_then(|ticker| {
                let normalized = ticker.trim().to_uppercase();
                if normalized.is_empty() {
                    None
                } else {
                    Some(normalized)
                }
            });

        Self {
            active_tab: MainTab::Market,
            summary: SummaryState {
                status: SummaryStatus::Idle,
                content: String::new(),
                scroll: 0,
            },
            input: String::new(),
            input_cursor_visible: true,
            active_ticker: None,
            quote: None,
            yahoo_candles: Vec::new(),
            yahoo_live_prices: Vec::new(),
            new_movers: 0,
            movers_live: None,
            news_live: None,
            feeds_live: None,
            alerts: None,
            feed_rows: Vec::new(),
            scroll_max: Cell::new(u16::MAX),
            yahoo_range: CandleRange::default(),
            overlay: Overlay::default(),
            outlook: None,
            forecast: None,
            technical: None,
            technical_summary: None,
            technical_scroll: 0,
            analysts: Vec::new(),
            analysts_status: None,
            analyst_selected: 0,
            entry_setup: None,
            rung_setup: None,
            analysis_loading: false,
            analysis_request_id: 0,
            mlx_sections: worker_section_titles()
                .into_iter()
                .map(|title| MlxSectionState {
                    title,
                    content: None,
                })
                .collect(),
            finnhub_status: None,
            fmp_calls_left: None,
            ninjas_calls_left: None,
            radar: None,
            finnhub_datasets: std::iter::once(MARKET_MOVERS_TITLE.to_string())
                .chain(finnhub_dataset_titles())
                .map(|title| FinnhubDatasetState {
                    title,
                    content: None,
                    scroll: 0,
                    is_error: false,
                })
                .collect(),
            active_finnhub_dataset_index: 0,
            comparison_ticker,
            watchlist: Vec::new(),
            watchlist_changed: false,
            watch_selected: 0,
            watch_quotes: HashMap::new(),
            watch_moves: HashMap::new(),
            unseen_moves: Vec::new(),
            chart_notes: Vec::new(),
            quote_in_flight: None,
            portfolio: None,
            trade_selected: 0,
            journal_scroll: 0,
            evidence_scroll: 0,
            valuation_scroll: 0,
            screen: None,
            screen_scope: Scope::default(),
            screen_details: HashMap::new(),
            screen_lacking: RefCell::new(Vec::new()),
            screen_filter: Filter::default(),
            screen_selected: 0,
            valuation: None,
            valuation_asked: None,
            trade_to_remove: None,
            book_changes: Vec::new(),
            theme: Theme::Dark,
            setting_problems: Vec::new(),
            what_if: None,
            health: Health::default(),
            notice: None,
            trail: Vec::new(),
            trail_at: 0,
            popup: Popup::None,
            error: None,
        }
    }
}

impl App {
    /// As much as the widest live part of the chart can show.
    const LIVE_WINDOW_MS: i64 = 10 * 60_000;
    /// Older intraday prices mean the market is closed.
    const MAX_AGE_SECONDS: i64 = 10 * 60;

    pub(crate) fn set_yahoo_range(&mut self, range: CandleRange) -> bool {
        if self.yahoo_range == range {
            return false;
        }
        self.yahoo_range = range;
        // The old candles and change belong to the old range.
        self.quote = None;
        self.yahoo_candles.clear();
        self.chart_notes.clear();
        true
    }

    /// Adds a ticker to the watchlist and selects it.
    pub(crate) fn watch(&mut self, ticker: &str) {
        if let Some(index) = self.watchlist.iter().position(|known| known == ticker) {
            self.watch_selected = index;
            return;
        }
        if self.watchlist.len() >= MAX_TICKERS {
            self.error = Some(format!("The watchlist is full ({MAX_TICKERS} stocks)."));
            return;
        }
        self.watchlist.push(ticker.to_string());
        self.watch_selected = self.watchlist.len() - 1;
        self.watchlist_changed = true;
    }

    pub(crate) fn unwatch_selected(&mut self) {
        if self.watch_selected >= self.watchlist.len() {
            return;
        }
        let ticker = self.watchlist.remove(self.watch_selected);
        self.watch_quotes.remove(&ticker);
        self.watch_moves.remove(&ticker);
        self.unseen_moves.retain(|unseen| *unseen != ticker);
        self.watch_selected = self
            .watch_selected
            .min(self.watchlist.len().saturating_sub(1));
        self.watchlist_changed = true;
    }

    /// Opens the watchlist, or goes back to the overview.
    pub(crate) fn toggle_watchlist(&mut self) {
        if self.active_tab == MainTab::Watchlist {
            self.active_tab = MainTab::Market;
            return;
        }
        self.active_tab = MainTab::Watchlist;
        // Go to the newest move, if one brought the user here.
        if let Some(index) = self
            .unseen_moves
            .last()
            .and_then(|ticker| self.watchlist.iter().position(|known| known == ticker))
        {
            self.watch_selected = index;
        }
        self.unseen_moves.clear();
    }

    /// The stock's massive move, unless it is from an earlier trading day.
    pub(crate) fn move_today(&self, ticker: &str) -> Option<&StockMove> {
        let Some(Ok(quote)) = self.watch_quotes.get(ticker) else {
            return None;
        };
        self.watch_moves
            .get(ticker)
            .filter(|stock_move| stock_move.day == quote.day)
    }

    /// Returns true when the bell should ring for a new move.
    pub(crate) fn apply_watch_event(&mut self, event: WatchEvent) -> bool {
        let ticker = match &event {
            WatchEvent::Quote { ticker, .. } => ticker,
            WatchEvent::Move { stock_move, .. } => &stock_move.ticker,
        };
        // It may have been removed while its quote was on the way.
        if !self.watchlist.contains(ticker) {
            return false;
        }
        match event {
            WatchEvent::Quote { ticker, result } => {
                self.watch_quotes.insert(ticker, result);
                false
            }
            WatchEvent::Move { stock_move, fresh } => {
                let ticker = stock_move.ticker.clone();
                // The search for an older move can end after a newer one began.
                if self
                    .watch_moves
                    .get(&ticker)
                    .is_none_or(|known| known.id <= stock_move.id)
                {
                    self.watch_moves.insert(ticker.clone(), *stock_move);
                }
                if fresh && self.active_tab != MainTab::Watchlist {
                    self.unseen_moves.retain(|unseen| *unseen != ticker);
                    self.unseen_moves.push(ticker);
                }
                fresh
            }
        }
    }

    /// Whether the day chart is on screen and its prices are still moving.
    pub(crate) fn is_live(&self, now: i64) -> bool {
        self.yahoo_range == CandleRange::Day
            && self
                .yahoo_candles
                .last()
                .is_some_and(|candle| now - candle.timestamp <= Self::MAX_AGE_SECONDS)
    }

    /// Looks for an entry setup in the loaded candles. Returns true when
    /// the bell should ring for a new one.
    pub(crate) fn update_entry_setup(&mut self, now: i64) -> bool {
        const QUIET_SECONDS: i64 = 10 * 60;
        let fresh = self
            .quote
            .as_ref()
            .is_none_or(|meta| meta.stale_seconds.is_none());
        let current = fresh && (self.yahoo_range != CandleRange::Day || self.is_live(now));
        self.entry_setup = candles::finished(&self.yahoo_candles, self.yahoo_range)
            .filter(|_| current)
            .and_then(|finished| indicators::entry_setup(&finished));
        let (Some(setup), Some(ticker)) = (self.entry_setup, &self.active_ticker) else {
            return false;
        };
        // Choppy prices can bring one after another; one beep covers them.
        let rung = self.rung_setup.as_ref().is_some_and(|(last, time)| {
            last == ticker && (setup.timestamp - time).abs() < QUIET_SECONDS
        });
        if rung {
            return false;
        }
        self.rung_setup = Some((ticker.clone(), setup.timestamp));
        true
    }

    pub(crate) fn yahoo_range_index(&self) -> usize {
        self.yahoo_range.index()
    }

    pub(crate) fn push_yahoo_live_price(&mut self, timestamp_ms: i64, price: f64) {
        if !price.is_finite() {
            return;
        }

        self.yahoo_live_prices.push(YahooLivePoint {
            timestamp_ms,
            price,
        });
        self.prune_yahoo_live_prices(timestamp_ms);
    }

    pub(crate) fn prune_yahoo_live_prices(&mut self, now_ms: i64) {
        let cutoff = now_ms.saturating_sub(Self::LIVE_WINDOW_MS);
        self.yahoo_live_prices
            .retain(|point| point.timestamp_ms >= cutoff);
    }

    /// Remembers a stock for the way back. Going somewhere new from the middle
    /// of the trail drops what was ahead, as in a browser.
    pub(crate) fn visit(&mut self, ticker: &str) {
        const LONGEST: usize = 50;
        if self.trail.get(self.trail_at).is_some_and(|t| t == ticker) {
            return;
        }
        self.trail.truncate(self.trail_at + 1);
        self.trail.push(ticker.to_string());
        if self.trail.len() > LONGEST {
            self.trail.remove(0);
        }
        self.trail_at = self.trail.len() - 1;
    }

    /// The stock one step along the trail, if there is one that way.
    pub(crate) fn step_trail(&mut self, forward: bool) -> Option<String> {
        let to = if forward {
            self.trail_at + 1
        } else {
            self.trail_at.checked_sub(1)?
        };
        let ticker = self.trail.get(to)?.clone();
        self.trail_at = to;
        Some(ticker)
    }

    pub(crate) fn trades(&self) -> &[crate::portfolio::Trade] {
        match &self.portfolio {
            Some(Ok(report)) => &report.trades,
            _ => &[],
        }
    }

    /// A refused change is reported without losing the positions on screen.
    pub(crate) fn set_portfolio(&mut self, result: Result<Report, String>) {
        match result {
            Err(problem) if matches!(self.portfolio, Some(Ok(_))) => self.error = Some(problem),
            Ok(mut report) => {
                if report.what_if.is_some() || report.trades.as_slice() != self.trades() {
                    self.what_if = report.what_if.take();
                }
                self.portfolio = Some(Ok(report));
            }
            result => self.portfolio = Some(result),
        }
        self.trade_to_remove = None;
        self.trade_selected = self
            .trade_selected
            .min(self.trades().len().saturating_sub(1));
    }

    /// Removes the chosen trade when pressed a second time.
    pub(crate) fn remove_trade(&mut self) {
        let Some(id) = self.trades().get(self.trade_selected).map(|trade| trade.id) else {
            return;
        };
        if self.trade_to_remove == Some(id) {
            self.trade_to_remove = None;
            self.book_changes.push(Change::Remove(id));
        } else {
            self.trade_to_remove = Some(id);
        }
    }

    /// What `EXPORT` saves: the tables behind the open tab.
    pub(crate) fn tables(&self) -> Vec<Table> {
        let day = |at: i64| {
            let time = chrono::DateTime::from_timestamp(at, 0);
            json!(time.map(|time| time.to_rfc3339()))
        };
        if self.active_tab == MainTab::Screener {
            let Some(screen) = &self.screen else {
                return Vec::new();
            };
            // With what the rows on screen got from Yahoo.
            let found = self.screen_filter.apply(&screen.stocks).passed;
            let found: Vec<Stock> = found.iter().map(|stock| self.detailed(stock)).collect();
            let passed = found.iter().collect();
            let unknown = Vec::new();
            return vec![Matches { passed, unknown }.table()];
        }
        if matches!(self.active_tab, MainTab::Portfolio | MainTab::Journal) {
            let Some(Ok(report)) = &self.portfolio else {
                return Vec::new();
            };
            let positions = report.rows.iter().map(|row| {
                let price = row.price.as_ref().map(|price| price.now);
                let held = &row.position;
                vec![
                    json!(held.ticker),
                    json!(held.currency),
                    json!(held.shares),
                    json!(held.average_cost()),
                    json!(price),
                    json!(price.map(|price| price * held.shares)),
                    json!(price.map(|price| held.gain(price))),
                    json!(held.realised),
                ]
            });
            let trades = report.trades.iter().map(|trade| {
                vec![
                    json!(trade.day.to_string()),
                    json!(trade.ticker),
                    json!(trade.shares),
                    json!(trade.price),
                    json!(trade.fee),
                    json!(trade.currency),
                ]
            });
            let theses = report.theses.iter().map(|thesis| {
                let outcome = thesis.outcome.as_ref();
                vec![
                    json!(thesis.draft.ticker),
                    day(thesis.written_at),
                    json!(thesis.price),
                    json!(thesis.draft.thesis),
                    json!(thesis.draft.catalyst),
                    json!(thesis.draft.catalyst_day.map(|day| day.to_string())),
                    json!(thesis.draft.wrong_if),
                    json!(outcome.map(|outcome| &outcome.text)),
                    outcome.map_or(Value::Null, |outcome| day(outcome.at)),
                    json!(outcome.and_then(|outcome| outcome.price)),
                ]
            });
            return vec![
                Table {
                    name: "positions".to_string(),
                    columns: vec![
                        "ticker",
                        "currency",
                        "shares",
                        "average_cost",
                        "price",
                        "value",
                        "unrealised_gain",
                        "realised_gain",
                    ],
                    rows: positions.collect(),
                },
                Table {
                    name: "trades".to_string(),
                    columns: vec!["day", "ticker", "shares", "price", "fee", "currency"],
                    rows: trades.collect(),
                },
                Table {
                    name: "theses".to_string(),
                    columns: vec![
                        "ticker",
                        "written_at",
                        "price",
                        "thesis",
                        "catalyst",
                        "catalyst_day",
                        "wrong_if",
                        "outcome",
                        "closed_at",
                        "closed_price",
                    ],
                    rows: theses.collect(),
                },
            ];
        }
        let Some(ticker) = self.active_ticker.as_deref() else {
            return Vec::new();
        };
        if self.yahoo_candles.is_empty() {
            return Vec::new();
        }
        let candles = self.yahoo_candles.iter().map(|candle| {
            vec![
                day(candle.timestamp),
                json!(candle.open),
                json!(candle.high),
                json!(candle.low),
                json!(candle.close),
            ]
        });
        vec![Table {
            name: format!("{ticker}-prices-{}", self.yahoo_range.tab_label()),
            columns: vec!["time_utc", "open", "high", "low", "close"],
            rows: candles.collect(),
        }]
    }

    pub(crate) fn export(&mut self) {
        let tables = self.tables();
        if tables.is_empty() {
            self.error = Some("There is nothing to export on this tab yet".to_string());
            return;
        }
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
        match export::save(&tables, &stamp) {
            Ok(folder) => {
                self.error = None;
                self.notice = Some(format!("Saved as CSV and JSON in {}", folder.display()));
            }
            Err(err) => self.error = Some(format!("The export failed: {err}")),
        }
    }

    /// Opens a tab, or goes back to the overview from it.
    pub(crate) fn toggle(&mut self, tab: MainTab) {
        match tab {
            MainTab::Watchlist => self.toggle_watchlist(),
            // From any other tab this key has always led to the overview.
            MainTab::Summary => self.toggle_tab(),
            _ if self.active_tab == tab => self.active_tab = MainTab::Market,
            _ => self.active_tab = tab,
        }
    }

    pub(crate) fn toggle_tab(&mut self) {
        self.active_tab = match self.active_tab {
            MainTab::Market => MainTab::Summary,
            _ => MainTab::Market,
        };
    }

    /// Keeps the same rating selected when new ones come in above it.
    pub(crate) fn set_analysts(&mut self, update: Update) {
        let selected = self.analysts.get(self.analyst_selected);
        self.analyst_selected = selected
            .filter(|_| self.analyst_selected > 0)
            .and_then(|old| {
                update
                    .ratings
                    .iter()
                    .position(|new| (&new.symbol, &new.url) == (&old.symbol, &old.url))
            })
            .unwrap_or(0);
        self.analysts = update.ratings;
        self.analysts_status = Some(update.status);
    }

    pub(crate) fn reset_technical(&mut self) {
        self.technical = None;
        self.technical_summary = None;
        self.technical_scroll = 0;
    }

    pub(crate) fn reset_summary(&mut self) {
        self.summary = SummaryState {
            status: SummaryStatus::Waiting,
            content: String::new(),
            scroll: 0,
        };
    }

    /// Uses a filter line, on the stocks it names or else the same ones.
    pub(crate) fn set_screen(&mut self, filter: Filter) {
        let scope = filter.scope.unwrap_or(self.screen_scope);
        self.screen_filter = match scope {
            Scope::Market => filter.sorted_for_market(),
            Scope::Watchlist => filter,
        };
        self.screen_selected = 0;
        if scope != self.screen_scope {
            self.screen_scope = scope;
            self.screen = None;
        }
    }

    /// A stock of the screen with Yahoo's figures where its own are missing.
    /// Filters don't use these: what matches can't depend on what was looked at.
    pub(crate) fn detailed(&self, stock: &Stock) -> Stock {
        let mut stock = stock.clone();
        if let Some(Detail {
            date,
            stock: Some(found),
            ..
        }) = self.screen_details.get(&stock.ticker)
            && *date == stock.date
        {
            stock.fill_from(found);
        }
        stock
    }

    /// Whether Yahoo should still be asked about a row.
    pub(crate) fn wants_detail(&self, stock: &Stock) -> bool {
        const TRY_AGAIN: Duration = Duration::from_secs(60);
        self.screen_details.get(&stock.ticker).is_none_or(|detail| {
            detail.date != stock.date
                || (detail.stock.is_none() && detail.at.elapsed() >= TRY_AGAIN)
        })
    }

    /// The same filter on the other stocks.
    pub(crate) fn switch_screen(&mut self) {
        let mut filter = self.screen_filter.clone();
        filter.scope = Some(match self.screen_scope {
            Scope::Watchlist => Scope::Market,
            Scope::Market => Scope::Watchlist,
        });
        self.set_screen(filter);
    }

    /// The stocks that match the filter, in the order shown.
    pub(crate) fn screened(&self) -> Vec<String> {
        let Some(screen) = &self.screen else {
            return Vec::new();
        };
        let found = self.screen_filter.apply(&screen.stocks);
        let passed = found.passed.iter();
        passed.map(|stock| stock.ticker.clone()).collect()
    }

    /// Scroll position of whichever panel the visible tab scrolls.
    pub(crate) fn active_scroll_mut(&mut self) -> Option<&mut u16> {
        match self.active_tab {
            MainTab::Summary => Some(&mut self.summary.scroll),
            MainTab::Technical => Some(&mut self.technical_scroll),
            MainTab::Journal => Some(&mut self.journal_scroll),
            MainTab::Evidence => Some(&mut self.evidence_scroll),
            MainTab::Valuation => Some(&mut self.valuation_scroll),
            MainTab::Watchlist
            | MainTab::Analysts
            | MainTab::Radar
            | MainTab::Portfolio
            | MainTab::Screener => None,
            MainTab::Market => self
                .active_finnhub_dataset_mut()
                .map(|dataset| &mut dataset.scroll),
        }
    }

    /// Moves the visible panel by `rows`, starting from what is on screen: a
    /// stored position past the end would swallow the first presses back up.
    pub(crate) fn scroll_by(&mut self, rows: i16) {
        if self.active_tab == MainTab::Watchlist {
            self.watch_selected = self
                .watch_selected
                .saturating_add_signed(rows.into())
                .min(self.watchlist.len().saturating_sub(1));
            return;
        }
        if self.active_tab == MainTab::Screener {
            self.screen_selected = self
                .screen_selected
                .saturating_add_signed(rows.into())
                .min(self.screened().len().saturating_sub(1));
            return;
        }
        if self.active_tab == MainTab::Analysts {
            self.analyst_selected = self
                .analyst_selected
                .saturating_add_signed(rows.into())
                .min(self.analysts.len().saturating_sub(1));
            return;
        }
        if self.active_tab == MainTab::Portfolio {
            self.trade_to_remove = None;
            self.trade_selected = self
                .trade_selected
                .saturating_add_signed(rows.into())
                .min(self.trades().len().saturating_sub(1));
            return;
        }
        let max = self.scroll_max.get();
        if let Some(scroll) = self.active_scroll_mut() {
            *scroll = (*scroll).min(max).saturating_add_signed(rows).min(max);
        }
    }

    pub(crate) fn reset_mlx_sections(&mut self) {
        for section in &mut self.mlx_sections {
            section.content = None;
        }
    }

    pub(crate) fn reset_finnhub_datasets(&mut self) {
        self.active_finnhub_dataset_index = 0;
        self.new_movers = 0;
        self.movers_live = None;
        self.news_live = None;
        for dataset in &mut self.finnhub_datasets {
            dataset.content = None;
            dataset.scroll = 0;
            dataset.is_error = false;
        }
        self.add_news(MARKET_NEWS_TITLE, self.feed_rows.clone(), false);
    }

    pub(crate) fn set_market_movers(&mut self, result: Result<String, String>) {
        let slot = &mut self.finnhub_datasets[0];
        slot.is_error = result.is_err();
        slot.content = Some(result.unwrap_or_else(|err| err));
    }

    /// Adds one story, unless it is already there; the panel sorts by time.
    /// `live` ones are marked as new, until the user has opened them and
    /// another arrives.
    pub(crate) fn add_market_mover(&mut self, story: &Story, live: bool) {
        const MAX_STORIES: usize = 60;
        let slot = &mut self.finnhub_datasets[0];
        let mut older: Vec<Value> = slot
            .content
            .as_deref()
            .filter(|_| !slot.is_error)
            .and_then(|content| serde_json::from_str(content).ok())
            .unwrap_or_default();
        if older
            .iter()
            .any(|row| row["headline"] == story.headline.as_str())
        {
            return;
        }
        if live && self.new_movers == 0 {
            for row in &mut older {
                row["new"] = false.into();
            }
        }
        let mut row = json!(story);
        row["new"] = live.into();
        let mut rows = vec![row];
        rows.append(&mut older);
        rows.truncate(MAX_STORIES);
        slot.content = Some(Value::Array(rows).to_string());
        slot.is_error = false;
        self.new_movers += usize::from(live);
    }

    /// Adds the stories a news panel does not have yet. `live` ones came out
    /// after the ticker was loaded and get a NEW mark for a few minutes.
    pub(crate) fn add_news(&mut self, title: &str, latest: Vec<Value>, live: bool) {
        let Some(slot) = self
            .finnhub_datasets
            .iter_mut()
            .find(|slot| slot.title == title)
        else {
            return;
        };
        let loaded: Option<Vec<Value>> = slot
            .content
            .as_deref()
            .filter(|_| !slot.is_error)
            .and_then(|content| serde_json::from_str(content).ok());
        // After a failed first load everything is unseen, so nothing is marked.
        let mark = live && loaded.is_some();
        let mut rows = loaded.unwrap_or_default();
        // Finnhub stories have ids, and feed stories have negative ones. Within
        // a source those decide; across sources the link or headline does.
        let key = |row: &Value| {
            (
                row["id"].as_i64().unwrap_or(0),
                clean_url(row["url"].as_str().unwrap_or_default()),
                key_words(row["headline"].as_str().unwrap_or_default()),
            )
        };
        let mut known: Vec<_> = rows.iter().map(key).collect();
        let before = rows.len();
        for mut row in latest {
            if !row["headline"].is_string() {
                continue;
            }
            let (id, url, words) = key(&row);
            let same_id = |other: i64| id != 0 && other == id;
            let same_url = |other: &str| !url.is_empty() && other == url;
            if known
                .iter()
                .any(|(other_id, other_url, _)| same_id(*other_id) || same_url(other_url))
                || known.iter().any(|(other_id, _, other_words)| {
                    id.signum() * other_id.signum() != 1 && same_story(other_words, &words)
                })
            {
                continue;
            }
            if mark {
                row["added"] = Utc::now().timestamp().into();
            }
            rows.push(row);
            known.push((id, url, words));
        }
        if rows.len() > before {
            if rows.len() > MAX_NEWS_ROWS {
                rows.sort_by_key(|row| std::cmp::Reverse(row["datetime"].as_i64().unwrap_or(0)));
                rows.truncate(MAX_NEWS_ROWS);
            }
            slot.content = Some(Value::Array(rows).to_string());
            slot.is_error = false;
        }
    }

    /// Adds RSS stories to the Market News panel. They don't belong to a
    /// ticker, so they are kept when another one is loaded.
    pub(crate) fn add_feed_news(&mut self, items: &[NewsItem], live: bool) {
        let now = Utc::now().timestamp();
        let rows: Vec<Value> = items
            .iter()
            .map(|item| {
                let mut row = json!({
                    "id": -item.id,
                    "datetime": item.time(),
                    "undated": item.datetime == 0,
                    "headline": item.headline,
                    "source": item.source,
                    "url": item.url,
                });
                if live {
                    row["added"] = now.into();
                }
                row
            })
            .collect();
        self.feed_rows.extend(rows.iter().cloned());
        self.feed_rows
            .sort_by_key(|row| std::cmp::Reverse(row["datetime"].as_i64().unwrap_or(0)));
        self.feed_rows.truncate(MAX_NEWS_ROWS);
        self.add_news(MARKET_NEWS_TITLE, rows, false);
    }

    pub(crate) fn open_market_news(&mut self) {
        if let Some(index) = self
            .finnhub_datasets
            .iter()
            .position(|slot| slot.title == MARKET_NEWS_TITLE)
        {
            self.active_finnhub_dataset_index = index;
        }
    }

    /// Adds Google News stories to Finnhub's in the Market News panel.
    pub(crate) fn add_google_headlines(&mut self, stories: &[Story], live: bool) {
        let rows = stories
            .iter()
            .map(|story| {
                json!({
                    "datetime": story.datetime,
                    "headline": story.headline,
                    "source": format!("{} via Google News", story.source),
                    "url": story.url,
                })
            })
            .collect();
        self.add_news(MARKET_NEWS_TITLE, rows, live);
    }

    /// Opens Market Movers at the newest stories.
    pub(crate) fn open_new_movers(&mut self) {
        self.active_tab = MainTab::Market;
        self.active_finnhub_dataset_index = 0;
        self.finnhub_datasets[0].scroll = 0;
        self.new_movers = 0;
    }

    /// Fills one panel. Market News may already have stories from other
    /// sources, which are kept.
    pub(crate) fn apply_dataset(&mut self, data: FinnhubDatasetSnapshot) {
        let Some(slot) = self
            .finnhub_datasets
            .iter_mut()
            .skip(1)
            .find(|slot| slot.title == data.title)
        else {
            return;
        };
        let earlier: Vec<Value> = slot
            .content
            .as_deref()
            .filter(|_| data.title == MARKET_NEWS_TITLE && !slot.is_error)
            .and_then(|content| serde_json::from_str(content).ok())
            .unwrap_or_default();
        if data.is_error && !earlier.is_empty() {
            return;
        }
        slot.content = Some(data.content);
        slot.is_error = data.is_error;
        self.add_news(MARKET_NEWS_TITLE, earlier, false);
    }

    pub(crate) fn set_active_finnhub_dataset_index(&mut self, index: usize) {
        if self.finnhub_datasets.is_empty() {
            self.active_finnhub_dataset_index = 0;
            return;
        }

        self.active_finnhub_dataset_index = index.min(self.finnhub_datasets.len() - 1);
    }

    pub(crate) fn next_finnhub_dataset(&mut self) {
        if self.finnhub_datasets.is_empty() {
            return;
        }
        self.active_finnhub_dataset_index =
            (self.active_finnhub_dataset_index + 1) % self.finnhub_datasets.len();
    }

    pub(crate) fn prev_finnhub_dataset(&mut self) {
        if self.finnhub_datasets.is_empty() {
            return;
        }
        if self.active_finnhub_dataset_index == 0 {
            self.active_finnhub_dataset_index = self.finnhub_datasets.len() - 1;
        } else {
            self.active_finnhub_dataset_index -= 1;
        }
    }

    pub(crate) fn active_finnhub_dataset_mut(&mut self) -> Option<&mut FinnhubDatasetState> {
        self.finnhub_datasets
            .get_mut(self.active_finnhub_dataset_index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::google_news::Impact;

    #[test]
    fn feed_news_joins_market_news_and_survives_a_ticker_change() {
        let item = |id: i64, headline: &str, datetime: i64| NewsItem {
            id,
            headline: headline.to_string(),
            url: format!("https://a.com/{id}"),
            datetime,
            first_seen_at: 500,
            ..NewsItem::default()
        };
        let headlines = |app: &App| -> Vec<String> {
            let slot = app
                .finnhub_datasets
                .iter()
                .find(|slot| slot.title == MARKET_NEWS_TITLE)
                .unwrap();
            let mut rows: Vec<Value> =
                serde_json::from_str(slot.content.as_ref().unwrap()).unwrap();
            rows.sort_by_key(|row| std::cmp::Reverse(row["datetime"].as_i64()));
            rows.iter()
                .map(|row| row["headline"].as_str().unwrap().to_string())
                .collect()
        };
        let mut app = App::default();
        app.add_feed_news(&[item(1, "Oil prices jump on supply fears", 100)], false);
        app.add_feed_news(&[item(2, "Undated story", 0)], true);
        assert_eq!(
            headlines(&app),
            ["Undated story", "Oil prices jump on supply fears"]
        );
        app.reset_finnhub_datasets();
        assert_eq!(headlines(&app).len(), 2);
        // Another source's version of a story, by link or by headline.
        app.add_news(
            MARKET_NEWS_TITLE,
            vec![
                json!({"id": 7, "headline": "Oil prices jump on new supply fears", "datetime": 90}),
                json!({"id": 8, "headline": "Renamed", "url": "https://a.com/2?mod=rss"}),
                json!({"id": 1, "headline": "Same number, other source", "datetime": 900}),
            ],
            true,
        );
        assert_eq!(headlines(&app).len(), 3);
        assert_eq!(headlines(&app)[0], "Same number, other source");
    }

    #[test]
    fn panels_fill_in_any_order_and_keep_what_is_there() {
        let mut app = App::default();
        let data = |title: &str, content: &str, is_error| FinnhubDatasetSnapshot {
            title: title.to_string(),
            content: content.to_string(),
            is_error,
        };
        let slot = |app: &App, title: &str| {
            let slot = app.finnhub_datasets.iter().find(|slot| slot.title == title);
            let slot = slot.unwrap();
            (slot.content.clone(), slot.is_error)
        };
        app.set_market_movers(Ok("[]".to_string()));
        app.set_active_finnhub_dataset_index(4);
        app.add_news(
            MARKET_NEWS_TITLE,
            vec![json!({"headline": "Oil jumps after pipeline blast", "source": "CNBC"})],
            false,
        );

        app.apply_dataset(data("Peers", "[\"AMD\"]", false));
        assert_eq!(slot(&app, "Peers").0.as_deref(), Some("[\"AMD\"]"));
        // A failed fetch does not hide the stories that are there.
        app.apply_dataset(data(MARKET_NEWS_TITLE, "Error: HTTP 500", true));
        assert!(!slot(&app, MARKET_NEWS_TITLE).1);
        let finnhub = r#"[{"id": 5, "headline": "Fed cuts rates in surprise move"}]"#;
        app.apply_dataset(data(MARKET_NEWS_TITLE, finnhub, false));
        let news = slot(&app, MARKET_NEWS_TITLE).0.unwrap();
        assert!(news.contains("Oil jumps") && news.contains("Fed cuts"));

        assert_eq!(app.finnhub_datasets[0].content.as_deref(), Some("[]"));
        assert_eq!(app.active_finnhub_dataset_index, 4);
    }

    #[test]
    fn market_news_combines_finnhub_and_google_without_repeats() {
        let mut app = App::default();
        let rows = |app: &App| -> Vec<Value> {
            let slot = app
                .finnhub_datasets
                .iter()
                .find(|slot| slot.title == MARKET_NEWS_TITLE)
                .unwrap();
            serde_json::from_str(slot.content.as_deref().unwrap()).unwrap()
        };
        let finnhub = |id: i64, headline: &str| json!({"id": id, "headline": headline});
        let google = |headline: &str| Story {
            topic: "FED".to_string(),
            datetime: 1,
            headline: headline.to_string(),
            source: "CNBC".to_string(),
            url: String::new(),
            impact: Impact::Unrated,
            reason: String::new(),
        };
        let chips = finnhub(1, "Stocks stumble as chip curbs rattle sentiment - Reuters");

        app.add_news(MARKET_NEWS_TITLE, vec![chips.clone()], true);
        app.add_google_headlines(
            &[
                google("Stocks stumble as chip curbs rattle sentiment"),
                google("Oil jumps after pipeline blast"),
            ],
            false,
        );
        let loaded = rows(&app);
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[1]["source"], "CNBC via Google News");
        assert!(loaded.iter().all(|row| row["added"].is_null()));

        let late = finnhub(2, "Oil jumps after pipeline blast - Reuters");
        let fresh = finnhub(3, "Fed cuts rates in surprise move");
        app.add_news(MARKET_NEWS_TITLE, vec![chips, late, fresh], true);
        let checked = rows(&app);
        assert_eq!(checked.len(), 3);
        assert_eq!(checked[2]["id"], 3);
        assert!(checked[2]["added"].is_i64());
    }
}
