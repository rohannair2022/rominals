//! Ask mode: a plain terminal chat with the local model. Focus a ticker with
//! `/ticker AAPL` (or mention `$AAPL` in a question) to give the model the
//! same facts about it as the dashboard's AI summary gets.

use crate::analysts;
use crate::api::finnhub::{FinnhubUpdate, fetch_finnhub_snapshot};
use crate::api::google_news::{self, Story};
use crate::api::mlx::{
    ChatMessage, chat_stream, ensure_llm_ready, is_generation_footer, shutdown_mlx_server,
};
use crate::api::net::Purpose;
use crate::api::yahoo::{CandleRange, fetch_daily_history, fetch_quote_snapshot};
use crate::facts::{self, Found};
use crate::forecast::Forecast;
use crate::guard::{ProseCheck, ProseStream, RULES, Sheet, unknown_numbers};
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

/// A focused stock with the facts that answers are checked against.
struct Loaded {
    focus: Focus,
    subject: String,
    sheet: Sheet,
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

fn load_focus(ticker: &str) -> Result<Loaded, Box<dyn Error>> {
    println!("Loading {ticker}...");
    let (subject, sheet) = load_sheet(ticker, false)?;
    let ids: Vec<usize> = (1..=sheet.facts.len()).collect();
    let missing: Vec<&str> = sheet
        .missing
        .iter()
        .map(|(_, what)| what.as_str())
        .collect();
    println!("Loaded {} facts about {ticker}.", ids.len());
    let focus = Focus {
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
    };
    Ok(Loaded {
        focus,
        subject,
        sheet,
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

fn set_focus(focus: &mut Option<Loaded>, ticker: &str) {
    match load_focus(ticker) {
        Ok(loaded) => *focus = Some(loaded),
        Err(err) => eprintln!("Could not load {ticker}: {err}"),
    }
}

/// Streams an answer to the screen. With a stock loaded, a sentence is shown
/// once it has been checked, and one that fails is replaced by the facts.
/// Returns what was shown, which is all that later questions build on.
fn answer(
    loaded: Option<&Loaded>,
    question: &str,
    asked: &str,
    ask: impl FnOnce(&mut dyn FnMut(&str)) -> Result<String, Box<dyn Error>>,
    show: &mut dyn FnMut(&str),
) -> Result<String, Box<dyn Error>> {
    let Some(loaded) = loaded else {
        return ask(show);
    };
    let mut checked = ProseStream::new(ProseCheck {
        sheet: &loaded.sheet,
        subject: &loaded.subject,
        also: asked,
    });
    let mut thinking = false;
    ask(&mut |chunk| {
        if chunk.starts_with("<think>") {
            thinking = true;
        }
        if thinking {
            thinking = !chunk.contains("</think>");
        } else if !is_generation_footer(chunk) {
            show(&checked.push(chunk));
        }
    })?;
    show(&checked.finish());
    let mut said = checked.kept.trim_end().to_string();
    if let Some(note) = checked.note(question) {
        show(&format!("\n{note}"));
        said = format!("{said}\n{}", note.lines().last().unwrap_or_default());
    }
    Ok(said.trim().to_string())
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

    let mut loaded: Option<Loaded> = None;
    if let Some(ticker) = initial_ticker {
        set_focus(&mut loaded, &ticker);
    }
    let mut history: Vec<ChatMessage> = Vec::new();
    let stdin = io::stdin();
    let mut line = String::new();

    loop {
        let focus = loaded.as_ref().map(|loaded| &loaded.focus);
        let label = focus.map_or("-", |focus| focus.ticker.as_str());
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
                Some(ticker) => set_focus(&mut loaded, &ticker),
                None => println!("Usage: /ticker SYMBOL"),
            }
            continue;
        }
        if input.starts_with('/') {
            println!("Unknown command. {HELP}");
            continue;
        }

        if let Some(ticker) = mentioned_ticker(input)
            && focus.map(|focus| focus.ticker.as_str()) != Some(ticker.as_str())
        {
            set_focus(&mut loaded, &ticker);
        }

        let focus = loaded.as_ref().map(|loaded| &loaded.focus);
        let mut messages = vec![ChatMessage::system(system_prompt(focus))];
        let keep_from = history.len().saturating_sub(HISTORY_TURNS * 2);
        messages.extend(history[keep_from..].iter().cloned());
        messages.push(ChatMessage::user(input));

        println!();
        let asked: Vec<&str> = messages[1..]
            .iter()
            .filter(|message| message.role == "user")
            .map(|message| message.content.as_str())
            .collect();
        let asked = asked.join("\n");
        let result = answer(
            loaded.as_ref(),
            input,
            &asked,
            |on_chunk| chat_stream(Purpose::User, &messages, ASK_MAX_TOKENS, on_chunk),
            &mut |text| {
                print!("{text}");
                let _ = io::stdout().flush();
            },
        );
        println!();
        match result {
            Ok(answer) => {
                let unchecked = unchecked_numbers(&answer, focus, &asked);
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

    #[test]
    fn a_wrong_sentence_is_replaced_by_the_facts_and_not_remembered() {
        use crate::guard::{Lean, Scope};
        let mut sheet = Sheet::default();
        let text = "Revenue grew 15.06% in the last 12 months".to_string();
        sheet.add(Scope::Micro, Lean::Good, "growth", text);
        let loaded = Loaded {
            focus: Focus {
                ticker: "AAPL".to_string(),
                context: String::new(),
            },
            subject: "AAPL (Apple Inc.)".to_string(),
            sheet,
        };
        let run = |loaded: Option<&Loaded>, chunks: &[&str]| {
            let mut shown = String::new();
            let said = answer(
                loaded,
                "How is revenue?",
                "How is revenue?",
                |on_chunk| {
                    chunks.iter().for_each(|chunk| on_chunk(chunk));
                    Ok(chunks.concat())
                },
                &mut |text| shown.push_str(text),
            );
            (said.unwrap(), shown)
        };
        let footer = "\n\n[9 tokens generated in 1.00s -- 9.0 tokens/sec]";
        let (said, shown) = run(Some(&loaded), &["Sales grew ", "15.06%.", footer]);
        assert_eq!(
            (said.as_str(), shown.as_str()),
            ("Sales grew 15.06%.", "Sales grew 15.06%.")
        );
        let (said, shown) = run(
            Some(&loaded),
            &["<think>\n", "99?", "\n</think>\n\n", "It grew 25%. Good."],
        );
        assert!(shown.contains("LEFT OUT: 1 sentence") && !shown.contains("99"));
        assert!(!shown.contains("It grew") && shown.contains("Good."));
        assert!(shown.ends_with("says: Revenue grew 15.06% in the last 12 months."));
        assert!(!said.contains("25") && said.contains("15.06%"));
        // Nothing to check against.
        assert_eq!(run(None, &["About 25%."]).1, "About 25%.");
    }
}
