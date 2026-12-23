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
| `ROMINALS_GOOGLE_NEWS` | `off` turns off the Google News searches behind Market Movers |
| `ROMINALS_COMP_TICKER` | Optional comparison ticker for extra context |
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
| `ROMINALS_LINK_CONTEXT_ENABLED` | Read linked pages for extra context, default `true` |
| `ROMINALS_LINK_CONTEXT_MAX_URLS`, `ROMINALS_LINK_CONTEXT_MAX_CHARS_PER_URL`, `ROMINALS_LINK_CONTEXT_MAX_TOTAL_CHARS`, `ROMINALS_LINK_CONTEXT_MAX_FETCH_BYTES` | Limits on that reading, defaults `2`, `700`, `1400` and `90000` |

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
| `ROMINALS_WHATSAPP_GROUP_JID` | Target group ID, ending in `@g.us` (an invite link is not the ID). Find it with `openclaw directory groups list --channel whatsapp --json` |
| `ROMINALS_OPENCLAW_CONTAINER` | Docker container running the OpenClaw gateway, e.g. `leetcode-openclaw`. Leave unset for a native `openclaw` install |
| `ROMINALS_OPENCLAW_BIN` | `openclaw` or `docker` executable; defaults to Docker Desktop's CLI when a container is set |
| `ROMINALS_ALERTS_MIN_SCORE` | Lowest score that is sent, `1` to `10`, default `7` |
| `ROMINALS_ALERTS_WATCHLIST` | Comma-separated tickers for company news, e.g. `AAPL,MSFT,NVDA` |
| `ROMINALS_ALERTS_MARKET_NEWS` | Watch general market news, default `true` |
| `ROMINALS_ALERTS_INTERVAL_MINUTES` | Poll interval, default `5` |
| `ROMINALS_ALERTS_MAX_AGE_HOURS` | Skip stories older than this, default `6` |
| `ROMINALS_STATE_DIR` | Folder for `news.db`, `alerts-seen.json` and the logs |
| `ROMINALS_ALERTS_DRY_RUN` | `1` to run OpenClaw with `--dry-run` (nothing is sent) |

Alerts need `ROMINALS_FINNHUB_API_KEY`, the OpenClaw gateway running with
WhatsApp linked, and the linked account to be a member of the group.

## RSS feeds

`feeds.txt` in the repo root lists RSS and Atom feeds, one URL per line, with
`#` for comments. The dashboard shows their stories in Market News, with source
and age, before and after a ticker is loaded. Alerts mode scores the new ones
like Finnhub's. Only the headline, summary and link in the feed are used.

- Every feed is asked every 5 minutes, up to 8 sites at a time and one feed at
  a time per site. A failing feed is logged (`feeds.log`, or `alerts.log` in
  alerts mode) and the others carry on.
- After a 403 or 429 the whole site is left alone for 15 minutes, then twice as
  long each time, up to a day, or for as long as it asks.
- Stories are saved in `news.db` in the state folder, so a restart doesn't
  report them again. The dashboard and alerts share it, and each feed is
  fetched by only one of them.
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
are dropped. The local model then scores each one, and the major ones appear
in the Market Movers section one by one as they are judged. The strongest 12 lead
the context for the AI summary.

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

## Dashboard keys

| Key | Action |
|---|---|
| Type a ticker, then `Enter` | Load a stock and run the AI analysis |
| `Ctrl+R` | Refresh the current stock and rerun the analysis |
| `Ctrl+T` | Switch between the Market and AI Summary tabs |
| `Tab` / `Shift+Tab`, `←` / `→`, `[` / `]` | Next or previous section |
| `1`-`9` | Jump to one of the first nine sections |
| `Ctrl+D` / `W` / `M` / `Y` / `A` | Chart range: day, week, month, year, all |
| `Ctrl+N` | Open new Market Movers stories |
| `↑` / `↓`, `PageUp` / `PageDown`, `Home` | Scroll |
| `Esc`, `Ctrl+C` or `Ctrl+Q` | Quit |
