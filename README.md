# Rominals

Rominals is a **Rust terminal app** for stock research. It combines:
- live Yahoo quote and chart data,
- multi-endpoint Finnhub datasets,
- market-moving headlines from Google News, focused on the AI trade,
- a local AI summary of each ticker, condensed from parallel macro and micro workers (Ollama on Windows and Linux, MLX on Apple Silicon Macs).

## Screenshot

![Rominals terminal UI screenshot](docs/images/rominals-ui.png)

## Architecture

```mermaid
flowchart LR
    U[User input] --> T[Main TUI loop]
    T --> C[Controls and state updates]
    T --> V[UI render]
    T -->|every 2s| YS[Yahoo live refresh]

    C -->|Enter or Ctrl+R| AR[Analysis request thread]
    AR -->|parallel| YF[Yahoo snapshot fetch]
    AR -->|parallel| FF[Finnhub snapshot fetch]
    FF --> F12[12 Finnhub endpoints]

    AR --> MW[LLM worker pool]
    MW --> MS[Ollama / mlx_lm.server / OpenAI-compatible]
    MW -->|first worker to finish| SU[Condense macro + micro into one summary]
    SU --> EV
    MW --> EV[Stream and section events]
    EV --> T
```

**Parallelism summary**
- Main thread runs input, render, and event drain.
- Each explicit fetch spawns one analysis thread.
- Inside that thread, Yahoo snapshot fetch and Finnhub snapshot fetch run in parallel.
- AI analysis runs with a worker pool (`ROMINALS_LLM_PARALLEL_WORKERS`, default `2`), and at most `ROMINALS_LLM_MAX_CONCURRENT` (default `4`) requests are in flight at once.
- Whichever worker finishes first waits for the other, then condenses both outputs into the AI Summary tab.

For the full detailed architecture and threading map, see [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md).

## Quick start (Windows)

