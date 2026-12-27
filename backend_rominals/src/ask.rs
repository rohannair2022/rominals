//! Ask mode: a plain terminal chat with the local model. Focus a ticker with
//! `/ticker AAPL` (or mention `$AAPL` in a question) to give the model its
//! live Yahoo quote and recent Finnhub headlines.

use crate::api::finnhub::FinnhubClient;
use crate::api::mlx::{ChatMessage, chat_stream, ensure_llm_ready, shutdown_mlx_server};
use crate::api::net::Purpose;
use crate::api::news::fetch_company_news;
use crate::api::yahoo::{
    CandleRange, build_analysis_context, fetch_daily_candles, fetch_quote_snapshot,
};
use crate::quant::Outlook;
use crate::tui::controls::normalize_ticker;
use std::error::Error;
use std::io::{self, BufRead, Write};
use std::thread;

const ASK_MAX_TOKENS: u32 = 700;
/// Question/answer pairs kept as conversation history.
const HISTORY_TURNS: usize = 6;
const FOCUS_HEADLINES: usize = 8;

struct Focus {
    ticker: String,
    context: String,
}

const HELP: &str = "Commands: /ticker SYMBOL  focus a stock (or write $SYMBOL in a question)\n          /clear          forget the conversation\n          /quit           exit (Ctrl+C also works)";

fn load_focus(ticker: &str) -> Result<Focus, Box<dyn Error>> {
    let (snapshot, candles, news) = thread::scope(|scope| {
        let candles = scope.spawn(|| fetch_daily_candles(ticker).ok());
        let news = scope.spawn(|| {
            let client = FinnhubClient::from_env().ok()?;
            fetch_company_news(&client, ticker, 3).ok()
        });
        (
            fetch_quote_snapshot(ticker, CandleRange::Day),
            candles.join().ok().flatten(),
            news.join().ok().flatten(),
        )
    });
    let mut context = build_analysis_context(&snapshot?.meta);
    if let Some(candles) = candles
        && let Some(outlook) = Outlook::new(&candles)
    {
        context = format!("{context}\n\n{}", outlook.context());
    }
    let mut headline_count = 0;
    if let Some(mut items) = news {
        items.sort_by_key(|item| std::cmp::Reverse(item.datetime));
        let lines: Vec<String> = items
            .iter()
            .take(FOCUS_HEADLINES)
            .map(|item| format!("- {} ({})", item.headline, item.source))
            .collect();
        headline_count = lines.len();
        if !lines.is_empty() {
            context.push_str("\n\nRecent headlines (Finnhub):\n");
            context.push_str(&lines.join("\n"));
        }
    }
    println!("Loaded {ticker}: Yahoo quote + {headline_count} Finnhub headlines.");
    Ok(Focus {
        ticker: ticker.to_string(),
        context,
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
    let mut prompt = String::from(
        "You are Rominals, a concise stock research assistant in a terminal. \
         Answer in plain text without markdown. Use the market data below when it \
         is relevant, say when data is missing instead of inventing numbers, and \
         do not give personalized financial advice.",
    );
    if let Some(focus) = focus {
        prompt.push_str(&format!(
            "\n\nCurrent focus: {}\n{}",
            focus.ticker, focus.context
        ));
    }
    prompt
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
        assert!(prompt.contains("Current focus: AAPL"));
        assert!(prompt.contains("Price: 200"));
        assert!(!system_prompt(None).contains("Current focus"));
    }
}
