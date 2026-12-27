# Important Files Map

This is the high-signal map of what each important file actually does.
Current baseline: **local AI through four backends** (Ollama, MLX, llama.cpp, OpenAI-compatible) and **three modes** (dashboard, ask, alerts).

## Repository-level

| File | Real purpose |
|---|---|
| `README.md` | Short intro, setup and run commands. |
| `docs/CONFIGURATION.md` | Every environment variable, the AI backends, alert rules, Market Movers and dashboard keys. |
| `docs/ARCHITECTURE.md` | Components, threads and the timeline of a ticker load. |
| `backend_rominals/Cargo.toml` | Rust crate definition and dependencies. `windows-sys` is for the job object that stops the model server. |
| `scripts/setup-windows.ps1` | Installs Rust, Ollama and the default model, and turns on the git hooks. |
| `scripts/rominals-terminal.ps1` | Opens the dashboard in its own black-and-amber window. |
| `.github/workflows/ci.yml` | Format, clippy and tests on Linux and Windows. |
| `.githooks/` | Format check before commits; clippy and tests before pushing `main`. |

`Cargo.lock` is ignored by git, so dependency versions are not pinned between machines.

## Backend entry and modes

| File | Real purpose |
|---|---|
| `backend_rominals/src/main.rs` | Parses the arguments and starts the dashboard, ask or alerts mode. |
| `backend_rominals/src/ask.rs` | Terminal chat with the local model, with quote and headline context for a focused ticker. |
| `backend_rominals/src/env.rs` | Shared helpers for reading settings from environment variables. |
| `backend_rominals/src/alerts/mod.rs` | Alerts loop: polls Finnhub, skips handled stories, sends and logs. |
| `backend_rominals/src/alerts/significance.rs` | Decides what gets sent: the scoring prompt, default threshold, and company and sector tags. |

## Analysis

| File | Real purpose |
|---|---|
| `backend_rominals/src/api/ninjas.rs` | API Ninjas: short interest, Congress trades, holders, layoffs and Radar data. Counts calls and never saves answers. |
| `backend_rominals/src/analysts.rs` | Analyst ratings: one FMP call an hour, six months of storage, the points behind a flag, and WhatsApp sends. |
| `backend_rominals/src/technical.rs` | Swing setup, levels, bias and counterargument from daily candles, and the check on the model's numbers. |

## API clients

| File | Real purpose |
|---|---|
| `backend_rominals/src/api/yahoo.rs` | Quotes and candles, plus the quote context given to the model. |
| `backend_rominals/src/api/finnhub.rs` | 14 datasets per ticker, and the size-limited macro and micro context built from them. |
| `backend_rominals/src/api/fmp.rs` | Rates, the economy, sectors and price targets from FMP. Saves every answer and counts calls in `news.db`, to stay within 250 a day. |
| `backend_rominals/src/api/news.rs` | Finnhub news as typed items, for ask, alerts and the live news panels. |
| `backend_rominals/src/api/google_news.rs` | Market Movers: topics, publishers, filters, model screening and the live watch. |
| `backend_rominals/src/api/openclaw.rs` | WhatsApp group sends through the OpenClaw CLI, native or in Docker. |
| `backend_rominals/src/api/mlx.rs` | Model server lifecycle for **all** backends (despite the name), the macro and micro workers, and the condensed summary. |

## Dashboard

| File | Real purpose |
|---|---|
| `backend_rominals/src/tui/mod.rs` | Event loop, analysis thread, live news watchers and the event channel. |
| `backend_rominals/src/tui/state.rs` | App state: tabs (Market, AI Summary), datasets, summary, scroll and status. |
| `backend_rominals/src/tui/controls.rs` | Keyboard bindings and ticker validation. |
| `backend_rominals/src/tui/view.rs` | Screen layout and rendering. |
| `backend_rominals/src/tui/candles.rs` | Candle chart. |
| `backend_rominals/src/tui/datasets.rs` | Turns dataset JSON into readable, coloured lines. |
| `backend_rominals/src/tui/analysts_tab.rs` | Analysts tab: ratings list and the selected stock's history. |
| `backend_rominals/src/tui/radar.rs` | Radar tab: four market-wide panels. |
| `backend_rominals/src/tui/technical.rs` | Technical tab: facts, summary and level chart. |
| `backend_rominals/src/tui/theme.rs` | Every colour. |

## Notes system (your anti-vibe coding support)

| File | Real purpose |
|---|---|
| `docs/notes/WORK_LOG_AND_RESEARCH.md` | Source-of-truth work ledger, migration notes, and unresolved research risks. |
| `docs/notes/IMPORTANT_FILES_MAP.md` | Fast architecture map so edits land in the right files quickly. |
