//! Finds the stocks on the watchlist, or in the whole market, that match a
//! line such as
//! `PRICE > 20 RSI < 40 MONTH > 5 VOL > 1.5 BELOW200 SORT MONTH`, from daily
//! prices alone. What isn't known about a stock is never read as zero: a test
//! on it neither passes nor fails, and the screen says so.

use crate::api::google_news::run_parallel;
use crate::api::yahoo::{self, Candle, DailyBar, DailyHistory, percent_change};
use crate::export::Table;
use crate::market;
use crate::technical::{
    Earnings, MIN_BARS, VOLUME_DAYS, analyze, last_year, low_and_high, simple_average, volume_ratio,
};
use crate::tui::indicators::latest_rsi;
use chrono::{NaiveDate, Utc};
use serde_json::json;
use std::cmp::Ordering;
use std::sync::mpsc::Receiver;
use std::time::Instant;

/// Trading days in a week, a month, a quarter and a year.
const WEEK: usize = 5;
const MONTH: usize = 21;
const QUARTER: usize = 63;
const YEAR: usize = 252;
/// Holidays can make a year this much shorter.
const YEAR_SLACK: usize = 5;
const PARALLEL: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Field {
    Price,
    Day,
    Week,
    Month,
    Quarter,
    Year,
    Rsi,
    Volume,
    High,
    Traded,
}

/// The names a filter can use.
const FIELDS: [(&str, Field); 10] = [
    ("PRICE", Field::Price),
    ("DAY", Field::Day),
    ("WEEK", Field::Week),
    ("MONTH", Field::Month),
    ("QUARTER", Field::Quarter),
    ("YEAR", Field::Year),
    ("RSI", Field::Rsi),
    ("VOL", Field::Volume),
    ("HIGH", Field::High),
    ("TRADED", Field::Traded),
];

const AVERAGES: [usize; 3] = [20, 50, 200];

impl Field {
    pub(crate) fn name(self) -> &'static str {
        FIELDS
            .iter()
            .find(|(_, field)| *field == self)
            .map_or("", |(name, _)| name)
    }
}

/// A stock's figures on its last finished day. `None` is not known.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Stock {
    pub(crate) ticker: String,
    /// Empty for the watchlist.
    pub(crate) name: String,
    pub(crate) date: NaiveDate,
    pub(crate) price: f64,
    /// Changes in percent over trading days, not calendar days.
    pub(crate) day: Option<f64>,
    pub(crate) week: Option<f64>,
    pub(crate) month: Option<f64>,
    pub(crate) quarter: Option<f64>,
    pub(crate) year: Option<f64>,
    pub(crate) rsi: Option<f64>,
    /// The last day's volume against its 20-day average.
    pub(crate) volume: Option<f64>,
    /// Percent from the 52-week high, so 0 or less.
    pub(crate) high: Option<f64>,
    /// Price times volume, in millions a day over 20 days.
    pub(crate) traded: Option<f64>,
    /// For 20, 50 and 200 days.
    pub(crate) averages: [Option<f64>; 3],
    /// Yahoo gave no new prices, and these were saved earlier.
    pub(crate) saved: bool,
}

impl Stock {
    pub(crate) fn get(&self, field: Field) -> Option<f64> {
        let value = match field {
            Field::Price => Some(self.price),
            Field::Day => self.day,
            Field::Week => self.week,
            Field::Month => self.month,
            Field::Quarter => self.quarter,
            Field::Year => self.year,
            Field::Rsi => self.rsi,
            Field::Volume => self.volume,
            Field::High => self.high,
            Field::Traded => self.traded,
        };
        value.filter(|value| value.is_finite())
    }

    /// How far the price is from an average, in percent.
    pub(crate) fn gap_to_average(&self, days: usize) -> Option<f64> {
        let at = AVERAGES.iter().position(|known| *known == days)?;
        percent_change(Some(self.price), self.averages[at])
    }

    /// Whether a figure in the table is not known; `wide` tables have more.
    pub(crate) fn lacks(&self, wide: bool) -> bool {
        let more = [Field::Quarter, Field::Year, Field::High];
        [Field::Day, Field::Month, Field::Rsi, Field::Volume]
            .iter()
            .chain(if wide { &more[..] } else { &[] })
            .any(|field| self.get(*field).is_none())
            || self.averages[1..].contains(&None)
    }

