# Rominals

A mini Bloomberg-style terminal for your own computer, built in Rust. Type a
ticker to see its price, charts, news and filings, with a summary from an AI
model running locally.

![Rominals dashboard showing AAPL](docs/images/dashboard-aapl.png)

## Setup

Get a [Finnhub](https://finnhub.io) API key, then follow the steps for your system.

**Windows** (installs Rust, Ollama and the AI model if missing):

```powershell
powershell -ExecutionPolicy Bypass -File scripts\setup-windows.ps1
setx ROMINALS_FINNHUB_API_KEY "your_key"
```

Then open a new terminal.

**macOS and Linux** (install [Rust](https://rustup.rs) first):

```bash
python3 -m pip install mlx-lm    # Apple Silicon Macs
ollama pull qwen2.5:3b           # Linux and Intel Macs, needs Ollama
export ROMINALS_FINNHUB_API_KEY="your_key"
```

## Run

```bash
cd backend_rominals
cargo run --release -- AAPL        # dashboard
cargo run --release -- ask AAPL    # chat with the AI about a stock
cargo run --release -- alerts      # send big AI news to WhatsApp without the dashboard
cargo run --release -- check-feeds # test every RSS feed in feeds.txt
```

Press `+` to add a stock to your watchlist and `Ctrl+L` to open it. Massive
moves are flagged with the news that likely caused them, there and on the price
chart; see [move alerts](docs/CONFIGURATION.md#watchlist-and-move-alerts).

Every ticker you load also gets a technical analysis for swing trades of about
five days: press `Ctrl+S` to see its setup, entry, stop, target and levels; see
[technical analysis](docs/CONFIGURATION.md#technical-analysis).

The dashboard shows its main keys along the bottom, and sends alerts in the
background while it is open. Alerts need
[OpenClaw](https://docs.openclaw.ai/) linked to WhatsApp; see
[alert settings](docs/CONFIGURATION.md#alerts).

## More

- [Configuration](docs/CONFIGURATION.md): all settings, AI backends, alerts and keys
- [Architecture](docs/ARCHITECTURE.md): how it works inside

Market Movers uses a Google News feed that Google's `robots.txt` closes to
automated access. Set `ROMINALS_GOOGLE_NEWS=off` to turn it off.
