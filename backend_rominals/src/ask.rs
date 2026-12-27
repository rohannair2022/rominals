//! Ask mode: a plain terminal chat with the local model. Focus a ticker with
//! `/ticker AAPL` (or mention `$AAPL` in a question) to give the model the
//! same facts about it as the dashboard's AI summary gets.

use crate::analysts;
use crate::api::finnhub::{FinnhubUpdate, fetch_finnhub_snapshot};
use crate::api::google_news::{self, Story};
use crate::api::mlx::{ChatMessage, chat_stream, ensure_llm_ready, shutdown_mlx_server};
use crate::api::net::Purpose;
use crate::api::yahoo::{CandleRange, fetch_daily_history, fetch_quote_snapshot};
use crate::facts::{self, Found};
use crate::forecast::Forecast;
use crate::guard::{RULES, Sheet, unknown_numbers};
use crate::quant::{Outlook, yearly_move};
use crate::technical::{BENCHMARK, Earnings, analyze};
use crate::tui::controls::normalize_ticker;
use chrono::Utc;
use std::error::Error;
use std::io::{self, BufRead, Write};
use std::sync::Mutex;
use std::thread;

const ASK_MAX_TOKENS: u32 = 700;
/// Question/answer pairs kept as conversation history.
const HISTORY_TURNS: usize = 6;

struct Focus {
    ticker: String,
    context: String,
}

const HELP: &str = "Commands: /ticker SYMBOL  focus a stock (or write $SYMBOL in a question)\n          /clear          forget the conversation\n          /quit           exit (Ctrl+C also works)";

/// Everything the app can find out about a stock, and how prompts name it.
/// `judge` has the model judge the news too, which takes a while.
pub(crate) fn load_sheet(ticker: &str, judge: bool) -> Result<(String, Sheet), Box<dyn Error>> {
    let prospects = Mutex::new(None);
    let (quote, history, benchmark, finnhub) = thread::scope(|scope| {
        let history = scope.spawn(|| fetch_daily_history(ticker).ok());
        let benchmark = scope.spawn(|| fetch_daily_history(BENCHMARK).ok());
        let finnhub = scope.spawn(|| {
            fetch_finnhub_snapshot(ticker, Purpose::User, |update| {
                if let FinnhubUpdate::Outlook {
                    prospects: found,
                    next_earnings,
                } = update
                {
                    *prospects
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                        Some((found, next_earnings));
                }
            })
            .map(|snapshot| snapshot.datasets)
            .unwrap_or_default()
        });
        (
            fetch_quote_snapshot(ticker, CandleRange::Day),
            history.join().ok().flatten(),
            benchmark.join().ok().flatten(),
            finnhub.join().unwrap_or_default(),
        )
    });
    let meta = quote?.meta;
    let (prospects, next_earnings) = prospects
        .into_inner()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .unwrap_or_default();
    let candles = history
        .as_ref()
        .map(|history| history.candles())
        .unwrap_or_default();
    let technical = history.as_ref().and_then(|history| {
        let earnings = Earnings::from(next_earnings);
        analyze(ticker, history, benchmark.as_ref(), earnings).ok()
    });
    let forecast = prospects
        .zip(meta.regular_market_price)
        .and_then(|(prospects, price)| Forecast::new(&prospects, price, yearly_move(&candles)));
    let company = meta.long_name.as_deref().or(meta.short_name.as_deref());
    let movers = if judge {
        judged_news(ticker, company)?
    } else {
        Vec::new()
    };
    let sheet = facts::sheet(&Found {
        ticker,
        today: Utc::now().date_naive(),
        meta: Some(&meta),
        technical: technical.as_ref(),
        outlook: Outlook::new(&candles).as_ref(),
        forecast: forecast.as_ref(),
        datasets: &finnhub,
        movers: &movers,
        ratings: &analysts::saved(ticker),
        comparison: None,
    });
    Ok((google_news::subject(ticker, company), sheet))
}

fn judged_news(ticker: &str, company: Option<&str>) -> Result<Vec<Story>, Box<dyn Error>> {
    let mut stories = google_news::fetch_company_stories(ticker, company)?;
    stories.extend(google_news::fetch_topic_stories()?);
    let now = Utc::now().timestamp();
    let candidates = google_news::select_candidates(ticker, company, stories, now);
    Ok(google_news::screen(
        Purpose::User,
        ticker,
        company,
        &candidates,
        |_| {},
    )?)
}

fn load_focus(ticker: &str) -> Result<Focus, Box<dyn Error>> {
    println!("Loading {ticker}...");
    let (subject, sheet) = load_sheet(ticker, false)?;
    let ids: Vec<usize> = (1..=sheet.facts.len()).collect();
    let missing: Vec<&str> = sheet
        .missing
        .iter()
        .map(|(_, what)| what.as_str())
        .collect();
    println!("Loaded {} facts about {ticker}.", ids.len());
    Ok(Focus {
        ticker: ticker.to_string(),
        context: format!(
            "{subject}\n\nFACTS\n{}\n\nNOT KNOWN: {}",
            sheet.listed(&ids),
            if missing.is_empty() {
                "nothing listed".to_string()
            } else {
                missing.join(", ")
            }
        ),
    })
}

/// The first `$SYMBOL` in a question, if any.
fn mentioned_ticker(question: &str) -> Option<String> {
    question
        .split_whitespace()
        .filter_map(|word| word.strip_prefix('$'))
        .map(|word| word.trim_end_matches(|c: char| !c.is_ascii_alphanumeric()))
        // "$100" is a price, not a ticker.
        .filter(|word| word.starts_with(|c: char| c.is_ascii_alphabetic()))
        .find_map(normalize_ticker)
}