    /// Takes over what isn't known here.
    pub(crate) fn fill_from(&mut self, other: &Self) {
        for (own, others) in [
            (&mut self.day, other.day),
            (&mut self.week, other.week),
            (&mut self.month, other.month),
            (&mut self.quarter, other.quarter),
            (&mut self.year, other.year),
            (&mut self.rsi, other.rsi),
            (&mut self.volume, other.volume),
            (&mut self.high, other.high),
            (&mut self.traded, other.traded),
        ] {
            *own = own.or(others);
        }
        for (own, others) in self.averages.iter_mut().zip(other.averages) {
            *own = own.or(others);
        }
    }

    /// The figures as the Technical tab has them, plus the changes.
    fn measure(ticker: &str, history: &DailyHistory, saved: bool) -> Result<Self, String> {
        let facts = analyze(ticker, history, None, Earnings::Unverified)?;
        let mut closes: Vec<(NaiveDate, f64)> = history
            .bars
            .iter()
            .map(|bar| (bar.date, bar.candle.close))
            .collect();
        // A repeated day would shift every change by one.
        closes.reverse();
        closes.dedup_by_key(|(date, _)| *date);
        let change = |days: usize| change_over(&closes, days);
        let full_year = closes.len() >= YEAR - YEAR_SLACK;
        Ok(Self {
            ticker: ticker.to_string(),
            name: String::new(),
            date: facts.last_bar,
            price: facts.close,
            day: change(1),
            week: change(WEEK),
            month: change(MONTH),
            quarter: change(QUARTER),
            year: change(YEAR),
            rsi: facts.rsi,
            volume: facts.volume,
            high: percent_change(Some(facts.close), Some(facts.year.1)).filter(|_| full_year),
            traded: traded(&history.bars),
            averages: facts.averages.map(|(_, average)| average),
            saved,
        })
    }

    /// The same figures from the prices alone, which must be in order, one a
    /// day, and oldest first. Fewer days leave out more of them.
    pub(crate) fn from_bars(ticker: &str, name: &str, bars: &[DailyBar]) -> Option<Self> {
        let last = bars.last()?;
        let price = last.candle.close;
        let closes: Vec<(NaiveDate, f64)> = bars
            .iter()
            .rev()
            .take(YEAR + 1)
            .map(|bar| (bar.date, bar.candle.close))
            .collect();
        let change = |days: usize| change_over(&closes, days);
        let candles: Vec<Candle> = bars.iter().map(|bar| bar.candle).collect();
        let (_, highest) = low_and_high(last_year(bars));
        Some(Self {
            ticker: ticker.to_string(),
            name: name.to_string(),
            date: last.date,
            price,
            day: change(1),
            week: change(WEEK),
            month: change(MONTH),
            quarter: change(QUARTER),
            year: change(YEAR),
            // It is smoothed, so the first ones are off.
            rsi: latest_rsi(&candles).filter(|_| bars.len() >= MIN_BARS),
            volume: volume_ratio(bars),
            high: percent_change(Some(price), Some(highest))
                .filter(|_| bars.len() >= YEAR - YEAR_SLACK),
            traded: traded(bars),
            averages: AVERAGES.map(|days| simple_average(bars, days)),
            saved: false,
        })
    }
}

/// From closing prices, newest first.
fn change_over(closes: &[(NaiveDate, f64)], days: usize) -> Option<f64> {
    let (_, now) = closes.first()?;
    let (_, then) = closes.get(days)?;
    percent_change(Some(*now), Some(*then).filter(|then| *then > 0.0))
}

