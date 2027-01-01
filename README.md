# Rominals

[![Rust CI](https://github.com/rohannair2022/rominals/actions/workflows/ci.yml/badge.svg)](https://github.com/rohannair2022/rominals/actions/workflows/ci.yml)

A mini Bloomberg-style stock terminal for your own computer, written in Rust.
Type a ticker to get its price, charts, news, filings, valuation and technicals,
plus a summary from an AI model that runs locally.

![Overview of AAPL: price chart, technicals, company data, news, analyst ratings, AI summary and watchlist](docs/images/dashboard-aapl.png)

**[Quick start](#quick-start)** · **[Features](#features)** · **[Keys](#keys)** · **[Alerts](#whatsapp-alerts)** · **[Docs](#docs)**

## Why Rominals

- **Local AI that has to cite its facts.** Points that don't match the data are
  left out, and the app says how many.
- **Honest signals.** Each signal shows how it tested. Most have no edge, and
  the app says so.
- **Your data stays with you.** Trades and notes are saved on your computer.
  Rominals can't place orders.

## Features

| Tab | Key | What you get |
|---|---|---|
| **Overview** | | Chart, technicals, ratings, AI summary, watchlist and 20 data panels on one screen |
| **AI Summary** | `Ctrl+T` | What is good and wrong about the stock, and a 12-month price estimate |
| **Technical** | `Ctrl+S` | Trend, momentum, support and resistance, and a swing setup with entry, stop and target |
| **Valuation** | `Ctrl+U` | The growth today's price needs, bear, base and bull cases, and quality scores, from SEC accounts (US companies) |
| **Screener** | `Ctrl+F` | Filters for your watchlist or every US-listed company |
| **Portfolio** | `Ctrl+O` | Positions, gains, returns against SPY, risk and stress tests |
| **Journal** | `Ctrl+K` | Why you own a stock, and what would prove you wrong |
| **Analysts** | `Ctrl+B` | New Wall Street ratings, with the interesting buys flagged |
| **Radar** | `Ctrl+G` | Commodities, rates, new listings, Congress trades and large layoffs |
| **Watchlist** | `Ctrl+L` | Up to 30 stocks, with the likely news behind big moves |
| **Evidence** | `Ctrl+X` | How each signal did on 63 US stocks, 2015 to 2026 |

### AI Summary

The model may only use numbered facts that the app has loaded, and code checks
every point against them. The price estimate is a formula, not the model's guess,
and it is not validated.
[How the AI is kept to the data](docs/CONFIGURATION.md#how-the-ai-is-kept-to-the-data)

![AI Summary of AAPL: 12-month estimate, summary, and macro and micro outlooks with sources](docs/images/ai-summary-aapl.png)

### Technical

Every number is calculated from finished daily candles; the model only puts them
into words. [The rules](docs/CONFIGURATION.md#technical-analysis)

![Technical tab for AAPL: setup, trend, levels and a daily chart](docs/images/technical-aapl.png)

### Valuation

![Valuation tab for AAPL: what the price needs, three cases, multiples and quality scores](docs/images/valuation-aapl.png)

### Portfolio

Record trades in the `Ctrl+P` line, such as `BUY 10 AAPL 190.50`. The trades below
are made up. [How returns are worked out](docs/CONFIGURATION.md#portfolio-and-journal)

![Portfolio tab with made-up trades: positions, returns against SPY, and risk](docs/images/portfolio-demo.png)

### Screener

Filter in the `Ctrl+P` line, such as `SCREEN RSI < 40 MONTH > 5`. `←` and `→`
switch between your watchlist and the whole market.

![Screener showing a watchlist of eight stocks](docs/images/screener-watchlist.png)

### Evidence

![Evidence tab: most signals are graded NO EDGE](docs/images/evidence.png)

## Quick start

### 1. Get the keys

| Key | Needed? | Adds |
|---|---|---|
| [Finnhub](https://finnhub.io) | Yes | Company data, news and earnings |
| [Financial Modeling Prep](https://financialmodelingprep.com) | Optional | Rates, sectors, price targets and analyst ratings |
| [API Ninjas](https://api-ninjas.com) | Optional | Radar, Congress trades, big holders and layoffs |
| [Massive](https://massive.com) | Optional | Whole-market screener, short sale trends and news sentiment |

All four have a free plan.

### 2. Install

**Windows** (the script installs Rust, Ollama and the AI model if missing):

```powershell
git clone https://github.com/rohannair2022/rominals
cd rominals
powershell -ExecutionPolicy Bypass -File scripts\setup-windows.ps1
setx ROMINALS_FINNHUB_API_KEY "your_key"
setx ROMINALS_FMP_API_KEY "your_key"      # optional
setx ROMINALS_NINJAS_API_KEY "your_key"   # optional
setx ROMINALS_MASSIVE_API_KEY "your_key"  # optional
```

Then open a new terminal in the `rominals` folder.

**macOS and Linux** (install [Rust](https://rustup.rs) first):

```bash
git clone https://github.com/rohannair2022/rominals
cd rominals
python3 -m pip install mlx-lm    # Apple Silicon Macs
ollama pull qwen2.5:3b           # Linux and Intel Macs, needs Ollama
export ROMINALS_FINNHUB_API_KEY="your_key"
export ROMINALS_FMP_API_KEY="your_key"      # optional
export ROMINALS_NINJAS_API_KEY="your_key"   # optional
export ROMINALS_MASSIVE_API_KEY="your_key"  # optional
```

llama.cpp, LM Studio and other OpenAI-compatible servers
[work too](docs/CONFIGURATION.md#ai-backends).

### 3. Run

```bash
cd backend_rominals
cargo run --release -- AAPL         # dashboard
cargo run --release -- ask AAPL     # chat with the AI about a stock
cargo run --release -- alerts       # WhatsApp alerts without the dashboard
cargo run --release -- check-feeds  # test every RSS feed in feeds.txt
```

On Windows, `scripts\rominals-terminal.ps1` opens the dashboard in its own
black-and-amber window, as in the pictures. Maximize the window to see every
panel.

## Keys

The tab keys are [in the table above](#features). The rest you need most:

| Key | Action |
|---|---|
| Ticker, then `Enter` | Load a stock |
| `Ctrl+P` | Find any command or stock, such as `AAPL TA` |
| `?` | Show every key |
| `=` | Explain the numbers on screen: method, source, age and trust |
| `Ctrl+D` / `W` / `M` / `Y` / `A` | Chart range: day, week, month, year, all |
| `Ctrl+E` | Change the chart indicators |
| `Tab` or `1`-`9` | Choose a data panel |
| `+` | Add the stock to the watchlist |
| `Ctrl+R` | Refresh |
| `Esc` | Quit |

[All keys](docs/CONFIGURATION.md#dashboard-keys)

## WhatsApp alerts

Optional. While the dashboard is open, it can send important AI news, big
watchlist moves and flagged analyst buys to a WhatsApp group. This needs
[OpenClaw](https://docs.openclaw.ai/) linked to WhatsApp; see
[alert settings](docs/CONFIGURATION.md#alerts).

## Docs

- [Configuration](docs/CONFIGURATION.md): settings, AI backends, data sources,
  methods and keys
- [Architecture](docs/ARCHITECTURE.md): how it works inside

## Good to know

- Rominals is for research and learning, not financial advice. The model is
  small and can be wrong, so check anything that matters.
- Free data plans have limits, and some are for personal use only. See
  [API Ninjas](docs/CONFIGURATION.md#api-ninjas-data) and
  [Massive](docs/CONFIGURATION.md#massive-data).
- Market Movers uses a Google News feed that Google's `robots.txt` closes to
  automated access. Set `ROMINALS_GOOGLE_NEWS=off` to turn it off.