fn system_prompt(focus: Option<&Focus>) -> String {
    const ROLE: &str = "You are Rominals, a careful stock research assistant in a terminal. \
Answer in short plain text without markdown.";
    match focus {
        Some(focus) => format!(
            "{ROLE}\n\nCURRENT STOCK: {}\n\nRULES\n{RULES}\n\
- Answer the question first. Then name the facts that matter, with the numbers they come with.\n\
- Points in favour come from GOOD FACTS only, and points against or wrong from BAD FACTS only.\n\
- If the facts do not answer the question, say \"The loaded data does not show that\" and stop.",
            focus.context
        ),
        None => format!(
            "{ROLE} No stock is loaded, so you have no market data. Explain ideas in general, but \
give no prices, figures or news about any company; ask the user to load one with /ticker SYMBOL. \
Do not tell anyone to buy or sell."
        ),
    }
}

/// Numbers in an answer that are in neither the loaded facts nor the
/// conversation. Without a stock loaded there is nothing to check against.
fn unchecked_numbers(answer: &str, focus: Option<&Focus>, messages: &str) -> Vec<String> {
    focus.map_or_else(Vec::new, |focus| {
        unknown_numbers(answer, &format!("{}\n{messages}", focus.context))
    })
}

fn set_focus(focus: &mut Option<Focus>, ticker: &str) {
    match load_focus(ticker) {
        Ok(loaded) => *focus = Some(loaded),
        Err(err) => eprintln!("Could not load {ticker}: {err}"),
    }
}

pub fn run_ask(initial_ticker: Option<String>) -> Result<(), Box<dyn Error>> {
    struct ShutdownGuard;
    impl Drop for ShutdownGuard {
        fn drop(&mut self) {
            shutdown_mlx_server();
        }
    }
    let _guard = ShutdownGuard;

    println!("Rominals ask mode.\n{HELP}\n");
    ensure_llm_ready(|status| println!("{status}"))?;

    let mut focus: Option<Focus> = None;
    if let Some(ticker) = initial_ticker {
        set_focus(&mut focus, &ticker);
    }
    let mut history: Vec<ChatMessage> = Vec::new();
    let stdin = io::stdin();
    let mut line = String::new();

    loop {
        let label = focus.as_ref().map(|f| f.ticker.as_str()).unwrap_or("-");
        print!("\n[{label}] > ");
        io::stdout().flush()?;
        line.clear();
        if stdin.lock().read_line(&mut line)? == 0 {
            break;
        }
        let input = line.trim();
        match input {
            "" => continue,
            "/quit" | "/exit" | "/q" => break,
            "/help" | "/?" => {
                println!("{HELP}");
                continue;
            }
            "/clear" => {
                history.clear();
                println!("Conversation cleared.");
                continue;
            }
            _ => {}
        }
        if let Some(rest) = input.strip_prefix("/ticker") {
            match normalize_ticker(rest) {
                Some(ticker) => set_focus(&mut focus, &ticker),
                None => println!("Usage: /ticker SYMBOL"),
            }
            continue;
        }
        if input.starts_with('/') {
            println!("Unknown command. {HELP}");
            continue;
        }

        if let Some(ticker) = mentioned_ticker(input)
            && focus.as_ref().map(|f| f.ticker.as_str()) != Some(ticker.as_str())
        {
            set_focus(&mut focus, &ticker);
        }

        let mut messages = vec![ChatMessage::system(system_prompt(focus.as_ref()))];
        let keep_from = history.len().saturating_sub(HISTORY_TURNS * 2);
        messages.extend(history[keep_from..].iter().cloned());
        messages.push(ChatMessage::user(input));

        println!();
        let result = chat_stream(Purpose::User, &messages, ASK_MAX_TOKENS, |chunk| {
            print!("{chunk}");
            let _ = io::stdout().flush();
        });
        println!();
        match result {
            Ok(answer) => {
                let asked: Vec<&str> = messages[1..]
                    .iter()
                    .filter(|message| message.role == "user")
                    .map(|message| message.content.as_str())
                    .collect();
                let unchecked = unchecked_numbers(&answer, focus.as_ref(), &asked.join("\n"));
                if !unchecked.is_empty() {
                    println!(
                        "UNVERIFIED: not in the loaded data: {}",
                        unchecked.join(", ")
                    );
                }
                history.push(ChatMessage::user(input));
                history.push(ChatMessage::assistant(answer));
            }
            Err(err) => eprintln!("Error: {err}"),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mentioned_ticker_finds_dollar_symbols() {
        assert_eq!(
            mentioned_ticker("how is $aapl doing?"),
            Some("AAPL".to_string())
        );
        assert_eq!(
            mentioned_ticker("compare $MSFT, $NVDA"),
            Some("MSFT".to_string())
        );
        assert_eq!(mentioned_ticker("costs $100 now"), None);
        assert_eq!(mentioned_ticker("no ticker here"), None);
    }

    #[test]
    fn system_prompt_includes_focus_context() {
        let focus = Focus {
            ticker: "AAPL".to_string(),
            context: "Price: 200".to_string(),
        };
        let prompt = system_prompt(Some(&focus));
        assert!(prompt.contains("CURRENT STOCK: Price: 200"));
        assert!(prompt.contains(RULES));
        assert!(system_prompt(None).contains("you have no market data"));
    }

    #[test]
    fn numbers_from_neither_the_facts_nor_the_question_are_reported() {
        let focus = Focus {
            ticker: "AAPL".to_string(),
            context: "The price is 38.01 times earnings".to_string(),
        };
        let check = |answer| unchecked_numbers(answer, Some(&focus), "Is 30 too much?");
        assert!(check("38.01 is above 30").is_empty());
        assert_eq!(check("Its average is 25"), ["25"]);
        assert!(unchecked_numbers("about 25", None, "").is_empty());
    }
}
