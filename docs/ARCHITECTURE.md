# Rominals Architecture (End-to-End)

This project is a **Rust terminal application** (`backend_rominals`) that combines:

- live Yahoo market data,
- multi-endpoint Finnhub datasets,
- Google News headlines screened by the local model,
- RSS and Atom feeds listed in `feeds.txt`,
- local AI analysis through Ollama, MLX, llama.cpp or any OpenAI-compatible server.

`main.rs` starts one of three modes: the dashboard (default), `ask` or `alerts`.
Most of this page is about the dashboard; the other two are [below](#ask-and-alerts-modes).

It also includes **Python helper scripts** in `backend_rominals/scripts/` for MLX streaming and URL-read experiments.

## Repository layout

```text
rominals/
├── backend_rominals/
│   ├── src/
│   │   ├── main.rs                # CLI arg parsing, picks the mode
│   │   ├── ask.rs                 # ask mode: terminal chat
│   │   ├── env.rs                 # reads settings from environment variables
│   │   ├── alerts/
│   │   │   ├── mod.rs             # alerts mode: poll, dedupe, send, log
│   │   │   └── significance.rs    # story scoring and tagging
│   │   ├── tui/
│   │   │   ├── mod.rs             # app loop, event handling, threading, orchestration
│   │   │   ├── state.rs           # central App state model
│   │   │   ├── controls.rs        # keyboard controls and ticker normalization
│   │   │   ├── candles.rs         # candle chart
│   │   │   ├── datasets.rs        # Finnhub JSON to readable tables
│   │   │   ├── theme.rs           # colours
│   │   │   └── view.rs            # ratatui rendering
│   │   └── api/
│   │       ├── yahoo.rs           # Yahoo fetch + candle parsing + analysis context
│   │       ├── finnhub.rs         # Finnhub client + 12 datasets + scoped context
│   │       ├── news.rs            # typed news items, from Finnhub and the feeds
│   │       ├── feeds.rs           # RSS/Atom polling and parsing, check-feeds
│   │       ├── news_store.rs      # SQLite: saved stories, repeats, feed schedule
│   │       ├── google_news.rs     # topic searches, filters, screening, live watch
│   │       ├── openclaw.rs        # WhatsApp sends through the OpenClaw CLI
│   │       └── mlx.rs             # model server lifecycle (all backends) + workers
│   └── scripts/
│       ├── mlx_stream_test.py     # direct token streaming test
│       └── mlx_link_read_test.py  # URL reading behavior check
├── feeds.txt                      # RSS and Atom feed list
├── scripts/                       # Windows setup and themed launcher
└── docs/
    ├── CONFIGURATION.md           # every setting
    └── notes/                     # research/work logs
```

## Runtime architecture (component view)

```mermaid
flowchart LR
    U[User Keyboard Input] --> M[main.rs]
    M --> T[run_tui]

    T --> C[controls.rs handle_event]
    T --> V[view.rs draw_ui]
    T --> S[state.rs App]

    C -->|Enter / Ctrl+R| F[fetch_and_store_quote]
    T -->|every ~2s if active ticker| F

    F -->|quick refresh| Y1[yahoo::fetch_quote_snapshot]
    F -->|full analysis request| QA[queue_analysis_request thread]

    QA --> YT[Yahoo fetch sub-thread]
    QA --> FF[finnhub::fetch_finnhub_snapshot]
    FF --> FE1[12 Finnhub endpoints]
    FF --> FE2[optional link scraping + truncation]

    QA --> GN[google_news topic + company searches]
    GN --> SC[screen: model scores each story]
    SC -->|strongest 12 lead the context| AC
    SC --> AE

    QA --> AC[mlx::analyze_company_workers]
    AC --> ES[ensure_server_started]
    ES --> MS[Model server: Ollama / mlx_lm.server / llama-server / OpenAI-compatible]
    AC --> WP[run_parallel_workers: N threads]
    WP -->|HTTP streaming| MS

    WP -->|first to finish condenses both| SU[AI summary]
    SU --> CH
    WP --> CH[Worker events channel]
    QA --> AE[AnalysisEvent channel to main thread]
    CH --> AE
    AE --> T

    QA --> LW[Live watchers: Google News + Finnhub, every minute]
    LW --> AE

    T -->|drain_analysis_events| S
    S --> V
```

## Threading and parallelism map

| Execution unit                     | Type                                       | Spawned from             | Runs what                                                                               | Parallel behavior                    |
| ---------------------------------- | ------------------------------------------ | ------------------------ | --------------------------------------------------------------------------------------- | ------------------------------------ |
| TUI loop                           | Main OS thread                             | Process start            | Input polling, drawing, periodic Yahoo stream refresh, event draining                   | Single-threaded loop                 |
| Model preload thread (optional)    | Rust thread                                | `queue_model_preload`    | Starts or connects to the model server when the app starts with no ticker               | Runs in background once              |
| Analysis request thread            | Rust thread per explicit fetch             | `queue_analysis_request` | Orchestrates the fetches and headline screening, then the analysis workers              | One per explicit analysis trigger    |
| Yahoo sub-thread (inside analysis) | Rust thread                                | Analysis thread          | Fetches Yahoo snapshot concurrently                                                     | Runs in parallel with Finnhub fetch  |
| Finnhub fetch path                 | Analysis thread itself                     | Analysis thread          | Calls 12 Finnhub endpoints, builds macro/micro context, optional URL snippet extraction | Sequential in current implementation |
| Google News topic thread           | Rust thread                                | Analysis thread          | Searches 30 topics, cached for 15 minutes                                               | Two searches at a time               |
| Headline screening                 | Rust threads                               | `google_news::screen`    | Asks the model to score each candidate story                                            | Up to four at a time                 |
| Market Movers watcher              | Rust thread per ticker load                | Analysis thread          | Checks the company and five topics for new stories every minute                         | Stops when another ticker is loaded  |
| Finnhub news watcher               | Rust thread per ticker load                | Analysis thread          | Refreshes Market News and Company News every minute                                     | Stops when another ticker is loaded  |
| Analysis worker pool               | 1..N Rust threads (`N` clamped, default 2) | `run_parallel_workers`   | Generates section outputs (Macro/Micro), streams chunks                                 | Workers run concurrently             |
| Model server                       | Subprocess, or a server already running    | `ensure_server_started`  | Serves the OpenAI-style streaming API                                                   | Shared by all workers                |

## Per-request execution timeline (explicit analysis fetch)

```mermaid
sequenceDiagram
    participant UI as Main Thread (TUI loop)
    participant AT as Analysis Thread
    participant YT as Yahoo Sub-thread
    participant FH as Finnhub API path
    participant GN as Google News
    participant MW as Worker Pool
    participant MS as Model server

    UI->>AT: spawn analysis request (request_id)
    AT-->>UI: Status("Fetching Yahoo snapshot + Finnhub datasets...")

    par Yahoo, Finnhub and Google News topics in parallel
        AT->>GN: spawn topic searches
    and
        AT->>YT: spawn Yahoo fetch
        YT->>YT: fetch_quote_snapshot(range, interval)
        YT-->>AT: YahooComplete(result)
    and
        AT->>FH: fetch_finnhub_snapshot(symbol)
        FH->>FH: 12 endpoint calls (serial)
        FH->>FH: build macro/micro context
        FH->>FH: optional URL snippet enrichment
        FH-->>AT: FinnhubComplete(result)
    end

    GN-->>AT: topic stories
    AT->>GN: company search
    AT->>MS: score each candidate story
    AT-->>UI: MoverFound events
    AT->>AT: spawn live Market Movers watcher

    AT->>MW: analyze_company_workers(contexts)
    MW->>MS: stream generation requests (parallel workers)
    MS-->>MW: SSE token chunks
    MW-->>AT: StreamChunk + Section events
    MW->>MS: first worker to finish condenses macro + micro
    MW-->>AT: Summary events
    AT-->>UI: AnalysisEvent(s) over mpsc channel
    UI->>UI: apply request_id guard, update App state, redraw
```

## State and safety mechanics

- `App` in `tui/state.rs` is the single UI state store (ticker, quote, candles, Finnhub datasets, statuses, errors, live 10s points).
- `analysis_request_id` prevents stale/background thread events from older requests from mutating current UI state.
- `LATEST_REQUEST` holds the newest request id; news watchers for older tickers see it and stop.
- The regular 2-second Yahoo refresh runs on the main thread, so a slow response can briefly delay input.
- A server Rominals starts is stopped on exit. On Windows a job object also stops it if the process is killed. A server that was already running is left alone.
- Yahoo live stream points are pruned to a rolling 10-second window.
- The macro and micro workers share one model server. With llama.cpp, `ROMINALS_LLAMA_INSTANCES=2` gives each its own (ports 8080 and 8081).
- Finnhub dataset errors are preserved per dataset (`is_error`) so partial failures still render.

## Current UI surface vs internal pipeline

- Visible tabs are **Market** (Yahoo + Finnhub side by side) and **AI Summary**; `Ctrl+T` switches between them.
- The AI Summary tab shows the condensed macro + micro summary. On terminals at least 110 columns wide, the macro and micro worker outputs sit beside it.
- `tui/theme.rs` holds every colour; `tui/datasets.rs` turns Finnhub JSON into tables.

## RSS feeds

`feeds::run` polls on a thread of its own, with a small single-threaded tokio
runtime. Each round claims the due feeds in `news.db`, fetches them, and saves
the new stories in one transaction.

- **Dashboard:** the feed thread sends saved and new stories to the TUI as `FeedNews` events. `App` keeps them apart from the ticker's data and merges them into Market News.
- **Alerts:** Finnhub's stories are saved in the same table, and `score_pending` takes every waiting story from there, whichever source it came from.

## Ask and alerts modes

Both run without the dashboard and use the same model server code in `api/mlx.rs`.

- **Ask** (`ask.rs`) reads questions from the terminal and streams answers. Focusing a ticker adds its Yahoo quote and recent Finnhub headlines to the context. It keeps the last six question and answer pairs.
- **Alerts** (`alerts/`) polls Finnhub and the RSS feeds every five minutes by default. New stories go through `significance.rs`, which has the model score them from 0 to 10. Those at or above the threshold are tagged with companies and sectors and sent by `api/openclaw.rs`. Handled story ids are saved, so a restart doesn't send them again.

Settings for both are in [CONFIGURATION.md](CONFIGURATION.md).