fn traded(bars: &[DailyBar]) -> Option<f64> {
    // A stock that is new to the market has fewer days.
    let bars = &bars[bars.len().saturating_sub(VOLUME_DAYS)..];
    let total = bars
        .iter()
        .map(|bar| Some(bar.candle.close * bar.candle.volume?))
        .sum::<Option<f64>>()?;
    (!bars.is_empty()).then(|| total / bars.len() as f64 / 1e6)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Is {
    Above,
    AtLeast,
    Below,
    AtMost,
}

impl Is {
    fn sign(self) -> &'static str {
        match self {
            Self::Above => ">",
            Self::AtLeast => ">=",
            Self::Below => "<",
            Self::AtMost => "<=",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Test {
    Compare(Field, Is, f64),
    /// The price against its average over so many days.
    Average(bool, usize),
}

impl Test {
    /// `None` when the stock lacks the figure.
    fn passes(self, stock: &Stock) -> Option<bool> {
        Some(match self {
            Self::Compare(field, is, limit) => {
                let value = stock.get(field)?;
                match is {
                    Is::Above => value > limit,
                    Is::AtLeast => value >= limit,
                    Is::Below => value < limit,
                    Is::AtMost => value <= limit,
                }
            }
            Self::Average(above, days) => {
                let gap = stock.gap_to_average(days)?;
                if above { gap > 0.0 } else { gap < 0.0 }
            }
        })
    }

    fn text(self) -> String {
        match self {
            Self::Compare(field, is, limit) => format!("{} {} {limit}", field.name(), is.sign()),
            Self::Average(above, days) => {
                format!("{}{days}", if above { "ABOVE" } else { "BELOW" })
            }
        }
    }
}

/// What has to hold, all of it, and the order to show the stocks in.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Filter {
    tests: Vec<Test>,
    /// The field, and whether the largest comes first.
    sort: Option<(Field, bool)>,
    /// Which stocks to look at, if the line says so.
    pub(crate) scope: Option<Scope>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Scope {
    #[default]
    Watchlist,
    Market,
}

/// For the screen and for error messages.
pub(crate) const NAMES: &str =
    "PRICE DAY WEEK MONTH QUARTER YEAR RSI VOL HIGH TRADED, ABOVE or BELOW 20, 50 or 200";

fn field(word: &str) -> Option<Field> {
    FIELDS
        .iter()
        .find(|(name, _)| *name == word)
        .map(|(_, field)| *field)
}

fn average(word: &str) -> Option<Test> {
    let (above, days) = match word.strip_prefix("ABOVE") {
        Some(days) => (true, days),
        None => (false, word.strip_prefix("BELOW")?),
    };
    let days = days.parse().ok().filter(|days| AVERAGES.contains(days))?;
    Some(Test::Average(above, days))
}

impl Filter {
    /// Reads a filter line, or says what is wrong with it.
    pub(crate) fn parse(line: &str) -> Result<Self, String> {
        let mut spaced = String::new();
        let mut letters = line.chars().peekable();
        while let Some(letter) = letters.next() {
            if matches!(letter, '<' | '>') {
                spaced.push(' ');
                spaced.push(letter);
                if letters.next_if_eq(&'=').is_some() {
                    spaced.push('=');
                }
                spaced.push(' ');
            } else {
                spaced.extend(letter.to_uppercase());
            }
        }
        let mut words = spaced
            .split_whitespace()
            .map(|word| word.trim_end_matches(','))
            .filter(|word| !word.is_empty() && *word != "AND")
            .peekable();
        let mut filter = Self::default();
        while let Some(word) = words.next() {
            if word == "OR" {
                return Err("OR does not work here: every condition has to hold".to_string());
            }
            if let "MARKET" | "WATCHLIST" = word {
                filter.scope = Some(if word == "MARKET" {
                    Scope::Market
                } else {
                    Scope::Watchlist
                });
                continue;
            }
            if word == "SORT" {
                let name = words
                    .next()
                    .ok_or("SORT needs a name, such as SORT MONTH")?;
                let by = field(name).ok_or_else(|| format!("Can't sort by {name}. Use {NAMES}"))?;
                let up = words.next_if(|word| matches!(*word, "UP" | "DOWN"));
                filter.sort = Some((by, up != Some("UP")));
                continue;
            }
            // `BELOW 200` is `BELOW200`.
            let joined = match word {
                "ABOVE" | "BELOW" => format!("{word}{}", words.next().unwrap_or_default()),
                _ => word.to_string(),
            };
            if let Some(test) = average(&joined) {
                filter.tests.push(test);
                continue;
            }
            if joined.starts_with("ABOVE") || joined.starts_with("BELOW") {
                return Err(format!("{joined}: only 20, 50 and 200 days are known"));
            }
            let by = field(word).ok_or_else(|| format!("{word} is not known. Use {NAMES}"))?;
            let is = match words.next() {
                Some(">") => Is::Above,
                Some(">=") => Is::AtLeast,
                Some("<") => Is::Below,
                Some("<=") => Is::AtMost,
                _ => {
                    return Err(format!(
                        "{word} needs > or < and a number, such as {word} > 5"
                    ));
                }
            };
            let limit = words
                .next()
                .ok_or_else(|| format!("{word} {} needs a number", is.sign()))?;
            let number = limit
                .strip_suffix('%')
                .unwrap_or(limit)
                .parse()
                .ok()
                .filter(|number: &f64| number.is_finite())
                .ok_or_else(|| format!("{limit} is not a number, after {word} {}", is.sign()))?;
            filter.tests.push(Test::Compare(by, is, number));
        }
        Ok(filter)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.tests.is_empty()
    }

    /// Trading days of prices that the conditions and the order need. Never
    /// under a month, which says how much each stock usually trades.
    pub(crate) fn days_needed(&self) -> usize {
        /// The RSI is smoothed: with fewer days it would be another number.
        const RSI_DAYS: usize = 120;
        let of = |field| match field {
            Field::Price => 1,
            Field::Day => 2,
            Field::Week => WEEK + 1,
            Field::Month => MONTH + 1,
            Field::Quarter => QUARTER + 1,
            Field::Year | Field::High => YEAR + 1,
            Field::Rsi => RSI_DAYS,
            Field::Volume | Field::Traded => VOLUME_DAYS + 1,
        };
        let tests = self.tests.iter().map(|test| match test {
            Test::Compare(field, ..) => of(*field),
            Test::Average(_, days) => *days,
        });
        let order = self.order().map(|(field, _)| of(field));
        tests.chain(order).fold(VOLUME_DAYS + 1, usize::max)
    }

    /// The conditions as they were understood.
    pub(crate) fn text(&self) -> String {
        let tests: Vec<String> = self.tests.iter().map(|test| test.text()).collect();
        tests.join(", ")
    }

    /// By the day's change, for a list too long to read by name.
    pub(crate) fn sorted_for_market(mut self) -> Self {
        if self.order().is_none() {
            self.sort = Some((Field::Day, true));
        }
        self
    }

    /// What the stocks are sorted by: as asked, or by the first condition with
    /// a number, its far end first.
    pub(crate) fn order(&self) -> Option<(Field, bool)> {
        self.sort.or_else(|| {
            self.tests.iter().find_map(|test| match test {
                Test::Compare(field, is, _) => {
                    Some((*field, matches!(is, Is::Above | Is::AtLeast)))
                }
                Test::Average(..) => None,
            })
        })
    }

    pub(crate) fn apply<'a>(&self, stocks: &'a [Stock]) -> Matches<'a> {
        let mut found = Matches::default();
        for stock in stocks {
            let results: Vec<Option<bool>> =
                self.tests.iter().map(|test| test.passes(stock)).collect();
            if results.contains(&Some(false)) {
                continue;
            }
            if results.contains(&None) {
                found.unknown.push(stock);
            } else {
                found.passed.push(stock);
            }
        }
        found.passed.sort_by(|left, right| {
            let by_value = self.order().map_or(Ordering::Equal, |(field, down)| {
                match (left.get(field), right.get(field)) {
                    (Some(left), Some(right)) if down => right.total_cmp(&left),
                    (Some(left), Some(right)) => left.total_cmp(&right),
                    // What isn't known comes last, whichever way.
                    (left, right) => right.is_some().cmp(&left.is_some()),
                }
            });
            by_value.then_with(|| left.ticker.cmp(&right.ticker))
        });
        found
    }
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Matches<'a> {
    pub(crate) passed: Vec<&'a Stock>,
    /// They fail no condition, but lack a figure that one needs.
    pub(crate) unknown: Vec<&'a Stock>,
}

impl Matches<'_> {
    /// The stocks that match, to save. What isn't known stays empty.
    pub(crate) fn table(&self) -> Table {
        let mut columns = vec!["ticker", "name", "date"];
        columns.extend(FIELDS.map(|(name, _)| name));
        let row = |stock: &&Stock| {
            let mut row = vec![
                json!(stock.ticker),
                json!(stock.name),
                json!(stock.date.to_string()),
            ];
            row.extend(FIELDS.map(|(_, field)| json!(stock.get(field))));
            row
        };
        Table {
            name: "screen".to_string(),
            columns,
            rows: self.passed.iter().map(row).collect(),
        }
    }
}