Rominals runs in Windows Terminal, PowerShell and the classic console. On
Windows the AI analysis runs on [Ollama](https://ollama.com), since MLX only
runs on Apple Silicon Macs.

One-time setup from the repo root installs anything missing (Visual Studio C++
build tools, Rust and Ollama, all with winget), downloads the default model and
turns on the git hooks:

```powershell
powershell -ExecutionPolicy Bypass -File scripts\setup-windows.ps1
```

Then open a new terminal and run:

```powershell
cd backend_rominals
cargo run --release
```

Or open it in its own black-and-amber window (other PowerShell windows keep
their look), from the repo root after the first build:

```powershell
powershell -ExecutionPolicy Bypass -File scripts\rominals-terminal.ps1 AAPL
```

Start with a symbol:

```powershell
cargo run --release -- AAPL
```

If you'd rather set things up by hand: `winget install Rustlang.Rustup`,
`winget install Ollama.Ollama`, then `ollama pull qwen2.5:3b`.

## Quick start (macOS on Apple Silicon)

```bash
cd backend_rominals
python3 -m pip install mlx-lm
cargo run --release
```

## Modes

| Command | Mode |
|---|---|
| `cargo run --release -- [TICKER]` | Dashboard (the full-screen UI) |
| `cargo run --release -- ask [TICKER]` | Ask: chat with the local model in the terminal |
| `cargo run --release -- alerts` | Alerts: watch news and send significant stories to a WhatsApp group |

In every mode the model server starts with Rominals and stops when it exits.

### Ask mode

Type a question and press Enter; the answer streams back. `/ticker AAPL` (or
`$AAPL` anywhere in a question) loads that stock's live Yahoo quote and recent
Finnhub headlines as context. `/clear` forgets the conversation, `/quit` or
Ctrl+C exits.

### Alerts mode

Polls Finnhub general market news (and company news for a watchlist) and has the
local model score each new story from 0 to 10 for its impact on the AI cycle.
Stories that score `ROMINALS_ALERTS_MIN_SCORE` (default 7) or more are tagged
with the companies and sectors they can affect and sent to a WhatsApp group
through [OpenClaw](https://docs.openclaw.ai/), the same way as the LeetCode
tracker:

```text
*AI cycle impact: 8/10*
OpenAI signs $40 billion cloud contract with Oracle
Why it matters: Boosts demand for AI infrastructure
Companies: OpenAI, ORCL, NVDA
Sectors: Cloud, AI chips, Data centers
Reuters · Dec 23 09:45
https://...
```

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
- A story that was already sent is skipped when another publisher runs it.
- Every score is written to `alerts.log`, next to the file below.
- The first run records the existing stories without sending, so only news
  that arrives afterwards can alert. Handled story ids are kept in
  `%LOCALAPPDATA%\rominals\alerts-seen.json`, so restarts never re-send.
- Stories older than `ROMINALS_ALERTS_MAX_AGE_HOURS` (default 6) are skipped.
- A send is retried only if the OpenClaw CLI could not start. Once it has
  started, a timeout or error is logged and not retried, to avoid duplicate
  posts. Everything is logged to `%LOCALAPPDATA%\rominals\alerts.log`.

| Variable | Purpose |
|---|---|
| `ROMINALS_WHATSAPP_GROUP_JID` | Target group ID, ending in `@g.us` (an invite link is not the ID). Find it with `openclaw directory groups list --channel whatsapp --json` |
| `ROMINALS_OPENCLAW_CONTAINER` | Docker container running the OpenClaw gateway, e.g. `leetcode-openclaw`. Leave unset for a native `openclaw` install |
| `ROMINALS_OPENCLAW_BIN` | `openclaw` or `docker` executable; defaults to Docker Desktop's CLI when a container is set |
| `ROMINALS_ALERTS_MIN_SCORE` | Lowest score that is sent, `1` to `10`, default `7` |
| `ROMINALS_ALERTS_WATCHLIST` | Comma-separated tickers for company news, e.g. `AAPL,MSFT,NVDA` |
| `ROMINALS_ALERTS_MARKET_NEWS` | Watch general market news, default `true` |
| `ROMINALS_ALERTS_INTERVAL_MINUTES` | Poll interval, default `5` |
| `ROMINALS_ALERTS_DRY_RUN` | `1` to run OpenClaw with `--dry-run` (nothing is sent) |

Alerts need `ROMINALS_FINNHUB_API_KEY`, the OpenClaw gateway running with
WhatsApp linked, and the linked account to be a member of the group.

## Market Movers

Each ticker load also searches Google News (RSS) for the company and 30 topics,
mostly on the AI trade: chips, spending, export curbs, optics, memory, servers,
cloud, power, AI labs and more, plus the Fed, tariffs, oil, credit, earnings,
deals, big tech, Washington, jobs, China and banks. Stories
must come from a listed publisher in the last 48 hours; stock tips and repeats
are dropped. The local model then scores each one, and the major ones appear
in the Market Movers section one by one as they are judged. The strongest 12 lead
the context for the AI summary.

While a ticker is open, Rominals checks for new stories every minute: the
company plus five topics in turn, so each topic comes round about every six
minutes. Stories are listed newest first in your local time. New ones are
marked `NEW`, and a `Ctrl+N` button appears in
the red bar until you open them. If Google starts refusing, checks pause for 15
minutes. Topics, publishers and rules are at the top of
`backend_rominals/src/api/google_news.rs`.

Market News combines Finnhub's general news with the newest Google News stories
from the same topic searches, without repeats; those say `via Google News`.
Company News is Finnhub only. Finnhub is also checked every minute, and new
stories are marked `NEW` for five minutes.

Google's `robots.txt` disallows automated access to this feed, and Google may
block it. Searches when loading a ticker are cached for 15 minutes, and Rominals works without them:
set `ROMINALS_GOOGLE_NEWS=off` to turn them off.

## AI backends

All three backends use the same OpenAI-style streaming API. Pick one with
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
 The first request after a start is slow while
the Vulkan build compiles shaders.

## Configuration

PowerShell, for the current session:

```powershell
$env:ROMINALS_FINNHUB_API_KEY = "your_finnhub_key_here"
$env:ROMINALS_LLM_MODEL = "qwen2.5:3b"
$env:ROMINALS_COMP_TICKER = "MSFT"
```

To keep a value for new terminals, use `setx`, for example
`setx ROMINALS_FINNHUB_API_KEY "your_finnhub_key_here"`, then open a new
terminal. On macOS and Linux, use `export NAME=value`.

| Variable | Purpose |
|---|---|
| `ROMINALS_FINNHUB_API_KEY` (or `FINNHUB_API_KEY`) | Enables Finnhub |
| `ROMINALS_GOOGLE_NEWS` | `off` turns off the Google News searches behind Market Movers |
| `ROMINALS_COMP_TICKER` | Optional comparison ticker for extra context |
| `ROMINALS_LLM_BACKEND` | `ollama`, `mlx`, `llamacpp` or `openai` (see above) |
| `ROMINALS_LLM_MODEL` | Model name. Defaults: `qwen2.5:3b` (Ollama), `mlx-community/Qwen3.5-4B-MLX-4bit` (MLX) |
| `ROMINALS_LLM_BASE_URL` | Server URL. Defaults: `OLLAMA_HOST` or `http://127.0.0.1:11434` (Ollama), `http://127.0.0.1:8712` (MLX), `http://127.0.0.1:8080` (llamacpp), `http://127.0.0.1:1234` (openai) |
| `ROMINALS_LLM_API_KEY` | Optional bearer token for the `openai` backend |
| `ROMINALS_OLLAMA_BIN` | Path to `ollama.exe` if it isn't on `PATH` |
| `ROMINALS_LLM_PARALLEL_WORKERS` | Analysis worker threads, default `2` (there are two sections) |
| `ROMINALS_LLM_MAX_CONCURRENT` | Most generation requests in flight at once, default `4` |
| `ROMINALS_LLAMA_MODEL_PATH`, `ROMINALS_LLAMA_SERVER_ARGS`, `ROMINALS_LLAMA_SERVER_BIN` | llama.cpp backend: GGUF file, extra `llama-server` flags, path to `llama-server.exe` |
| `ROMINALS_LLAMA_INSTANCES` | llama.cpp servers the dashboard runs, `1` (default) or `2` |
| `ROMINALS_LLM_MAX_TOKENS`, `ROMINALS_LLM_TEMPERATURE`, `ROMINALS_LLM_ENABLE_THINKING` | Generation settings |

The older `ROMINALS_MLX_*` names still work. `ROMINALS_MLX_MODEL` applies only
to the MLX backend, because other backends can't load MLX-format models.

## Controls

- `Enter`: fetch ticker and run analysis pipeline
- `Ctrl+R`: refresh current ticker and rerun analysis
- `Tab` / `Shift+Tab` / `←` / `→` / `[` / `]`: cycle Finnhub datasets in the unified market view
- `1-9`: jump directly to a Finnhub dataset
- `Ctrl+D` / `Ctrl+W` / `Ctrl+M` / `Ctrl+Y` / `Ctrl+A`: change Yahoo candle range
- `Ctrl+T`: switch between the Market and AI Summary tabs
- `Ctrl+N`: open new Market Movers stories (shown when there are any)
- `↑` / `↓` / `PageUp` / `PageDown` / `Home`: scroll the Finnhub dataset or the AI summary
- `Esc` / `Ctrl+C` / `Ctrl+Q`: quit

## Project map

```text
backend_rominals/src/main.rs          entrypoint
backend_rominals/src/tui/             tui loop, state, controls, rendering
backend_rominals/src/api/yahoo.rs     yahoo client and candle parsing
backend_rominals/src/api/finnhub.rs   finnhub client and dataset/context build
backend_rominals/src/api/google_news.rs  google news topics, filters and screening
backend_rominals/src/api/mlx.rs       llm server lifecycle (ollama/mlx/llamacpp/openai) and worker pipeline
backend_rominals/scripts/             mlx helper scripts (macOS only)
scripts/setup-windows.ps1             windows setup
scripts/rominals-terminal.ps1         themed windows launcher
```

## Verification gates (CI + local hooks)

This repo includes a GitHub Actions pipeline at `.github/workflows/ci.yml` that runs on:
- pull requests targeting `main`
- pushes to `main`

It executes:
- `cargo fmt --all -- --check`
- `cargo clippy --all-targets --all-features`
- `cargo test --all-targets --all-features --locked`

Local git hooks are also included in `.githooks/`:
- `pre-commit`: rustfmt check before each commit
- `pre-push`: clippy + tests when pushing `main`

Enable them once per clone (the Windows setup script does this for you):

```bash
git config core.hooksPath .githooks
```

On macOS and Linux, also run `chmod +x .githooks/pre-commit .githooks/pre-push`.
On Windows, Git for Windows runs the hooks with its bundled bash;
`.gitattributes` keeps them LF so they don't break on checkout.

CI runs on both `ubuntu-latest` and `windows-latest`.