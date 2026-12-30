# Rominals

A mini Bloomberg-style terminal for your own computer, built in Rust. Type a
ticker to see its price, charts, news and filings, a technical analysis, and a
summary written by an AI model that runs locally.

![Overview showing AAPL: price chart, technicals, Wall Street buys, AI summary, news and watchlist on one screen](docs/images/dashboard-aapl.png)

## What it does

- **Overview**: one screen with the price chart, the technicals beside it, Wall
  Street buy ratings, the AI summary, your watchlist, and 20 panels of news,
  filings, earnings, insider and Congress trades, short interest and more. The
  chart shows candles over volume bars, with a price scale on the right. While
  the market is open, the day chart ends in the live price of the last minute,
  and shows more of it during a big move.
- **AI Summary**: a 12-month price forecast and a short read on the company and
  the market.
- **Technical**: trend, momentum, support and resistance, and a swing setup with
  entry, stop and target.
- **Analysts**: new Wall Street ratings every hour, with the interesting buys
  flagged.
- **Radar**: commodities, rates, Congress trades, large layoffs and new listings
  across the market.
- **Watchlist**: follows up to 30 stocks and looks for the news behind big moves.
- **Screener**: filters your watchlist, or every US stock, by price, change, RSI,
  volume and averages (the whole market needs a free Massive key).
- **Alerts**: sends important AI news and flagged analyst buys to a WhatsApp
  group (optional).
- **Ask**: chat with the model about a stock.

### AI Summary (`Ctrl+T`)

![AI Summary tab showing AAPL: price forecast, summary, and macro and micro outlooks](docs/images/ai-summary-aapl.png)

What is good and what is wrong about a stock, from everything the app has loaded.
The model may only use numbered facts and has to cite them. Points that don't
match their facts are left out, and missing data is listed. See
[how the AI is kept to the data](docs/CONFIGURATION.md#how-the-ai-is-kept-to-the-data).
The forecast above it is
[a formula, not the model's guess](docs/CONFIGURATION.md#price-forecast).

### Radar (`Ctrl+G`)

Four market-wide panels: commodities and rates, new listings, Congress trades and
large layoffs. Data from [API Ninjas](https://api-ninjas.com). See
[what is free and what it leaves out](docs/CONFIGURATION.md#api-ninjas-data).

### Technical analysis (`Ctrl+S`)

![Technical tab showing COIN: setup, bias, levels and a daily chart](docs/images/technical-coin.png)

Every number is calculated from finished daily candles. The model only puts them
into words, and a summary with a number that isn't in the data is marked
`UNVERIFIED`. Most stocks have no setup on most days. See
[the rules and how they tested](docs/CONFIGURATION.md#technical-analysis).

## Setup

You need a free [Finnhub](https://finnhub.io) API key. A
[Financial Modeling Prep](https://financialmodelingprep.com) key is optional and
adds interest rates, sectors, price targets and analyst ratings. A free
[Massive](https://massive.com) key adds the whole-market screener, short sale
trends and news sentiment.

**Windows** (installs Rust, Ollama and the AI model if missing):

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
export ROMINALS_FMP_API_KEY="your_key"    # optional
export ROMINALS_NINJAS_API_KEY="your_key" # optional
export ROMINALS_MASSIVE_API_KEY="your_key" # optional
```

## Run

```bash
cd backend_rominals
cargo run --release -- AAPL        # dashboard
cargo run --release -- ask AAPL    # chat with the AI about a stock
cargo run --release -- alerts      # send big AI news to WhatsApp without the dashboard
cargo run --release -- check-feeds # test every RSS feed in feeds.txt
```

On Windows, `scripts\rominals-terminal.ps1` opens the dashboard in its own
black-and-amber window, as in the pictures.

## Main keys

| Key | Action |
|---|---|
| Ticker, then `Enter` | Load a stock |
| `Ctrl+T` | Overview or full AI Summary |
| `Ctrl+S` | Technical analysis |
| `Ctrl+B` | Analyst ratings |
| `Ctrl+G` | Radar |
| `Ctrl+F` | Screener (`←` `→` switch between the whole market and the watchlist) |
| `Ctrl+L` | Watchlist (`+` adds a stock) |
| `Ctrl+D` / `W` / `M` / `Y` / `A` | Chart range: day, week, month, year, all |
| `Ctrl+E` | Change the chart indicators |
| `Tab` or `1`-`9` | Choose a data panel |
| `Esc` | Quit |

[All keys](docs/CONFIGURATION.md#dashboard-keys)

## WhatsApp alerts

The dashboard can send alerts in the background while it is open. This needs
[OpenClaw](https://docs.openclaw.ai/) linked to WhatsApp; see
[alert settings](docs/CONFIGURATION.md#alerts).

## More

- [Configuration](docs/CONFIGURATION.md): all settings, AI backends, alerts and keys
- [Architecture](docs/ARCHITECTURE.md): how it works inside

## Good to know

- Rominals is for research and learning, not financial advice. The model is
  small and can be wrong, so check anything that matters.
- Market Movers uses a Google News feed that Google's `robots.txt` closes to
  automated access. Set `ROMINALS_GOOGLE_NEWS=off` to turn it off.