/// Everything a filter can be used on.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Screen {
    pub(crate) scope: Scope,
    /// How far the whole market is loaded; `None` for the watchlist.
    pub(crate) market: Option<MarketNote>,
    pub(crate) stocks: Vec<Stock>,
    /// The stocks without usable prices, and why.
    pub(crate) missing: Vec<(String, String)>,
    pub(crate) at: i64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct MarketNote {
    pub(crate) days_loaded: usize,
    pub(crate) days_wanted: usize,
    /// Stocks that are too cheap or hardly trade.
    pub(crate) left_out: usize,
    pub(crate) problem: Option<String>,
}

/// How the whole market did.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Breadth {
    pub(crate) rose: usize,
    pub(crate) fell: usize,
    /// The share above the 50- and the 200-day average, in percent.
    pub(crate) above: [Option<f64>; 2],
}

impl Screen {
    pub(crate) fn breadth(&self) -> Breadth {
        let days = || self.stocks.iter().filter_map(|stock| stock.day);
        let above = |average| {
            let gaps = self
                .stocks
                .iter()
                .filter_map(|stock| stock.gap_to_average(average));
            let gaps: Vec<f64> = gaps.collect();
            let above = gaps.iter().filter(|gap| **gap > 0.0).count();
            (!gaps.is_empty()).then(|| above as f64 / gaps.len() as f64 * 100.0)
        };
        Breadth {
            rose: days().filter(|day| *day > 0.0).count(),
            fell: days().filter(|day| *day < 0.0).count(),
            above: [above(50), above(200)],
        }
    }

