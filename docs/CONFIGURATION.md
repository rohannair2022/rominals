# Configuration

Every Rominals setting is an environment variable. For the basics, start with
the [README](../README.md).

- **Windows, this terminal only:** `$env:NAME = "value"`
- **Windows, permanently:** `setx NAME "value"`, then open a new terminal
- **macOS and Linux:** `export NAME=value`

## General settings

| Variable | Purpose |
|---|---|
| `ROMINALS_FINNHUB_API_KEY` (or `FINNHUB_API_KEY`) | Enables Finnhub |
| `ROMINALS_FMP_API_KEY` (or `FMP_API_KEY`) | Optional [Financial Modeling Prep](https://financialmodelingprep.com) key, for [rates, sectors and price targets](#outlook-and-macro-data) and [analyst ratings](#analyst-ratings) |
| `ROMINALS_NINJAS_API_KEY` | Optional [API Ninjas](https://api-ninjas.com) key, for the Radar tab and [four panels per stock](#api-ninjas-data) |
| `ROMINALS_MASSIVE_API_KEY` | Optional [Massive](https://massive.com) key, for the [whole-market screener, short sales and news sentiment](#massive-data) |
| `ROMINALS_GOOGLE_NEWS` | `off` turns off the Google News searches behind Market Movers |
| `ROMINALS_THEME` | Colours: `dark` (default), `colour-blind` (blue and orange), `light` or `none`. `NO_COLOR` also gives `none`. `THEME` in the `Ctrl+P` line switches while running |
| `ROMINALS_COMP_TICKER` | Optional ticker whose 3-month change the AI summary compares each stock with |
| `ROMINALS_LLM_BACKEND` | `ollama`, `mlx`, `llamacpp` or `openai` (see [AI backends](#ai-backends)) |
| `ROMINALS_LLM_MODEL` | Model name. Defaults: `qwen2.5:3b` (Ollama), `mlx-community/Qwen3.5-4B-MLX-4bit` (MLX) |
| `ROMINALS_LLM_BASE_URL` | Server URL. Defaults: `OLLAMA_HOST` or `http://127.0.0.1:11434` (Ollama), `http://127.0.0.1:8712` (MLX), `http://127.0.0.1:8080` (llamacpp), `http://127.0.0.1:1234` (openai) |
| `ROMINALS_LLM_API_KEY` | Optional bearer token for the `openai` backend |
| `ROMINALS_OLLAMA_BIN` | Path to `ollama.exe` if it isn't on `PATH` |
| `ROMINALS_LLM_PARALLEL_WORKERS` | Analysis worker threads, default `2` (there are two sections) |
| `ROMINALS_LLM_MAX_CONCURRENT` | Most generation requests in flight at once, default `4` |
| `ROMINALS_LLAMA_MODEL_PATH`, `ROMINALS_LLAMA_SERVER_ARGS`, `ROMINALS_LLAMA_SERVER_BIN` | llama.cpp backend: GGUF file, extra `llama-server` flags, path to `llama-server.exe` |
| `ROMINALS_LLAMA_INSTANCES` | llama.cpp servers the dashboard runs, `1` (default) or `2` |
| `ROMINALS_LLM_MAX_TOKENS` | Longest answer in tokens, default `600` |
| `ROMINALS_LLM_TEMPERATURE` | Default `0.2` |
| `ROMINALS_LLM_ENABLE_THINKING` | Let the model reason before answering, default `false` |
| `ROMINALS_MLX_PYTHON_BIN`, `ROMINALS_MLX_SERVER_PORT` | MLX backend: Python to use, and server port (default `8712`) |

The older `ROMINALS_MLX_*` names still work. `ROMINALS_MLX_MODEL` applies only
to the MLX backend, because other backends can't load MLX-format models.

## AI backends

All four backends use the same OpenAI-style streaming API. Pick one with
`ROMINALS_LLM_BACKEND`:

| Backend | Default on | What Rominals does |
|---|---|---|
| `ollama` | Windows, Linux, Intel Macs | Uses a running Ollama server, or starts `ollama serve` and stops it on exit |
| `mlx` | Apple Silicon Macs | Starts `python3 -m mlx_lm.server` and stops it on exit |
| `llamacpp` | (never) | Uses a `llama-server` already serving at the URL, or starts one on `ROMINALS_LLAMA_MODEL_PATH` and stops it on exit |
| `openai` | (never) | Connects to an OpenAI-compatible server you already started, such as LM Studio (`http://127.0.0.1:1234`) |

A server that Rominals starts runs only while Rominals does. On Windows it is
also placed in a job object, so it stops even if the terminal window is closed
or the process is killed. Its output goes to `%TEMP%\rominals-<backend>.log`.
A server you started yourself is reused and left running.

### llama.cpp with a local GGUF (Windows)

```powershell
winget install ggml.llamacpp
setx ROMINALS_LLM_BACKEND llamacpp
setx ROMINALS_LLM_BASE_URL http://127.0.0.1:8080/v1
setx ROMINALS_LLM_MODEL Qwen3.5-4B-Q4_K_M
setx ROMINALS_LLAMA_MODEL_PATH "%USERPROFILE%\models\Qwen3.5-4B-Q4_K_M.gguf"
setx ROMINALS_LLM_MAX_CONCURRENT 4
```

`ROMINALS_LLAMA_SERVER_ARGS` defaults to
`-ngl 99 -c 32768 -np 4 --reasoning-budget 0` (all layers on the GPU, 4
parallel slots of 8192 tokens each, thinking off). Keep `-np` at or above
`ROMINALS_LLM_MAX_CONCURRENT`.

One `llama-server` runs the macro and micro workers in parallel. On a GPU with
well over 8 GB, `ROMINALS_LLAMA_INSTANCES=2` gives each worker its own server
(ports 8080 and 8081); halve `-c` and `-np` in `ROMINALS_LLAMA_SERVER_ARGS` too.
The first request after a start is slow while the Vulkan build compiles shaders.

## Alerts

Alerts run in the background whenever the dashboard is open, once
`ROMINALS_WHATSAPP_GROUP_JID` is set, and stop when it closes. The bottom line
shows `ALERTS on`, or what they are waiting for, such as Docker; they try again
every minute. `ROMINALS_ALERTS=off` turns this off. `cargo run --release --
alerts` still runs them without the dashboard.

| Score | Meaning |
|---|---|
| 9-10 | Changes the outlook for the whole AI trade |
| 7-8 | Clearly changes demand, supply, funding or rules for a key part of it |
| 4-6 | Real AI news with a limited effect |
| 0-3 | No real link to AI spending |

The scale, companies and sectors are in
`backend_rominals/src/alerts/significance.rs`. To see how it scores today's
news without sending anything:
`cargo test --release live_scores -- --ignored --nocapture`.

- Opinion, stock tips and price recaps are never sent, whatever they score.
- Nor is a story whose reason names a company, place or number that the story
  doesn't: a score that rests on something made up doesn't count.
- A story that was already sent is skipped when another publisher runs it.
- The first run records the existing stories without sending, so only news
  that arrives afterwards can alert. Handled story ids are kept in
  `alerts-seen.json`, so restarts never re-send. It is in
  `%LOCALAPPDATA%\rominals` on Windows and `~/.local/state/rominals` elsewhere
  (or under `XDG_STATE_HOME`);
  `ROMINALS_STATE_DIR` changes the folder.
- Stories older than `ROMINALS_ALERTS_MAX_AGE_HOURS` (default 6) are skipped.
- A send is retried only if the OpenClaw CLI could not start. Once it has
  started, a timeout or error is logged and not retried, to avoid duplicate
  posts. Every score and send is logged to `alerts.log` in the same folder.

| Variable | Purpose |
|---|---|
| `ROMINALS_ALERTS` | `off` stops the dashboard from sending alerts in the background |
| `ROMINALS_WHATSAPP_GROUP_JID` | Target group ID, ending in `@g.us` (an invite link is not the ID). Find it with `openclaw directory groups list --channel whatsapp --json` |
| `ROMINALS_OPENCLAW_CONTAINER` | Docker container running the OpenClaw gateway, e.g. `leetcode-openclaw`. Leave unset for a native `openclaw` install |
| `ROMINALS_OPENCLAW_BIN` | `openclaw` or `docker` executable; defaults to Docker Desktop's CLI when a container is set |
| `ROMINALS_ANALYST_ALERTS` | `off` keeps flagged [analyst buys](#analyst-ratings) on screen only |
| `ROMINALS_ALERTS_MIN_SCORE` | Lowest score that is sent, `1` to `10`, default `7` |
| `ROMINALS_ALERTS_WATCHLIST` | Comma-separated tickers for company news, e.g. `AAPL,MSFT,NVDA` |
| `ROMINALS_ALERTS_MARKET_NEWS` | Watch general market news, default `true` |
| `ROMINALS_ALERTS_INTERVAL_MINUTES` | Poll interval, default `5` |
| `ROMINALS_ALERTS_MAX_AGE_HOURS` | Skip stories older than this, default `6` |
| `ROMINALS_STATE_DIR` | Folder for `news.db`, `alerts-seen.json` and the logs |
| `ROMINALS_ALERTS_DRY_RUN` | `1` to run OpenClaw with `--dry-run` (nothing is sent). A value that can't be read, such as `ture`, also holds messages back |

Alerts need `ROMINALS_FINNHUB_API_KEY`, the OpenClaw gateway running with
WhatsApp linked, and the linked account to be a member of the group.

## Watchlist and move alerts

Type a ticker and press `+` to follow it; `+` alone adds the stock on screen.
`Ctrl+L` opens the list: `↑`/`↓` select, `Enter` opens a stock, `Delete`
removes it. It holds up to 30 stocks and is saved in `watchlist.txt` in the
state folder. Until you save one, it starts from `ROMINALS_ALERTS_WATCHLIST`.
The Overview shows the biggest movers under the company data.

Quotes are checked every 30 seconds. These count as a massive move:

| Signal | When |
|---|---|
| Day move | Three times the stock's usual daily move, and again at six times, nine times and so on |
| Fast move | 60% of that within 15 minutes |
| New 52-week high or low | Only on a day with at least half of that move |
| RSI (2-minute candles) at 80 or above, or 20 or below | Only on a day with at least half of that move |

The usual move comes from up to five years of daily prices (see
[daily statistics](#daily-statistics)) and is worked out once per trading day.
The day limit is never under 2% or over 20%. Stocks with less than about six
months of history use 5%. `ROMINALS_MOVE_PERCENT` sets one fixed limit for
every stock instead, and the others change with it. Each
signal is reported once a day, and the smaller ones not within an hour of the
stock's last report.

A move beeps, shows a `Ctrl+L` button in the red bar and goes to the WhatsApp
group, under the same conditions as other [alerts](#alerts). Stocks that moved
together share one message. Moves found while the market is closed are shown but
not sent. If Docker is closed, a move waits up to 30 minutes and is then
dropped. The `alerts` command watches the same list.

**The reason** comes from Finnhub, Google News and the saved feeds, from the
last close up to now. The model scores each story by itself, and one is only
used if it reports something new, scores high, points the same way as the price
and gives a reason that is in the story. It is a likely
reason, not a proven one. Without a good match it says so, and looks again
every 10 minutes for two hours. The S&P 500 and Nasdaq are shown too, since
they are often the reason.

**Funds:** SOXL and TQQQ aim for three times their index's move. Their usual move
already includes that; a fixed limit is made three times as wide. Moves of SOXL,
TQQQ, DRAM and CHPX are explained by whichever of their main holdings moved the
same way, at least as much as the index, and by the news on the three biggest
of those. Holdings change, so check the list at the top of
`backend_rominals/src/api/funds.rs` now and then. Other funds are treated
like stocks.

Quotes cover regular trading hours, so a jump after hours is reported at the
next open.

| Variable | Purpose |
|---|---|
| `ROMINALS_MOVE_PERCENT` | Fixed day move that counts as massive, `1` to `50`. Unset: three times the stock's usual move |
| `ROMINALS_MOVE_ALERTS` | `off` keeps moves on screen but out of WhatsApp |

### News on the chart

Moves that stand out on the price chart get a number, and the likely reason is
listed under the chart. A move has to be at least three times the usual candle,
and 0.8% (day), 1.5% (week), 2.5% (month) or 4% (year). Up to five are looked
into, and only those with a convincing story are marked. There are none on the
`ALL` range, because the news does not go back that far. The notes need a
window tall enough to fit them.

## RSS feeds

`feeds.txt` in the repo root lists RSS and Atom feeds, one URL per line, with
`#` for comments. The dashboard shows their stories in Market News, with source
and age, before and after a ticker is loaded. Alerts mode scores the new ones
like Finnhub's. Only the headline, summary and link in the feed are used.

- The `data.sec.gov` line brings the SEC filings of 35 companies in the AI trade
  into Market News, from the last 90 days: 8-K, 10-K, 10-Q, 6-K, 20-F, share
  offerings, mergers and stakes above 5%. Other companies' filings are not
  shown. `{AI}` stands for each company; the list and the forms are at the top
  of `backend_rominals/src/api/edgar.rs`.
- Every feed is asked every 5 minutes, up to 8 sites at a time and one feed at
  a time per site. A failing feed is logged (`feeds.log`, or `alerts.log` in
  alerts mode) and the others carry on.
- After a 403 or 429 the whole site is left alone for 15 minutes, then twice as
  long each time, up to a day, or for as long as it asks.
- Stories are saved in `news.db` in the state folder, so a restart doesn't
  report them again. The dashboard and alerts share it, and each feed is
  fetched by only one of them.
- If Rominals is closed in the middle of a check, the feeds it hadn't finished
  are due again after about a minute.
- Stories from blocked sites, such as Seeking Alpha, Investing.com, Motley Fool
  and MarketWatch, are dropped, also when Google News or Finnhub
  carries them. The list is at the top of `backend_rominals/src/api/news.rs`.
- Only finance stories are kept from Fortune, Bloomberg, the New York Times, the
  Guardian, CNBC and Google's business page. Films, sport, travel and the like
  are dropped, going by the headline, summary and link. The word lists are in
  `backend_rominals/src/api/finance.rs`. `check-feeds` counts every story.
- Repeats are dropped by link, without `utm_*`, `.tsrc`, `tsrc`, `mod` and
  `oc`, and by near-identical headline within 24 hours.
- The very first run saves everything but has the model score only the 20 newest
  stories, and never sends those. A feed added later starts with its next story.
- If `ROMINALS_ALERTS_WATCHLIST` is set, it replaces the tickers in the Yahoo
  Finance feed. `ROMINALS_GOOGLE_NEWS=off` also turns off the Google feeds, and
  `ROMINALS_ALERTS_MARKET_NEWS=off` turns all feeds off in alerts mode.

`cargo run --release -- check-feeds` asks every feed once and prints OK or FAIL,
the number of items and the newest headline. It saves nothing.

| Variable | Purpose |
|---|---|
| `ROMINALS_CONTACT_EMAIL` | Contact address in the User-Agent, sent to every feed's site. The SEC asks for one |
| `ROMINALS_USER_AGENT` | Replaces the whole User-Agent |
| `ROMINALS_FEEDS_INTERVAL_SECONDS` | Poll interval, default `300`, at least `60` |
| `ROMINALS_FEEDS_FILE` | Path to the feed list, if it isn't `feeds.txt` in the repo |

## Market Movers

Each ticker load also searches Google News (RSS) for the company and 30 topics,
mostly on the AI trade: chips, spending, export curbs, optics, memory, servers,
cloud, power, AI labs and more, plus the Fed, tariffs, oil, credit, earnings,
deals, big tech, Washington, jobs, China and banks. Stories must come from a listed publisher in the last 48 hours; stock tips and repeats
are dropped. The local model then [judges each one](#how-the-ai-is-kept-to-the-data),
and the major ones appear in the Market Movers section one by one as they are
judged. The strongest 12 go into the AI summary with their judgement.

For SOXL, TQQQ, DRAM and CHPX the main holdings are searched too, and the model is
told what the fund holds. In every topic, stories that name the stock on screen,
or a fund's holding, are judged first.

While a ticker is open, Rominals checks for new stories every minute: the
company plus five topics in turn, so each topic comes round about every six
minutes. Stories are listed newest first in your local time. New ones are
marked `NEW`, and a `Ctrl+N` button appears in the red bar until you open them. If Google starts refusing, checks pause for 15
minutes. Topics, publishers and rules are at the top of
`backend_rominals/src/api/google_news.rs`.

Market News combines Finnhub's general news with the newest Google News stories
from the same topic searches, without repeats; those say `via Google News`.
Company News is Finnhub only. Finnhub is also checked every minute, and new
stories are marked `NEW` for five minutes.

Google's `robots.txt` disallows automated access to this feed, and Google may
block it. Searches when loading a ticker are cached for 15 minutes.
Rominals works without them: set `ROMINALS_GOOGLE_NEWS=off` to turn them off.

## How the AI is kept to the data

The model is small and makes things up when it can, so code decides what it may
say, and checks what it said.

**Facts.** `facts.rs` turns everything loaded about a stock into about 45 short,
numbered facts: price, chart, targets, ratings, valuation, growth, margins, debt,
earnings, cash flow, insiders, short interest, Congress trades, holders, layoffs,
filings, rates, prices, jobs, sectors and headlines. Each is marked good, bad or
neutral by fixed rules, such as a price of 35 times earnings or more being bad.
They are rules of thumb, not advice.

**Answers.** The model may only pick from these facts, under fixed headings such
as `WHAT'S GOOD` and `WHAT'S WRONG`, and has to cite the facts behind each point.
`guard.rs` leaves out a point when

- it cites no fact, or one it doesn't use;
- it has a number that isn't in the facts it cites, or a name in none of them;
- it puts a bad fact under `WHAT'S GOOD`, or the other way round.

`LEFT OUT` counts those points. The words in brackets are the source of each
point, and `NOT KNOWN` lists the data that could not be loaded.

**Headlines.** The model fills in a form with fixed choices: whether it is an
event, who acts, what it means for the stock, good, bad or unclear, and how big.
An answer outside the form is not used. Code then makes the effect unclear when
the reason has a name or number that isn't in the headline, when it is a guess
("could", "potentially"), or when an attack, war or disaster is called good news.

With llama.cpp the form is enforced while the model writes (a grammar). Other
backends only get it in the prompt, so more of their points are left out.

These checks can't tell whether a conclusion makes sense, only that it rests on
the data. On 60 made-up headlines in `tests/fixtures/headlines.tsv` the 4B model
gets 51 right and 1 the wrong way round. To try it, or to see all facts and
answers for a stock:

```
cargo test --release live_sentiment -- --ignored --nocapture
cargo test --release live_analysis -- --ignored --nocapture
```

`ROMINALS_TEST_TICKERS=AAPL,COIN` picks the stocks.

## Outlook and macro data

Two panels are also given to the AI:

- **Outlook** (per stock): the next earnings date with estimates, analyst
  ratings and valuation from Finnhub, and price targets from FMP. FMP's free
  plan has targets for some stocks only: NVDA, but not MU. Funds have none of these.
- **Macro Data** (the whole market): Treasury yields, CPI, the Fed funds rate,
  unemployment and sector performance, all from FMP.

### Price forecast

The AI Summary tab starts with where the price could be in 12 months. The AI
gets the same numbers.

- **ANALYSTS**: the average, lowest and highest price target from FMP. Its free
  plan leaves out many stocks. Those use the newest target of each firm in the
  [saved ratings](#analyst-ratings) of the last 90 days, marked `latest of 2
  firms, 90 days`. That is a sample and not a consensus, so it isn't used for
  AVERAGE and the AI may not count it for or against the stock.
- **FUNDAMENTALS**: Rominals' own estimate. It is a formula, not a guess by the
  AI model. It starts from a usual year (+7%) and adds part of the growth in
  earnings and sales that analysts expect over the next four reports, and part
  of the way back to the stock's usual P/E and P/S of the last three years. The
  range is the estimate give or take 1.28 times the stock's volatility over the
  last year. Around a plain 7% a year, a range that wide held 79% of the
  12-month outcomes of 63 large US stocks since 2018, but only 49% of those that
  started in the worst month. It was not measured around the estimate itself.
  Companies that failed or were bought are missing from that check, and its
  years overlap, so it covers only about eight separate years.
  Without enough price history for a range there is no estimate.
- **AVERAGE**: halfway between the two, when there are both and the first is a
  consensus.

**Our own estimate is not validated.** An earlier version of this page said it
was typically 15% off after a year, against 17% for assuming no change. That
test does not count: the formula was fitted on 2010-2025 and tested on
2018-2025, inside the same years; it was given the growth that really followed,
which nobody knew at the time; and it left out companies that have since
disappeared. Until it beats a plain 7% a year on data it has not seen, treat it
as an illustration, not a prediction.
Funds have no forecast.

### Analyst ratings

The Analysts tab (`Ctrl+B`) lists new ratings from Wall Street firms, with the
buys worth a look on top. It needs an FMP key.

Rominals makes one call an hour, day and night, shared by every copy that is
running. The calls take turns between FMP's newest ratings and its newest price
targets, and halves of the same story are joined. **The free plan gives only the
ten newest rows per call**, so on a busy morning many ratings are missed: treat
the list as a sample. A stock that isn't listed may still have been rated.

Ratings are kept in `news.db` for six months, starting from the first call. The
panel at the bottom shows all saved ones for the selected stock.

A buy is flagged at 3 points or more:

| Points | For |
|---|---|
| 3 | An upgrade to a buy |
| 2 | New coverage that starts with a buy |
| 2 | At least three firms saying buy within 30 days |
| 1 | A raised price target |
| 1 | A target 25% to 100% above the price |
| 1 | A large firm, such as Goldman Sachs or JP Morgan |
| 1 | A stock on your watchlist |
| -2 | Another firm downgraded it within 30 days |

Stocks under 5 dollars are never flagged. "Buy" includes Outperform, Overweight
and similar words. Upside is from the price when the rating was published.

Flagged buys less than a day old go to the WhatsApp group in one message, once
a day per stock at most. The first call sends nothing.

The points are a judgement, not a tested formula. In a check of 204 upgrades to
a buy on 14 large US stocks over five years, the stock beat SPY by 0.9% on
average in the next 5 trading days (standard error 0.5), against 0.1% from any
day, and did so 53% of the time. Those stocks were picked knowing they did well,
and costs are left out.

### API Ninjas data

A free key adds these panels to each US stock:

| Panel | What it shows |
|---|---|
| Short Sales | Shares sold short at the latest settlement date, the change since the one before, and the latest day's short volume. The AI summary reads this too |
| Congress | Up to 10 trades by House members and their families |
| Big Holders | The 25 largest holders in the latest quarterly 13F filings |
| Layoffs | Up to 25 notices the company and its subsidiaries gave to US states |

The Radar tab (`Ctrl+G`) covers the whole market: oil, gold, silver, Bitcoin, the
Fed's rate and mortgage rates; the newest IPOs and filings for one; Congress
trades; and layoffs of 200 workers or more.

Limits of the free plan:

- It is for personal, non-commercial use and asks for credit, which is why the
  panels say `API NINJAS`.
- Its data may not be stored, so nothing is saved and a stock is asked for again
  each time it is opened. Only the number of calls is kept, in `news.db`.
- It allows 3,000 calls a month and 100 an hour. Rominals stops at 100 in
  an hour. The month is only counted, from the 1st (UTC): the status line shows
  how many are left, and past 3,000 API Ninjas refuses calls itself. Opening a
  stock takes 5, or 3 with a Massive key, and the Radar 12.
  The Radar loads when it is opened, and again after three hours on screen.
- Congress trades appear 7 days after they were disclosed, and members have up
  to 45 days to disclose. The Senate isn't covered.
- Commodity prices are the last daily settlement, not live.

### Massive data

A free [Massive](https://massive.com) key (once Polygon.io) adds:

- **The whole market in the Screener** (`Ctrl+F`), which then opens on it; `←` and
  `→` switch to the watchlist. Every US-listed company share, with how many rose
  and, once the days for it are loaded, how many are above their averages. Funds, warrants and preferred shares are not in
  it. Stocks under $1, or with less than $1 million traded a day, are left out
  and counted.
- **Short Sales**: the last 12 FINRA reports as a trend, the share of the float
  that is sold short, and the latest daily short volume against its average. If
  Massive can't answer within 10 seconds, API Ninjas is asked instead.
- **News Sentiment**: the newest 100 stories about a stock, each marked positive,
  neutral or negative by a model at Massive, with its reason. Most come from
  opinion sites that Rominals keeps out of its other news, so they are counted
  apart. The AI summary and the alerts don't use this panel.

How it works within the free plan:

- It allows 5 calls a minute. All copies of Rominals share them. Filling the
  screener uses 4, or 2 while stocks are being opened, so a panel can
  take a moment when several stocks are opened in a row.
- Nothing is loaded until the Screener is opened, and then only the trading days
  that the filter and the order need, newest first, one call each: 21 for most,
  50 or 200 for an average, 120 for `RSI`, 253 for `YEAR` or `HIGH`. That is about
  6 minutes for 21 days and an hour for 253, once; after that it is one call a
  day. It goes on in the background while the dashboard is open.
- The other figures of the rows on screen come from Yahoo, when the list stands
  still for a moment. They are cut to the same day, and left out if the price is
  not the same. Filters and the order never use them, as what matches can't
  depend on what was looked at.
- Prices are up to the last finished day before today. They are adjusted for
  splits, not dividends.
- Everything is kept in `market.db`, up to some 60 MB, next to `news.db`. It can be
  deleted, and is then loaded again.
- The data is for personal use and may not be passed on, so none of it goes into
  the WhatsApp alerts.

### FMP calls

FMP's free plan allows 250 calls a day. Answers are saved in `news.db` and
shared by every stock and restart: yields for 6 hours, sectors for 12, the
economy and price targets for a day, and "not in the free plan" for 30 days.
That is about a dozen calls a day, plus one for each stock opened and 24 for
analyst ratings.

The status line shows the calls left, such as `FMP 227/250 calls left`. It
counts the calls Rominals made in the last 24 hours, so calls made with the
same key elsewhere are not included. At zero no calls are made, and saved
answers are shown instead.

## Dashboard keys

| Key | Action |
|---|---|
| Type a ticker, then `Enter` | Load a stock and run the AI analysis |
| `Ctrl+R` | Refresh the current stock and rerun the analysis |
| `Ctrl+T` | Switch between the Overview and the full AI Summary |
| `Ctrl+S` | Open or close the Technical tab |
| `Ctrl+G` | Open or close the Radar tab |
| `Ctrl+B` | Open or close the Analysts tab. `↑`/`↓` select, `Enter` opens the stock |
| `Tab` / `Shift+Tab`, `←` / `→`, `[` / `]` | Next or previous section |
| `1`-`9` | Jump to one of the first nine sections |
| `Ctrl+D` / `W` / `M` / `Y` / `A` | Chart range: day, week, month, year, all |
| `Ctrl+E` | Chart indicators: EMA 9 and 21, Bollinger Bands (20, 2), a Kalman line, or off. RSI (14) and MACD (12, 26, 9) are shown with all of them. The Kalman line is about as quick as EMA 9, but gives less weight to candles with long wicks. All are worked out from the candles on screen |
| `Ctrl+N` | Open new Market Movers stories |
| `Ctrl+P` | Find a command, a stock or both: `AAPL TA`. Also where trades and theses are written down |
| `Space` after a ticker | The same, with the ticker filled in |
| `?` | Every key, from the same table the program uses |
| `=` | What each number on the tab is: how it is worked out, its source, its age and how far to trust it |
| `<` / `>` | The stock before or after this one |
| `Ctrl+O` | Open or close the Portfolio tab |
| `Ctrl+K` | Open or close the Journal tab |
| `Ctrl+X` | Open or close the Evidence tab |
| `Ctrl+U` | Open or close the Valuation tab: what the price needs, three cases and what was assumed. Read from the SEC's `companyfacts`, kept a day in the state folder; US companies in the app's list only |
| `Ctrl+F` | Open or close the Screener. `←` and `→` switch between the watchlist and [the whole market](#massive-data). `SCREEN RSI < 40 MONTH > 5` in the `Ctrl+P` line filters it, `SCREEN MARKET VOL > 3 SORT DAY` does so for the whole market, and `SCREEN ALL` shows every stock. `TRADED` is the millions of dollars traded a day |
| `Ctrl+L` | Open or close the watchlist |
| `+` | Add the typed ticker, or the stock on screen, to the watchlist |
| `Delete` | Remove the selected stock, on the watchlist |
| `↑` / `↓`, `PageUp` / `PageDown`, `Home` | Scroll |
| `Esc`, `Ctrl+C` or `Ctrl+Q` | Quit |

### Overview

The main screen shows the chart, technicals, Wall Street buys, AI summary,
company data and watchlist together. It is made for a maximized window, about
190 columns by 40 rows or more. Smaller windows leave panels out, and each is
still on its own tab.

While the market is open, the right end of the day chart is live: the prices of
the last 60 seconds, on the same scale as the candles. When the price moves at
least 0.3% in five minutes, and three times as much as it usually does that day,
the live part takes a third of the chart and a `BIG MOVE` label appears. The
price is checked every two seconds. Coloured dashed lines mark the previous
close and the nearest levels from the technical analysis, if they are in view.

### Portfolio and Journal

Both are written in the `Ctrl+P` line and kept in `news.db` on this computer.
Rominals can't place orders: it only records what you type.

- `BUY 10 AAPL 190.50` or `SELL 5 RY.TO 151 FEE 9.99 2026-12-01`. The currency is
  CAD for Canadian tickers and USD otherwise, unless one is given (`SHOP 100 CAD`).
- `THESIS AAPL services keep growing | BY earnings 2027-01-28 | WRONG services under 5%`.
  The `WRONG` part is required. `CLOSE AAPL what happened` ends it; it can't be edited.

Cost is the average cost, fees included. Totals are in CAD and USD, with each
trade at its own day's exchange rate. The time-weighted return ignores when money
was added and is compared with SPY over the same days; the money-weighted return
includes it. Neither includes dividends. A missing price leaves a total empty.
If a price doesn't fit that day's prices on Yahoo, for example after a split, the
tab says so.

### Technical analysis

Loading a ticker also fills the Technical tab (`Ctrl+S`), for long trades held
about five trading days. It uses up to three years of finished daily candles,
adjusted for splits but not dividends, so today's prices count only once
Yahoo's day is over (around midnight, New York time, for US stocks). If the
data is stale or has impossible prices, it says so and shows nothing else.

- **SETUP**: the price fell below the prior week's low, then closed back above
  it in the same week, within the last five days. Entry is that close, the stop
  is the low of the dip minus half the ATR, and the target is the nearest
  resistance above: a zone, the prior week's high or the 52-week high. Under
  2:1 reward to risk it is rejected. It ends when the stop or target is hit.
  The tab then reads `TECHNICAL (SETUP)`. `NONE` is the usual result.
- **CHART**: `STRONG`, `MIXED` or `WEAK`. It adds up the trend, swings, strength
  against SPY, MACD, volume and nearby levels, with the three strongest reasons
  and the best argument against it. It describes the chart; it did not predict
  the next 5 days (see [Evidence](#evidence)). `CHANGES AT` is the price at
  which the description no longer holds.
- **TREND**: `UP` when the close is above the 50-day average and that is above
  the 200-day; `DOWN` when both are the other way round.
- **SUPPORT** and **RESISTANCE**: prices where at least two swing highs or lows
  of the last year lie within half an ATR. A swing counts only after three more
  days have closed.
- **EARNINGS**: from Finnhub. A report within seven days becomes the main risk
  of a setup; `unverified` means none is listed.
- **IN WORDS**: the local model's summary. Every number in it must be in the
  facts, or it is asked once more and then marked `UNVERIFIED`. The check can't
  tell whether a number was used for the right thing, so trust the figures above
  it over the text.

On terminals at least 110 columns wide, a chart of the last 60 days shows up to
six labelled levels.

Replayed over 63 large US stocks from 2015 to 2026, bought at the next open and
with 0.1% costs, the setup came up 958 times. 43% made money, and the average
gain was 0.045 times the risk above random entries of the same shape (standard
error 0.055): no edge. An earlier test on 30 stocks had found 0.29 times the
risk; that did not repeat.

### Evidence

`Ctrl+X` lists every signal with its grade, how large its effect was, the error
and the number of cases. The grade also stands beside the signal wherever it is
shown.

- `SUPPORTED`: at least 3 standard errors in the promised direction, in both
  halves of the years and after costs. No signal has this grade.
- `WEAK`: at least 2 standard errors; or, for the price range, right on average
  but not in every year.
- `NO EDGE`: the difference from any other day was too small to tell from luck.
- `UNTESTED`: not measured. Signals on 2-minute candles are in this group.

The stocks were picked in 2026 and all still trade, so failed companies are
missing. To repeat it, save Yahoo's daily prices as `<TICKER>.json` in a folder:
`EVAL_DATA=<folder> cargo test --release eval_ -- --ignored --nocapture`.

### TA verdict

The line under the indicator values sums them up. `GOOD`: EMA 9 is above EMA 21,
MACD is above its signal line and RSI is under 70. `BAD`: both are below and RSI
is over 30. Anything else is `MIXED`. The day chart uses finished
2-minute candles and the year chart daily ones, like entry setups; the other
ranges use the candles on screen.

It describes the chart and does not predict the next move. On a month of
2-minute prices for 12 US tickers, `GOOD` was not followed by better half hours
than `BAD`.

### Daily statistics

The `DAILY` line under the verdict uses up to five years of finished daily
candles, whatever range is on screen. The AI gets all but the last item too.

| Shown | Meaning | Method |
|---|---|---|
| `±1.8% usual` | Size of a usual move for the next day | GARCH(1,1) |
| `CALM 92% sure` | Whether the stock is in its calm or its volatile regime | Two-state hidden Markov model |
| `5D 181.00-205.50 about 9 in 10` | Where 9 of 10 simulated prices end, 5 trading days after the last close | Monte Carlo, 5,000 paths |
| `AFTER GOOD up 53% (any day 52%, no edge)` | How often the day after the current daily verdict closed higher | Bayes, starting from the rate for any day |

They describe the size of moves, not their direction. Replayed over 63 stocks
since 2015, the 5-day range held 89% of the time, but only about 85% in 2018,
2020 and 2022. News such as earnings can break any of them. To repeat it:
`cargo test --release quant_backtest -- --ignored --nocapture`.

### Entry setups

A `TA ENTRY SETUP` note in the menu bar and one beep mean that MACD has just crossed
above its signal line while EMA 9 is above EMA 21, the price is above EMA 9 and
RSI is from 40 to 70. It uses finished 2-minute candles on the day chart (from
about 70 minutes after the open) and daily candles on the year chart; the other
ranges have none. It goes away after five candles, or sooner if the trend turns.
A stock beeps at most once every 10 minutes.

It is a prompt to look, not advice. On a month of prices for 12 US tickers
it came up about twice a day per stock, and prices half an hour later were no
better than after a random moment.