    pub(crate) fn looked_at(&self) -> usize {
        self.stocks.len() + self.missing.len()
    }

    /// The first and the last day the prices are from.
    pub(crate) fn dates(&self) -> Option<(NaiveDate, NaiveDate)> {
        let dates = || self.stocks.iter().map(|stock| stock.date);
        Some((dates().min()?, dates().max()?))
    }
}

/// `fetch` also says whether the prices were saved earlier.
fn measure(
    tickers: &[String],
    fetch: impl Fn(&str) -> Result<(DailyHistory, bool), String> + Sync,
) -> Screen {
    let results = run_parallel(PARALLEL, tickers.len(), |index| {
        let ticker = &tickers[index];
        fetch(ticker).and_then(|(history, saved)| Stock::measure(ticker, &history, saved))
    });
    let mut screen = Screen {
        at: Utc::now().timestamp(),
        ..Screen::default()
    };
    for (ticker, result) in tickers.iter().zip(results) {
        match result {
            Ok(stock) => screen.stocks.push(stock),
            Err(why) => screen.missing.push((ticker.clone(), why)),
        }
    }
    screen
}

/// What to look at.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Ask {
    Watchlist(Vec<String>),
    /// With so many trading days.
    Market(usize),
}

/// Measures whatever is asked for, until `send` says to stop.
pub(crate) fn run(asked: &Receiver<Ask>, send: impl Fn(Screen) -> bool) {
    while let Ok(first) = asked.recv() {
        // Only the newest request still matters.
        let screen = match asked.try_iter().last().unwrap_or(first) {
            Ask::Market(depth) => market::screen(depth),
            Ask::Watchlist(tickers) => measure(&tickers, |ticker| {
                let history = yahoo::fetch_daily_history(ticker).map_err(|err| err.to_string())?;
                Ok((history, yahoo::stale_history(ticker).is_some()))
            }),
        };
        if !send(screen) {
            return;
        }
    }
}

/// A row of the market on screen that lacks figures: its ticker, day and price.
pub(crate) type Row = (String, NaiveDate, f64);

/// What Yahoo had for a row; `None` when it had nothing that fits.
#[derive(Clone, Debug)]
pub(crate) struct Detail {
    pub(crate) date: NaiveDate,
    pub(crate) stock: Option<Stock>,
    pub(crate) at: Instant,
}

/// The figures up to the row's own day, so that all rows are of the same one.
fn detail((ticker, date, price): &Row, history: &DailyHistory) -> Option<Stock> {
    /// More than this and it is another stock, or a split only one of them has.
    const SAME_PRICE: f64 = 0.01;
    let upto = history.bars.partition_point(|bar| bar.date <= *date);
    let stock = Stock::from_bars(ticker, "", &history.bars[..upto])?;
    (stock.date == *date && (stock.price / price - 1.0).abs() <= SAME_PRICE).then_some(stock)
}

/// Asks Yahoo about the rows on screen, a few at a time. Rows that have been
/// scrolled past are dropped as soon as others are asked for.
pub(crate) fn run_details(
    asked: &Receiver<Vec<Row>>,
    fetch: impl Fn(&str) -> Option<DailyHistory> + Sync,
    send: impl Fn(String, Detail) -> bool,
) {
    while let Ok(first) = asked.recv() {
        let mut rows = asked.try_iter().last().unwrap_or(first);
        while !rows.is_empty() {
            let now: Vec<Row> = rows.drain(..rows.len().min(PARALLEL)).collect();
            let found = run_parallel(PARALLEL, now.len(), |index| {
                fetch(&now[index].0).and_then(|history| detail(&now[index], &history))
            });
            for ((ticker, date, _), stock) in now.into_iter().zip(found) {
                let at = Instant::now();
                if !send(ticker, Detail { date, stock, at }) {
                    return;
                }
            }
            if let Some(newer) = asked.try_iter().last() {
                rows = newer;
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use chrono::Days;

    fn stock(ticker: &str, price: f64, rsi: Option<f64>, month: Option<f64>) -> Stock {
        Stock {
            ticker: ticker.to_string(),
            name: String::new(),
            date: "2026-12-24".parse().unwrap(),
            price,
            day: Some(-1.25),
            week: Some(2.0),
            month,
            quarter: Some(8.0),
            year: Some(31.0),
            rsi,
            volume: Some(1.6),
            high: Some(-12.0),
            traded: Some(900.0),
            averages: [Some(price), Some(price * 0.9), Some(price * 1.1)],
            saved: false,
        }
    }

    pub(crate) fn sample() -> Screen {
        let mut young = stock("NEWCO", 31.0, Some(35.0), None);
        young.averages[2] = None;
        young.year = None;
        young.high = None;
        young.date = "2026-12-22".parse().unwrap();
        Screen {
            stocks: vec![
                stock("AAPL", 210.0, Some(38.2), Some(6.5)),
                stock("MSFT", 480.5, Some(61.0), Some(-2.0)),
                young,
                stock("RY.TO", 151.0, Some(29.9), Some(9.1)),
            ],
            missing: vec![("GONE".to_string(), "HTTP 404 from Yahoo".to_string())],
            at: 1_798_300_000,
            ..Screen::default()
        }
    }

    fn names(filter: &str, screen: &Screen) -> (Vec<String>, Vec<String>) {
        let filter = Filter::parse(filter).unwrap();
        let found = filter.apply(&screen.stocks);
        let names = |stocks: &[&Stock]| stocks.iter().map(|stock| stock.ticker.clone()).collect();
        (names(&found.passed), names(&found.unknown))
    }

    #[test]
    fn a_filter_line_is_read_however_it_is_spaced() {
        let wanted = "PRICE > 20, RSI < 40, MONTH > 5, VOL > 1.5, BELOW200";
        for line in [
            "PRICE > 20 RSI < 40 MONTH > 5 VOL > 1.5 BELOW200",
            "price>20 and rsi<40, month>5% vol > 1.5 below 200",
        ] {
            assert_eq!(Filter::parse(line).unwrap().text(), wanted, "{line}");
        }
        assert_eq!(Filter::parse(wanted).unwrap().text(), wanted);
        assert!(Filter::parse("  ").unwrap().is_empty());
        let filter = Filter::parse("day >= -2.5 year<=0 above50").unwrap();
        assert_eq!(filter.text(), "DAY >= -2.5, YEAR <= 0, ABOVE50");
    }

    #[test]
    fn a_bad_filter_says_what_is_wrong() {
        for (line, problem) in [
            ("PE < 20", "PE is not known"),
            ("PRICE 20", "PRICE needs > or <"),
            ("PRICE", "PRICE needs > or <"),
            ("PRICE >", "PRICE > needs a number"),
            ("PRICE > RSI", "RSI is not a number"),
            ("PRICE > nan", "NAN is not a number"),
            ("PRICE < inf", "INF is not a number"),
            ("RSI = 40", "RSI needs > or <"),
            ("20 < PRICE", "20 is not known"),
            ("BELOW100", "BELOW100: only 20, 50 and 200"),
            ("ABOVE", "ABOVE: only 20"),
            ("RSI < 30 OR RSI > 70", "OR does not work"),
            ("SORT", "SORT needs a name"),
            ("SORT PE", "Can't sort by PE"),
            ("RSI < 30 é", "É is not known"),
        ] {
            let error = Filter::parse(line).unwrap_err();
            assert!(error.contains(problem), "{line}: {error}");
        }
    }

    #[test]
    fn what_is_not_known_neither_passes_nor_reads_as_zero() {
        let screen = sample();
        let both = |passed: &[&str], unknown: &[&str]| {
            let owned = |names: &[&str]| names.iter().map(|name| name.to_string()).collect();
            (owned(passed), owned(unknown))
        };
        assert_eq!(
            names("RSI < 40 MONTH > 5", &screen),
            both(&["RY.TO", "AAPL"], &["NEWCO"])
        );
        // As zero it would pass each of these.
        for line in ["MONTH < 1 RSI < 40", "MONTH > -1 RSI < 36 PRICE < 100"] {
            assert_eq!(names(line, &screen), both(&[], &["NEWCO"]), "{line}");
        }
        assert_eq!(names("BELOW200 PRICE < 100", &screen).1, ["NEWCO"]);
        assert_eq!(names("ABOVE200 PRICE < 100", &screen).1, ["NEWCO"]);
        // It fails the price, so what is missing doesn't matter.
        assert_eq!(names("MONTH > 5 PRICE > 400", &screen), both(&[], &[]));
        // Exactly at the average is on neither side.
        assert_eq!(names("ABOVE20", &screen), both(&[], &[]));
        assert_eq!(names("BELOW20", &screen), both(&[], &[]));
        let mut broken = screen.clone();
        broken.stocks[0].rsi = Some(f64::NAN);
        assert_eq!(names("RSI < 99 PRICE > 200", &broken).1, ["AAPL"]);
    }

    #[test]
    fn stocks_are_sorted_as_asked_with_missing_values_last() {
        let screen = sample();
        for (line, order) in [
            ("", ["AAPL", "MSFT", "NEWCO", "RY.TO"]),
            ("SORT MONTH", ["RY.TO", "AAPL", "MSFT", "NEWCO"]),
            ("SORT MONTH UP", ["MSFT", "AAPL", "RY.TO", "NEWCO"]),
            ("PRICE > 0", ["MSFT", "AAPL", "RY.TO", "NEWCO"]),
            ("RSI < 100", ["RY.TO", "NEWCO", "AAPL", "MSFT"]),
        ] {
            assert_eq!(names(line, &screen).0, order, "{line}");
        }
    }

    fn history(closes: &[f64]) -> DailyHistory {
        let today: NaiveDate = "2026-12-24".parse().unwrap();
        let count = closes.len() as u64;
        let bars = closes.iter().enumerate().map(|(index, close)| DailyBar {
            date: today - Days::new(count - index as u64),
            candle: Candle {
                timestamp: 1_700_000_000 + index as i64 * 86_400,
                open: *close,
                high: close + 1.0,
                low: close - 1.0,
                close: *close,
                volume: Some(if index + 1 == closes.len() {
                    300.0
                } else {
                    100.0
                }),
            },
        });
        DailyHistory {
            splits: None,
            bars: bars.collect(),
            today,
        }
    }

    #[test]
    fn figures_come_from_the_right_days() {
        // 100, 101, ... 399: the changes are easy to check by hand.
        let closes: Vec<f64> = (100..400).map(f64::from).collect();
        let found = Stock::measure("UP", &history(&closes), true).unwrap();
        let close = |value: Option<f64>, wanted: f64| {
            assert!((value.unwrap() - wanted).abs() < 1e-9, "{value:?} {wanted}");
        };
        assert_eq!((found.price, found.saved), (399.0, true));
        close(found.day, (399.0 / 398.0 - 1.0) * 100.0);
        close(found.week, (399.0 / 394.0 - 1.0) * 100.0);
        close(found.month, (399.0 / 378.0 - 1.0) * 100.0);
        close(found.quarter, (399.0 / 336.0 - 1.0) * 100.0);
        close(found.year, (399.0 / 147.0 - 1.0) * 100.0);
        // The average of 200..=399, and the high of the last day.
        close(found.averages[2], 299.5);
        close(found.high, (399.0 / 400.0 - 1.0) * 100.0);
        close(found.volume, 3.0);
        assert_eq!(found.rsi, Some(100.0));
    }

    #[test]
    fn prices_alone_give_the_same_figures() {
        let closes: Vec<f64> = (0..300)
            .map(|day| 100.0 + f64::from(day * 7 % 31))
            .collect();
        let history = history(&closes);
        let mut wanted = Stock::measure("UP", &history, false).unwrap();
        wanted.name = "Up Inc".to_string();
        assert_eq!(
            Stock::from_bars("UP", "Up Inc", &history.bars),
            Some(wanted)
        );
        let young = Stock::from_bars("UP", "", &history.bars[..30]).unwrap();
        assert!(young.month.is_some() && young.averages[0].is_some());
        assert_eq!((young.quarter, young.rsi, young.high), (None, None, None));
        assert_eq!(Stock::from_bars("UP", "", &[]), None);
    }

    #[test]
    fn a_filter_knows_how_many_days_it_needs() {
        for (line, days) in [
            ("", 21),
            ("SORT DAY", 21),
            ("PRICE > 5 SORT MONTH", 22),
            ("ABOVE50 DAY > 1", 50),
            ("RSI < 30", 120),
            ("BELOW200 RSI < 30", 200),
            ("SORT YEAR", 253),
        ] {
            assert_eq!(Filter::parse(line).unwrap().days_needed(), days, "{line}");
        }
    }

    #[test]
    fn yahoo_fills_only_what_is_missing_and_only_for_the_same_day_and_price() {
        let closes: Vec<f64> = (100..400).map(f64::from).collect();
        let history = history(&closes);
        let bars = &history.bars;
        // Yahoo is a day ahead.
        let (day, price) = (bars[298].date, bars[298].candle.close);
        let mut row = Stock::from_bars("UP", "Up Inc", &bars[297..299]).unwrap();
        row.day = Some(7.0);
        assert!(row.lacks(false));
        let found = detail(&("UP".to_string(), day, price), &history).unwrap();
        row.fill_from(&found);
        assert!(!row.lacks(true));
        assert_eq!((row.day, row.date), (Some(7.0), day));
        assert_eq!(
            row.year,
            change_over(
                &bars[..299]
                    .iter()
                    .rev()
                    .map(|bar| (bar.date, bar.candle.close))
                    .collect::<Vec<_>>(),
                YEAR,
            )
        );
        for other in [("UP", day, price * 2.0), ("UP", day + Days::new(9), price)] {
            assert_eq!(
                detail(&(other.0.to_string(), other.1, other.2), &history),
                None
            );
        }
    }

    #[test]
    fn rows_scrolled_past_are_not_asked_for() {
        let (ask, asked) = std::sync::mpsc::channel();
        let rows = |from: usize, to: usize| -> Vec<Row> {
            let day = "2026-12-24".parse().unwrap();
            (from..to).map(|row| (row.to_string(), day, 1.0)).collect()
        };
        ask.send(rows(0, 20)).unwrap();
        let ask = std::cell::RefCell::new(Some(ask));
        let got = std::cell::RefCell::new(Vec::new());
        run_details(
            &asked,
            |_| None,
            |ticker, detail| {
                assert!(detail.stock.is_none());
                got.borrow_mut().push(ticker);
                // Scrolled on during the first few.
                if let Some(ask) = ask.borrow_mut().take() {
                    ask.send(rows(50, 52)).unwrap();
                }
                true
            },
        );
        assert_eq!(got.into_inner(), ["0", "1", "2", "3", "50", "51"]);
    }

    #[test]
    fn a_line_can_choose_the_market_and_breadth_counts_what_is_known() {
        let filter = Filter::parse("market rsi < 30").unwrap();
        assert_eq!(
            (filter.scope, filter.text()),
            (Some(Scope::Market), "RSI < 30".to_string())
        );
        assert_eq!(
            filter.sorted_for_market().order(),
            Some((Field::Rsi, false))
        );
        let bare = Filter::parse("market").unwrap().sorted_for_market();
        assert!(bare.is_empty());
        assert_eq!(bare.order(), Some((Field::Day, true)));
        assert_eq!(Filter::parse("rsi < 30").unwrap().scope, None);

        let mut screen = sample();
        screen.stocks[0].day = Some(3.0);
        screen.stocks[1].day = None;
        let breadth = screen.breadth();
        assert_eq!((breadth.rose, breadth.fell), (1, 2));
        assert_eq!(breadth.above, [Some(100.0), Some(0.0)]);
        assert_eq!(Screen::default().breadth(), Breadth::default());
    }

    #[test]
    fn short_and_failed_histories_are_counted_and_not_guessed() {
        let long: Vec<f64> = (0..100).map(|day| 50.0 + f64::from(day % 7)).collect();
        let tickers = ["OK", "SHORT", "DOWN"].map(str::to_string);
        let screen = measure(&tickers, |ticker| match ticker {
            "OK" => Ok((history(&long), false)),
            "SHORT" => Ok((history(&long[..20]), false)),
            _ => Err("Yahoo did not answer".to_string()),
        });
        assert_eq!((screen.stocks.len(), screen.looked_at()), (1, 3));
        let ok = &screen.stocks[0];
        assert!(ok.quarter.is_some() && ok.year.is_none() && ok.high.is_none());
        assert_eq!(ok.gap_to_average(200), None);
        assert_eq!(screen.missing[0].0, "SHORT");
        assert!(screen.missing[1].1.contains("did not answer"));
        assert_eq!(measure(&[], |_| Err(String::new())).dates(), None);
    }

    #[test]
    fn the_worker_answers_only_the_newest_list() {
        let (ask, asked) = std::sync::mpsc::channel();
        // An empty list needs no prices.
        ask.send(Ask::Watchlist(vec!["NOT-FETCHED".to_string()]))
            .unwrap();
        ask.send(Ask::Watchlist(Vec::new())).unwrap();
        drop(ask);
        let got = std::cell::RefCell::new(Vec::new());
        run(&asked, |screen| {
            got.borrow_mut().push(screen.looked_at());
            true
        });
        assert_eq!(got.into_inner(), [0]);
    }
}
