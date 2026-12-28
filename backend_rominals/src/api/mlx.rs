//! Local LLM backend for the analysis workers.
//!
//! Every supported backend speaks the OpenAI-style `/v1/chat/completions`
//! streaming API, so the worker pipeline below is shared. The backends differ
//! only in how the server is found or started:
//!
//! - `mlx`: spawns `python -m mlx_lm.server` (macOS on Apple Silicon only).
//! - `ollama`: uses a running Ollama server, or starts `ollama serve`
//!   (the default on Windows and Linux).
//! - `llamacpp`: uses llama.cpp's `llama-server` if one is already serving,
//!   or starts it on a local `.gguf` file and stops it when Rominals exits.
//! - `openai`: any OpenAI-compatible server that is already running, such as
//!   LM Studio.

use super::net::{Purpose, SUPERSEDED};
use crate::env::parse_env_bool;
use crate::guard::{Checked, Checker, Cite, Heading, Layout, RULES, Scope, Sheet};
use serde_json::{Value, json};
use std::error::Error;
use std::io::{self, Read};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

const DEFAULT_MLX_PYTHON_BIN: &str = if cfg!(windows) { "python" } else { "python3" };
const DEFAULT_MLX_MODEL: &str = "mlx-community/Qwen3.5-4B-MLX-4bit";
const DEFAULT_OLLAMA_MODEL: &str = "qwen2.5:3b";
const DEFAULT_OPENAI_MODEL: &str = "local-model";
const DEFAULT_OLLAMA_BIN: &str = "ollama";
const DEFAULT_OLLAMA_BASE_URL: &str = "http://127.0.0.1:11434";
const DEFAULT_OPENAI_BASE_URL: &str = "http://127.0.0.1:1234";
const DEFAULT_LLAMA_BASE_URL: &str = "http://127.0.0.1:8080";
const DEFAULT_LLAMA_SERVER_BIN: &str = "llama-server";
const DEFAULT_LLAMA_SERVER_ARGS: &str = "-ngl 99 -c 32768 -np 4 --reasoning-budget 0";
// One server handles both sections in parallel slots. A second copy of the
// model nearly fills an 8 GB GPU and made analysis several times slower.
const DEFAULT_LLAMA_INSTANCES: usize = 1;
const DEFAULT_LLM_MAX_CONCURRENT: usize = 4;
const DEFAULT_MLX_MAX_TOKENS: u32 = 600;
const DEFAULT_MLX_TEMPERATURE: f32 = 0.2;
const DEFAULT_MLX_PARALLEL_WORKERS: usize = 2;
const DEFAULT_MLX_ENABLE_THINKING: bool = false;
const SUMMARY_MAX_TOKENS_FLOOR: u32 = 700;
// Upper bound on worker threads; the number of sections and
// ROMINALS_LLM_MAX_CONCURRENT can lower it further.
const MAX_MLX_PARALLEL_WORKERS: usize = 4;
const DEFAULT_MLX_SERVER_PORT: u16 = 8712;
const MLX_SERVER_READY_RETRIES: u32 = 600;
const MLX_SERVER_READY_POLL_MS: u64 = 100;
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// One of the two views of a stock, each written by a worker of its own.
struct Section {
    title: &'static str,
    scope: Scope,
    /// What to look for, so that the model weighs the facts and doesn't just
    /// repeat them.
    guide: &'static str,
}

const SECTIONS: [Section; 2] = [
    Section {
        title: "Macro Outlook",
        scope: Scope::Macro,
        guide: "\
1. Rates: do yields and the Fed help or hurt what investors pay for this stock?
2. Economy: do inflation and jobs help or hurt its customers?
3. Sector and market: is money moving into or out of its sector?
4. Market headlines: which one reaches this company's sales, costs or rules?",
    },
    Section {
        title: "Micro Outlook",
        scope: Scope::Micro,
        guide: "\
1. Business: are sales, margins, cash flow and earnings against estimates strong or weak?
2. Price paid: is the valuation backed by that growth, or is it stretched?
3. Balance sheet: could debt become a problem?
4. What others do: analysts, insiders and short sellers.
5. Shares and news: the chart trend, and the company headlines that matter most.",
    },
];

const SECTION_HEADINGS: [Heading; 3] = [
    Heading {
        name: "WHAT'S GOOD",
        cite: Cite::Good,
        most: 3,
    },
    Heading {
        name: "WHAT'S WRONG",
        cite: Cite::Bad,
        most: 3,
    },
    Heading {
        name: "WATCH",
        cite: Cite::Any,
        most: 1,
    },
];

const SUMMARY_HEADINGS: [Heading; 5] = [
    Heading {
        name: "BOTTOM LINE",
        cite: Cite::BothLeans,
        most: 1,
    },
    Heading {
        name: "WHAT'S GOOD",
        cite: Cite::Good,
        most: 2,
    },
    Heading {
        name: "WHAT'S WRONG",
        cite: Cite::Bad,
        most: 2,
    },
    Heading {
        name: "HOW THEY CONNECT",
        cite: Cite::BothScopes,
        most: 1,
    },
    Heading {
        name: "WATCH",
        cite: Cite::Any,
        most: 1,
    },
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LlmBackend {
    Mlx,
    Ollama,
    LlamaCpp,
    OpenAiCompatible,
}

impl LlmBackend {
    fn label(self) -> &'static str {
        match self {
            LlmBackend::Mlx => "MLX",
            LlmBackend::Ollama => "Ollama",
            LlmBackend::LlamaCpp => "llama.cpp",
            LlmBackend::OpenAiCompatible => "OpenAI-compatible",
        }
    }
}

fn parse_backend(raw: &str) -> Option<LlmBackend> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "mlx" => Some(LlmBackend::Mlx),
        "ollama" => Some(LlmBackend::Ollama),
        "llamacpp" | "llama.cpp" | "llama-server" => Some(LlmBackend::LlamaCpp),
        "openai" | "openai-compatible" | "lmstudio" | "lm-studio" => {
            Some(LlmBackend::OpenAiCompatible)
        }
        _ => None,
    }
}

fn default_backend() -> LlmBackend {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        LlmBackend::Mlx
    } else {
        LlmBackend::Ollama
    }
}

#[derive(Clone, Debug)]
struct MlxConfig {
    backend: LlmBackend,
    python_bin: String,
    ollama_bin: String,
    base_url_override: Option<String>,
    api_key: Option<String>,
    llama_server_bin: String,
    llama_model_path: Option<String>,
    llama_server_args: Vec<String>,
    llama_instances: usize,
    /// Which server this config talks to, counted from 0.
    instance: usize,
    purpose: Purpose,
    model: String,
    max_tokens: u32,
    temperature: f32,
    parallel_workers: usize,
    max_concurrent: usize,
    enable_thinking: bool,
    /// The only text the answer may have, as a llama.cpp grammar. Other
    /// servers don't get it, so every answer is checked as well.
    grammar: Option<String>,
}

#[derive(Clone, Debug)]
struct WorkerResult {
    index: usize,
    output: Result<Checked, String>,
}

#[derive(Clone, Debug)]
pub struct WorkerSectionOutput {
    pub index: usize,
    pub title: String,
    pub content: String,
}

#[derive(Clone, Debug)]
pub struct WorkerSectionChunk {
    pub index: usize,
    pub title: String,
    pub chunk: String,
}

/// Progress of the summary that condenses every section into one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SummaryUpdate {
    /// The named worker finished first and is now condensing.
    Started {
        worker_title: String,
    },
    Chunk(String),
    Complete(Result<String, String>),
}

/// Everything the analysis pipeline reports while it runs.
#[derive(Clone, Debug)]
pub enum AnalysisUpdate {
    Chunk(WorkerSectionChunk),
    Section(WorkerSectionOutput),
    Summary(SummaryUpdate),
}

#[derive(Debug)]
enum WorkerEvent {
    StreamChunk { index: usize, chunk: String },
    Complete(WorkerResult),
    Summary(SummaryUpdate),
}

/// Holds the LLM server we talk to. `child` is set only when this program
/// started the server itself, so shutdown never kills a server (such as the
/// Ollama tray app) that was already running before we launched.
/// The model loads into memory once; every worker after that just sends an
/// HTTP request to an already-warm process.
struct MlxServerHandle {
    child: Option<Child>,
    base_url: String,
}

/// One slot per server instance. Only llama.cpp uses more than the first.
static MLX_SERVERS: [Mutex<Option<MlxServerHandle>>; SECTIONS.len()] =
    [const { Mutex::new(None) }; SECTIONS.len()];
static MLX_SERVER_SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

/// Caps generation requests in flight across all threads at
/// ROMINALS_LLM_MAX_CONCURRENT.
static REQUESTS: Mutex<Requests> = Mutex::new(Requests {
    active: 0,
    waiting: 0,
});
static REQUEST_SLOT_FREED: Condvar = Condvar::new();

struct Requests {
    active: usize,
    /// Those someone is looking at. Background requests let them go first.
    waiting: usize,
}

struct RequestPermit;

impl RequestPermit {
    /// Waits for a turn. `None` when the answer is no longer wanted.
    fn acquire(limit: usize, purpose: Purpose) -> Option<Self> {
        /// How soon a waiting request notices that it is no longer wanted.
        const LOOK_AGAIN: Duration = Duration::from_millis(100);
        let limit = limit.max(1);
        let background = purpose == Purpose::Background;
        let mut requests = REQUESTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        requests.waiting += usize::from(!background);
        while purpose.is_wanted()
            && (requests.active >= limit || (background && requests.waiting > 0))
        {
            (requests, _) = REQUEST_SLOT_FREED
                .wait_timeout(requests, LOOK_AGAIN)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        requests.waiting -= usize::from(!background);
        if !purpose.is_wanted() {
            return None;
        }
        requests.active += 1;
        Some(RequestPermit)
    }
}

impl Drop for RequestPermit {
    fn drop(&mut self) {
        let mut requests = REQUESTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        requests.active = requests.active.saturating_sub(1);
        // All, as the one woken might have to let another go first.
        REQUEST_SLOT_FREED.notify_all();
    }
}

pub fn worker_section_titles() -> Vec<String> {
    SECTIONS
        .iter()
        .map(|section| section.title.to_string())
        .collect()
}

/// Short name of the configured backend, for status text in the UI.
pub fn llm_backend_label() -> &'static str {
    mlx_config_from_env().backend.label()
}

/// Runs the macro and micro workers in parallel, then has whichever finished
/// first condense both outputs into one summary. `subject` names the stock.
pub fn analyze_company_workers<FUpdate>(
    purpose: Purpose,
    subject: &str,
    sheet: Sheet,
    on_update: FUpdate,
) -> Result<(), Box<dyn Error>>
where
    FUpdate: FnMut(AnalysisUpdate),
{
    let mut config = mlx_config_from_env();
    config.purpose = purpose;

    // Make sure the server is up before fanning out workers, so the first
    // request doesn't race the model load.
    config.llama_instances = start_instances(&config)?;

    run_parallel_workers(
        &config,
        subject,
        sheet,
        |config, prompt, on_chunk| {
            run_mlx_generation(config, prompt, on_chunk).map_err(|err| err.to_string())
        },
        on_update,
    );
    Ok(())
}

/// Starts every server instance at once and returns how many are usable. The
/// first one is required; without the others (no GPU memory left, say) the
/// workers share it.
fn start_instances(config: &MlxConfig) -> Result<usize, Box<dyn Error>> {
    let results: Vec<Result<(), String>> = thread::scope(|scope| {
        let handles: Vec<_> = (0..config.llama_instances)
            .map(|instance| {
                let config = config.for_instance(instance);
                scope.spawn(move || {
                    ensure_server_started(&config)
                        .map(|_| ())
                        .map_err(|err| err.to_string())
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| {
                handle
                    .join()
                    .unwrap_or_else(|_| Err("server startup panicked".to_string()))
            })
            .collect()
    });

    let mut usable = 0;
    for (instance, result) in results.into_iter().enumerate() {
        match result {
            Ok(()) => usable += 1,
            Err(err) if instance == 0 => return Err(io::Error::other(err).into()),
            Err(_) => break,
        }
    }
    Ok(usable)
}

/// Starts every model instance the dashboard's workers use.
pub fn preload_worker_models() -> Result<(), Box<dyn Error>> {
    let config = mlx_config_from_env();
    start_instances(&config)?;
    Ok(())
}

fn preload_mlx_model<FStatus>(mut on_status: FStatus) -> Result<(), Box<dyn Error>>
where
    FStatus: FnMut(&str),
{
    let config = mlx_config_from_env();
    on_status(&format!(
        "Starting {} server with model {}...",
        config.backend.label(),
        config.model
    ));
    ensure_server_started(&config)?;
    on_status(&format!("{} server ready.", config.backend.label()));
    Ok(())
}

/// One turn of a conversation for [`chat_stream`].
#[derive(Clone, Debug)]
pub struct ChatMessage {
    pub role: &'static str,
    pub content: String,
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: "system",
            content: content.into(),
        }
    }
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: "user",
            content: content.into(),
        }
    }
    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: "assistant",
            content: content.into(),
        }
    }
}

/// Starts the configured LLM server if needed, with status lines.
pub fn ensure_llm_ready<FStatus>(on_status: FStatus) -> Result<(), Box<dyn Error>>
where
    FStatus: FnMut(&str),
{
    preload_mlx_model(on_status)
}

/// Streams a reply to a multi-turn conversation. `on_chunk` also receives
/// the trailing token/speed summary; the returned text has it removed.
pub fn chat_stream<FChunk>(
    purpose: Purpose,
    messages: &[ChatMessage],
    max_tokens: u32,
    on_chunk: FChunk,
) -> Result<String, Box<dyn Error>>
where
    FChunk: FnMut(&str),
{
    let mut config = mlx_config_from_env();
    config.max_tokens = max_tokens;
    config.purpose = purpose;
    let messages = Value::Array(
        messages
            .iter()
            .map(|message| json!({"role": message.role, "content": message.content}))
            .collect(),
    );
    let body = build_chat_body(&config, messages);
    let text = run_chat_generation(&config, body, on_chunk)?;
    Ok(strip_generation_footer(&text))
}

/// One non-streamed answer to a single prompt, with thinking off.
pub fn complete_once(
    purpose: Purpose,
    prompt: &str,
    max_tokens: u32,
) -> Result<String, Box<dyn Error>> {
    complete(purpose, prompt, max_tokens, None)
}

/// The same, in the form of a llama.cpp grammar. Other servers ignore the
/// grammar, so the prompt has to describe the form too.
pub fn complete_in_form(
    purpose: Purpose,
    prompt: &str,
    max_tokens: u32,
    grammar: &str,
) -> Result<String, Box<dyn Error>> {
    complete(purpose, prompt, max_tokens, Some(grammar))
}

fn complete(
    purpose: Purpose,
    prompt: &str,
    max_tokens: u32,
    grammar: Option<&str>,
) -> Result<String, Box<dyn Error>> {
    let mut config = mlx_config_from_env();
    config.max_tokens = max_tokens;
    config.purpose = purpose;
    config.enable_thinking = false;
    // These calls judge news, so the same input should get the same answer.
    config.temperature = 0.0;
    config.grammar = grammar.map(str::to_string);
    let text = run_mlx_generation(&config, prompt, |_| {})?;
    Ok(strip_generation_footer(&text))
}

/// The value of a `NAME: value` line in a model's answer, without markdown.
pub fn answer_field<'a>(answer: &'a str, name: &str) -> Option<&'a str> {
    answer.lines().find_map(|line| {
        let (label, value) = line.split_once(':')?;
        label
            .trim_matches(|letter: char| !letter.is_alphanumeric())
            .eq_ignore_ascii_case(name)
            .then(|| value.trim_matches(['*', ' ', '.']))
    })
}

/// The `SCORE:` line of a model's answer, from 0 to 10. The model sometimes
/// answers with a band like "6-8" or with "8/10"; the first number counts.
pub fn answer_score(answer: &str) -> Option<u8> {
    let score: u8 = answer_field(answer, "SCORE")?
        .split(|letter: char| !letter.is_ascii_digit())
        .next()?
        .parse()
        .ok()?;
    Some(score.min(10))
}

/// Stops the LLM server, if this program started it. Call this on graceful
/// shutdown so you don't leave an orphaned process holding the model in
/// memory after your program exits.
pub fn shutdown_mlx_server() {
    MLX_SERVER_SHUTTING_DOWN.store(true, Ordering::SeqCst);

    for server in &MLX_SERVERS {
        if let Ok(mut guard) = server.lock()
            && let Some(handle) = guard.take()
            && let Some(mut child) = handle.child
        {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Reads the first set variable among `names`, ignoring empty values.
fn first_env(names: &[&str]) -> Option<String> {
    names
        .iter()
        .filter_map(|name| std::env::var(name).ok())
        .map(|value| value.trim().to_string())
        .find(|value| !value.is_empty())
}

fn mlx_config_from_env() -> MlxConfig {
    let backend = first_env(&["ROMINALS_LLM_BACKEND"])
        .as_deref()
        .and_then(parse_backend)
        .unwrap_or_else(default_backend);
    let python_bin = first_env(&["ROMINALS_MLX_PYTHON_BIN"])
        .unwrap_or_else(|| DEFAULT_MLX_PYTHON_BIN.to_string());
    let ollama_bin =
        first_env(&["ROMINALS_OLLAMA_BIN"]).unwrap_or_else(|| DEFAULT_OLLAMA_BIN.to_string());
    let base_url_override = first_env(&["ROMINALS_LLM_BASE_URL"]);
    let api_key = first_env(&["ROMINALS_LLM_API_KEY"]);
    let llama_server_bin = first_env(&["ROMINALS_LLAMA_SERVER_BIN"])
        .unwrap_or_else(|| DEFAULT_LLAMA_SERVER_BIN.to_string());
    let llama_model_path = first_env(&["ROMINALS_LLAMA_MODEL_PATH"]);
    let llama_server_args = first_env(&["ROMINALS_LLAMA_SERVER_ARGS"])
        .unwrap_or_else(|| DEFAULT_LLAMA_SERVER_ARGS.to_string())
        .split_whitespace()
        .map(str::to_string)
        .collect();
    let llama_instances = if backend == LlmBackend::LlamaCpp {
        first_env(&["ROMINALS_LLAMA_INSTANCES"])
            .and_then(|raw| raw.parse::<usize>().ok())
            .unwrap_or(DEFAULT_LLAMA_INSTANCES)
            .clamp(1, MLX_SERVERS.len())
    } else {
        1
    };
    // ROMINALS_MLX_MODEL names an MLX-format model, which other backends
    // can't load, so it only applies to the MLX backend.
    let model =
        match backend {
            LlmBackend::Mlx => first_env(&["ROMINALS_LLM_MODEL", "ROMINALS_MLX_MODEL"])
                .unwrap_or_else(|| DEFAULT_MLX_MODEL.to_string()),
            LlmBackend::Ollama => first_env(&["ROMINALS_LLM_MODEL"])
                .unwrap_or_else(|| DEFAULT_OLLAMA_MODEL.to_string()),
            LlmBackend::LlamaCpp => first_env(&["ROMINALS_LLM_MODEL"])
                .or_else(|| llama_model_path.as_deref().and_then(model_name_from_path))
                .unwrap_or_else(|| DEFAULT_OPENAI_MODEL.to_string()),
            LlmBackend::OpenAiCompatible => first_env(&["ROMINALS_LLM_MODEL"])
                .unwrap_or_else(|| DEFAULT_OPENAI_MODEL.to_string()),
        };
    let max_tokens = first_env(&["ROMINALS_LLM_MAX_TOKENS", "ROMINALS_MLX_MAX_TOKENS"])
        .and_then(|raw| raw.parse::<u32>().ok())
        .unwrap_or(DEFAULT_MLX_MAX_TOKENS);
    let temperature = first_env(&["ROMINALS_LLM_TEMPERATURE", "ROMINALS_MLX_TEMPERATURE"])
        .and_then(|raw| raw.parse::<f32>().ok())
        .unwrap_or(DEFAULT_MLX_TEMPERATURE);
    let parallel_workers = first_env(&[
        "ROMINALS_LLM_PARALLEL_WORKERS",
        "ROMINALS_MLX_PARALLEL_WORKERS",
    ])
    .and_then(|raw| raw.parse::<usize>().ok())
    .filter(|value| *value > 0)
    .unwrap_or(DEFAULT_MLX_PARALLEL_WORKERS);
    let max_concurrent = first_env(&["ROMINALS_LLM_MAX_CONCURRENT"])
        .and_then(|raw| raw.parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_LLM_MAX_CONCURRENT);
    let enable_thinking = first_env(&[
        "ROMINALS_LLM_ENABLE_THINKING",
        "ROMINALS_MLX_ENABLE_THINKING",
    ])
    .as_deref()
    .and_then(parse_env_bool)
    .unwrap_or(DEFAULT_MLX_ENABLE_THINKING);

    MlxConfig {
        backend,
        python_bin,
        ollama_bin,
        base_url_override,
        api_key,
        llama_server_bin,
        llama_model_path,
        llama_server_args,
        llama_instances,
        instance: 0,
        purpose: Purpose::User,
        model,
        max_tokens,
        temperature,
        parallel_workers,
        max_concurrent,
        enable_thinking,
        grammar: None,
    }
}

/// `C:\models\Qwen3.5-4B-Q4_K_M.gguf` -> `Qwen3.5-4B-Q4_K_M`.
fn model_name_from_path(path: &str) -> Option<String> {
    Path::new(path)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .map(str::to_string)
}

/// Turns a host such as `127.0.0.1:11434`, `0.0.0.0:11434` or
/// `http://localhost:11434/` into a base URL a client can connect to.
fn normalize_base_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    let with_scheme = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };
    // A server bound to every interface is still reached through loopback.
    let connectable = with_scheme.replacen("://0.0.0.0", "://127.0.0.1", 1);
    match connectable.strip_suffix("/v1") {
        Some(stripped) => stripped.to_string(),
        None => connectable,
    }
}

impl MlxConfig {
    fn for_instance(&self, instance: usize) -> Self {
        Self {
            instance,
            ..self.clone()
        }
    }
}

/// Instance 0 uses `base_url`; each later one uses the next port up.
fn instance_base_url(base_url: &str, instance: usize) -> Option<String> {
    if instance == 0 {
        return Some(base_url.to_string());
    }
    let (host, port) = host_and_port(base_url)?;
    let port = port.checked_add(u16::try_from(instance).ok()?)?;
    let scheme = base_url.split("://").next()?;
    Some(format!("{scheme}://{host}:{port}"))
}

fn resolve_base_url(config: &MlxConfig) -> String {
    if let Some(url) = &config.base_url_override {
        return normalize_base_url(url);
    }
    match config.backend {
        LlmBackend::Mlx => {
            let port = first_env(&["ROMINALS_MLX_SERVER_PORT"])
                .and_then(|raw| raw.parse::<u16>().ok())
                .unwrap_or(DEFAULT_MLX_SERVER_PORT);
            format!("http://127.0.0.1:{port}")
        }
        LlmBackend::Ollama => first_env(&["OLLAMA_HOST"])
            .map(|host| normalize_base_url(&host))
            .unwrap_or_else(|| DEFAULT_OLLAMA_BASE_URL.to_string()),
        LlmBackend::LlamaCpp => DEFAULT_LLAMA_BASE_URL.to_string(),
        LlmBackend::OpenAiCompatible => DEFAULT_OPENAI_BASE_URL.to_string(),
    }
}

/// `http://127.0.0.1:8080` -> (`127.0.0.1`, 8080).
fn host_and_port(base_url: &str) -> Option<(String, u16)> {
    let authority = base_url.split("://").nth(1)?.split('/').next()?;
    let (host, port) = authority.rsplit_once(':')?;
    Some((host.to_string(), port.parse().ok()?))
}

/// Keeps a server process we start from opening its own console window on
/// Windows, and from writing into the TUI's console.
fn detach_console(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = command;
}

/// Starts a server process with its output in `<temp>/<log_name>`, so a
/// failed model load can be diagnosed without writing over the TUI.
fn spawn_server(
    mut command: Command,
    install_hint: &str,
    log_name: &str,
) -> Result<Child, Box<dyn Error>> {
    let log_path = std::env::temp_dir().join(log_name);
    match std::fs::File::create(&log_path).and_then(|file| Ok((file.try_clone()?, file))) {
        Ok((stdout_log, stderr_log)) => {
            command.stdout(stdout_log).stderr(stderr_log);
        }
        Err(_) => {
            command.stdout(Stdio::null()).stderr(Stdio::null());
        }
    }
    detach_console(&mut command);
    let child = command.spawn().map_err(|err| -> Box<dyn Error> {
        if err.kind() == io::ErrorKind::NotFound {
            io::Error::other(install_hint.to_string()).into()
        } else {
            err.into()
        }
    })?;
    kill_on_exit::register(&child);
    Ok(child)
}

/// Ties servers we start to this process's lifetime. The normal shutdown
/// path kills them explicitly, but that never runs if the terminal window is
/// closed or the process is killed. On Windows every child joins a job
/// object flagged KILL_ON_JOB_CLOSE; the OS closes the job handle when this
/// process ends for any reason, which terminates the children with it.
mod kill_on_exit {
    use std::process::Child;

    #[cfg(windows)]
    pub(super) fn register(child: &Child) {
        use std::os::windows::io::AsRawHandle;
        use std::sync::OnceLock;
        use windows_sys::Win32::Foundation::HANDLE;
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };

        struct Job(HANDLE);
        // The handle is only ever passed to thread-safe kernel calls.
        unsafe impl Send for Job {}
        unsafe impl Sync for Job {}

        static JOB: OnceLock<Option<Job>> = OnceLock::new();
        let job = JOB.get_or_init(|| {
            // SAFETY: plain Win32 calls with valid arguments; a null handle
            // means failure and is checked before use.
            unsafe {
                let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if handle.is_null() {
                    return None;
                }
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let ok = SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const std::ffi::c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                if ok == 0 { None } else { Some(Job(handle)) }
            }
        });
        if let Some(job) = job {
            // SAFETY: both handles are valid for the duration of the call.
            unsafe {
                AssignProcessToJobObject(job.0, child.as_raw_handle() as HANDLE);
            }
        }
    }

    #[cfg(not(windows))]
    pub(super) fn register(_child: &Child) {}
}

/// Finds or starts the config's server instance exactly once (guarded by its
/// mutex) and blocks until it responds to health checks. Every subsequent
/// call -- from any worker thread -- just returns the server's base URL.
fn ensure_server_started(config: &MlxConfig) -> Result<String, Box<dyn Error>> {
    if MLX_SERVER_SHUTTING_DOWN.load(Ordering::SeqCst) {
        return Err(io::Error::other("LLM server shutdown in progress").into());
    }

    let mut guard = MLX_SERVERS[config.instance]
        .lock()
        .map_err(|_| io::Error::other("LLM server lock poisoned"))?;

    if let Some(handle) = guard.as_ref() {
        return Ok(handle.base_url.clone());
    }

    let base_url = resolve_base_url(config);
    let base_url = instance_base_url(&base_url, config.instance)
        .ok_or_else(|| io::Error::other(format!("Can't read host and port from {base_url}")))?;

    let mut child = match config.backend {
        LlmBackend::Mlx => {
            if !cfg!(target_os = "macos") {
                return Err(io::Error::other(
                    "The MLX backend runs only on macOS with Apple Silicon. \
                     Set ROMINALS_LLM_BACKEND=ollama (or openai) instead.",
                )
                .into());
            }
            let mut command = Command::new(&config.python_bin);
            command
                .args([
                    "-m",
                    "mlx_lm.server",
                    "--model",
                    config.model.as_str(),
                    "--port",
                ])
                .arg(
                    port_of(&base_url)
                        .unwrap_or(DEFAULT_MLX_SERVER_PORT)
                        .to_string(),
                );
            Some(spawn_server(
                command,
                &format!(
                    "'{}' was not found. Install Python, then run: {} -m pip install mlx-lm",
                    config.python_bin, config.python_bin
                ),
                "rominals-mlx-server.log",
            )?)
        }
        LlmBackend::Ollama => {
            if server_responds(&base_url, config.api_key.as_deref()) {
                None
            } else {
                let mut command = Command::new(&config.ollama_bin);
                command.arg("serve");
                if let Some(host) = base_url.split("://").nth(1) {
                    command.env("OLLAMA_HOST", host);
                }
                Some(spawn_server(
                    command,
                    "Ollama was not found. Install it (on Windows: winget install Ollama.Ollama), \
                     or set ROMINALS_OLLAMA_BIN to the full path of ollama.exe.",
                    "rominals-ollama.log",
                )?)
            }
        }
        LlmBackend::LlamaCpp => {
            // Reuse a server that is already up (or still loading) instead
            // of starting a second copy of the model on the GPU.
            if server_listening(&base_url) {
                None
            } else {
                Some(spawn_llama_server(config, &base_url)?)
            }
        }
        LlmBackend::OpenAiCompatible => {
            if !server_responds(&base_url, config.api_key.as_deref()) {
                return Err(io::Error::other(format!(
                    "No OpenAI-compatible server answered at {base_url}. Start it first \
                     (LM Studio or llama-server), or set ROMINALS_LLM_BASE_URL."
                ))
                .into());
            }
            None
        }
    };

    let stop_child = |child: Option<Child>| {
        if let Some(mut child) = child {
            let _ = child.kill();
            let _ = child.wait();
        }
    };

    if MLX_SERVER_SHUTTING_DOWN.load(Ordering::SeqCst) {
        stop_child(child);
        return Err(io::Error::other("LLM server shutdown in progress").into());
    }

    if (child.is_some() || config.backend == LlmBackend::LlamaCpp)
        && let Err(err) = wait_for_server_ready(&base_url, config, &mut child)
    {
        stop_child(child);
        return Err(err);
    }

    if config.backend == LlmBackend::Ollama
        && let Err(err) = ensure_ollama_model_available(&base_url, &config.model)
    {
        stop_child(child);
        return Err(err);
    }

    *guard = Some(MlxServerHandle {
        child,
        base_url: base_url.clone(),
    });

    Ok(base_url)
}

fn port_of(base_url: &str) -> Option<u16> {
    base_url
        .rsplit(':')
        .next()
        .and_then(|tail| tail.split('/').next())
        .and_then(|port| port.parse::<u16>().ok())
}

fn probe_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(PROBE_TIMEOUT)
        .timeout(PROBE_TIMEOUT)
        .build()
}

fn with_auth(request: ureq::Request, api_key: Option<&str>) -> ureq::Request {
    match api_key {
        Some(key) => request.set("Authorization", &format!("Bearer {key}")),
        None => request,
    }
}

fn server_responds(base_url: &str, api_key: Option<&str>) -> bool {
    let request = probe_agent().get(&format!("{base_url}/v1/models"));
    with_auth(request, api_key).call().is_ok()
}

/// True when anything answers HTTP at `base_url`, including llama-server's
/// 503 "Loading model" while a model is still loading.
fn server_listening(base_url: &str) -> bool {
    match probe_agent().get(&format!("{base_url}/health")).call() {
        Ok(_) | Err(ureq::Error::Status(..)) => true,
        Err(ureq::Error::Transport(_)) => false,
    }
}

/// llama-server answers `/health` with 200 only once the model is loaded.
fn llama_server_ready(base_url: &str) -> bool {
    probe_agent()
        .get(&format!("{base_url}/health"))
        .call()
        .is_ok()
}

fn spawn_llama_server(config: &MlxConfig, base_url: &str) -> Result<Child, Box<dyn Error>> {
    let model_path = config.llama_model_path.as_deref().ok_or_else(|| {
        io::Error::other(format!(
            "Nothing is serving at {base_url}. Set ROMINALS_LLAMA_MODEL_PATH to a .gguf \
             file so Rominals can start llama-server, or start it yourself."
        ))
    })?;
    if !Path::new(model_path).is_file() {
        return Err(io::Error::other(format!("Model file not found: {model_path}")).into());
    }
    let (host, port) = host_and_port(base_url)
        .ok_or_else(|| io::Error::other(format!("Can't read host and port from {base_url}")))?;

    let mut command = Command::new(&config.llama_server_bin);
    command
        .arg("-m")
        .arg(model_path)
        .arg("--host")
        .arg(host)
        .arg("--port")
        .arg(port.to_string())
        .args(&config.llama_server_args);
    spawn_server(
        command,
        "llama-server was not found. Install llama.cpp (winget install ggml.llamacpp), \
         or set ROMINALS_LLAMA_SERVER_BIN to the full path of llama-server.exe.",
        &match config.instance {
            0 => "rominals-llama-server.log".to_string(),
            instance => format!("rominals-llama-server-{}.log", instance + 1),
        },
    )
}

fn wait_for_server_ready(
    base_url: &str,
    config: &MlxConfig,
    child: &mut Option<Child>,
) -> Result<(), Box<dyn Error>> {
    for _ in 0..MLX_SERVER_READY_RETRIES {
        if MLX_SERVER_SHUTTING_DOWN.load(Ordering::SeqCst) {
            return Err(io::Error::other("LLM server shutdown in progress").into());
        }
        let ready = match config.backend {
            LlmBackend::LlamaCpp => llama_server_ready(base_url),
            _ => server_responds(base_url, config.api_key.as_deref()),
        };
        if ready {
            return Ok(());
        }
        // A server that already exited (out of GPU memory, bad flags) will
        // never answer, so don't wait out the full timeout.
        if let Some(status) = child.as_mut().and_then(|child| child.try_wait().ok()?) {
            return Err(io::Error::other(format!(
                "{} server for {base_url} exited while starting ({status}). See its log in {}",
                config.backend.label(),
                std::env::temp_dir().display()
            ))
            .into());
        }
        thread::sleep(Duration::from_millis(MLX_SERVER_READY_POLL_MS));
    }
    Err(io::Error::other(format!(
        "{} server did not become ready at {base_url} in time",
        config.backend.label()
    ))
    .into())
}

/// Ollama answers requests for a model that isn't downloaded with an error,
/// so check up front and say how to fix it.
fn ensure_ollama_model_available(base_url: &str, model: &str) -> Result<(), Box<dyn Error>> {
    let tags: Value = probe_agent()
        .get(&format!("{base_url}/api/tags"))
        .call()
        .map_err(|err| io::Error::other(format!("Could not list Ollama models: {err}")))?
        .into_json()?;
    if ollama_tags_include(&tags, model) {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "Ollama model '{model}' is not downloaded. Run: ollama pull {model}"
        ))
        .into())
    }
}

fn ollama_tags_include(tags: &Value, model: &str) -> bool {
    let wanted = model.trim();
    let wanted_latest = format!("{wanted}:latest");
    tags["models"]
        .as_array()
        .map(|models| {
            models.iter().any(|entry| {
                ["name", "model"].iter().any(|key| {
                    entry[*key]
                        .as_str()
                        .is_some_and(|name| name == wanted || name == wanted_latest)
                })
            })
        })
        .unwrap_or(false)
}

/// `generate` runs one prompt; tests swap in a fake model.
fn run_parallel_workers<FGenerate, FUpdate>(
    config: &MlxConfig,
    subject: &str,
    sheet: Sheet,
    generate: FGenerate,
    mut on_update: FUpdate,
) where
    FGenerate: Fn(&MlxConfig, &str, &mut dyn FnMut(&str)) -> Result<String, String>
        + Send
        + Sync
        + 'static,
    FUpdate: FnMut(AnalysisUpdate),
{
    let (tx, rx) = mpsc::channel::<WorkerEvent>();
    // Every worker sends its finished sections here. The first one to finish
    // takes the receiver, which makes it the one that condenses them all.
    let (section_tx, section_rx) = mpsc::channel::<WorkerResult>();
    let summary_role = Arc::new(Mutex::new(Some(section_rx)));
    let generate = Arc::new(generate);
    let parallel_workers = effective_parallel_workers(config.parallel_workers);
    let next_index = Arc::new(AtomicUsize::new(0));
    let sheet = Arc::new(sheet);

    for _ in 0..parallel_workers {
        let tx = tx.clone();
        let section_tx = section_tx.clone();
        let summary_role = Arc::clone(&summary_role);
        let generate = Arc::clone(&generate);
        let config = config.clone();
        let subject = subject.to_string();
        let sheet = Arc::clone(&sheet);
        let next_index = Arc::clone(&next_index);

        thread::spawn(move || {
            let mut condenser = None;
            loop {
                let index = next_index.fetch_add(1, Ordering::Relaxed);
                if index >= SECTIONS.len() {
                    break;
                }

                let section = &SECTIONS[index];
                // Each section has its own model instance when there are enough.
                let config = config.for_instance(index % config.llama_instances);
                // Another HTTP request to the server that is already running.
                let output =
                    write_section(&config, &subject, &sheet, section, &*generate, |text| {
                        let _ = tx.send(WorkerEvent::StreamChunk { index, chunk: text });
                    });
                let result = WorkerResult { index, output };

                if let Some(sections) = summary_role
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take()
                {
                    condenser = Some((section.title, sections, config.clone()));
                }
                let _ = section_tx.send(result.clone());
                let _ = tx.send(WorkerEvent::Complete(result));
            }

            // Closes once every worker is out of sections, even if one
            // panicked, so the wait below always ends.
            drop(section_tx);
            if let Some((worker_title, sections, config)) = condenser {
                let sections: Vec<WorkerResult> = sections.iter().collect();
                let _ = tx.send(WorkerEvent::Summary(SummaryUpdate::Started {
                    worker_title: worker_title.to_string(),
                }));
                let summary = condense_sections(&subject, &sheet, &sections, |prompt, layout| {
                    let mut config = config.clone();
                    config.enable_thinking = false;
                    config.max_tokens = config.max_tokens.max(SUMMARY_MAX_TOKENS_FLOOR);
                    generate_checked(&config, prompt, layout, None, &*generate, |text| {
                        let _ = tx.send(WorkerEvent::Summary(SummaryUpdate::Chunk(text)));
                    })
                });
                let _ = tx.send(WorkerEvent::Summary(SummaryUpdate::Complete(summary)));
            }
        });
    }
    drop(tx);
    drop(section_tx);

    for event in rx {
        match event {
            WorkerEvent::StreamChunk { index, chunk } => {
                on_update(AnalysisUpdate::Chunk(WorkerSectionChunk {
                    index,
                    title: SECTIONS[index].title.to_string(),
                    chunk,
                }));
            }
            WorkerEvent::Complete(WorkerResult { index, output }) => {
                on_update(AnalysisUpdate::Section(WorkerSectionOutput {
                    index,
                    title: SECTIONS[index].title.to_string(),
                    content: output.map_or_else(
                        |err| format!("Section failed: {err}"),
                        |checked| checked.text,
                    ),
                }));
            }
            WorkerEvent::Summary(update) => on_update(AnalysisUpdate::Summary(update)),
        }
    }
}

/// How `run_parallel_workers` asks the model.
type Generate<'a> = dyn Fn(&MlxConfig, &str, &mut dyn FnMut(&str)) -> Result<String, String> + 'a;

/// Asks for an answer in the layout and checks it while it comes in, so that
/// `on_text` only gets lines that match the facts. Asks once more when no
/// line did.
fn generate_checked(
    config: &MlxConfig,
    prompt: &str,
    layout: Layout,
    scope: Option<Scope>,
    generate: &Generate,
    mut on_text: impl FnMut(String),
) -> Result<Checked, String> {
    const TRIES: usize = 2;
    let mut config = config.clone();
    config.grammar = Some(layout.grammar());
    let mut prompt = prompt.to_string();
    for _ in 0..TRIES {
        let mut checker = Checker::new(layout);
        let answer = generate(&config, &prompt, &mut |chunk| {
            // Thinking can't be told from the answer until it is over.
            if config.enable_thinking || is_generation_footer(chunk) {
                return;
            }
            let text = checker.push(chunk);
            if !text.is_empty() {
                on_text(text);
            }
        })?;
        if config.enable_thinking {
            checker.push(&final_answer(&answer));
        }
        let checked = checker.finish(scope);
        if checked.points > 0 {
            return Ok(checked);
        }
        prompt.push_str(
            "\n\nNo line of your last answer could be used. Keep to the layout, copy numbers \
exactly, and end every point with the numbers of its facts in square brackets.",
        );
    }
    Err("no point of the model's answer matched the data".to_string())
}

fn write_section(
    config: &MlxConfig,
    subject: &str,
    sheet: &Sheet,
    section: &Section,
    generate: &Generate,
    on_text: impl FnMut(String),
) -> Result<Checked, String> {
    let ids = sheet.ids(section.scope);
    if ids.is_empty() {
        return Err("no data could be loaded for it".to_string());
    }
    let layout = Layout {
        sheet,
        headings: &SECTION_HEADINGS,
        ids: &ids,
        subject,
    };
    let prompt = build_section_prompt(section, layout);
    generate_checked(
        config,
        &prompt,
        layout,
        Some(section.scope),
        generate,
        on_text,
    )
}

/// Condenses the sections that succeeded. If only some did, the summary says
/// which one is missing; if none did, there is nothing to condense.
fn condense_sections(
    subject: &str,
    sheet: &Sheet,
    sections: &[WorkerResult],
    generate: impl FnOnce(&str, Layout) -> Result<Checked, String>,
) -> Result<String, String> {
    let mut analyses = Vec::new();
    let mut failures = Vec::new();
    for (index, Section { title, .. }) in SECTIONS.iter().enumerate() {
        let output = sections.iter().find(|section| section.index == index);
        match output.map(|section| &section.output) {
            Some(Ok(checked)) => analyses.push((*title, checked)),
            Some(Err(err)) => failures.push(format!("{title} ({err})")),
            None => failures.push(format!("{title} (no output)")),
        }
    }

    if analyses.is_empty() {
        return Err(format!("no analysis to condense: {}", failures.join("; ")));
    }
    let mut ids: Vec<usize> = analyses
        .iter()
        .flat_map(|(_, checked)| checked.ids.iter().copied())
        .collect();
    ids.sort_unstable();
    let layout = Layout {
        sheet,
        headings: &SUMMARY_HEADINGS,
        ids: &ids,
        subject,
    };
    let summary = generate(&build_summary_prompt(&analyses, layout), layout)?.text;
    if failures.is_empty() {
        Ok(summary)
    } else {
        Ok(format!(
            "Partial summary. Missing: {}\n\n{summary}",
            failures.join("; ")
        ))
    }
}

/// Model output without its reasoning block and token-count footer.
fn final_answer(text: &str) -> String {
    let answer = match text.rfind("</think>") {
        Some(end) => &text[end + "</think>".len()..],
        // Cut off mid-reasoning: there is no answer.
        None if text.trim_start().starts_with("<think>") => "",
        None => text,
    };
    strip_generation_footer(answer)
}

fn effective_parallel_workers(requested_workers: usize) -> usize {
    let max_allowed = MAX_MLX_PARALLEL_WORKERS.min(SECTIONS.len());
    requested_workers.clamp(1, max_allowed)
}

/// The facts come before the task: a small model follows best what it read
/// last.
fn build_section_prompt(section: &Section, layout: Layout) -> String {
    format!(
        "You are a careful stock analyst. Say what is good and what is wrong about {subject}, \
looking only at the {view}.\n\
\n\
{facts}\n\
\n\
WHAT TO LOOK FOR\n{guide}\n\
\n\
RULES\n{RULES}\n\
- Every point is one plain sentence under 25 words: the fact, then what it means for the company or \
its shares.\n\
- Choose the facts that matter most, the strongest first. Use each fact once.\n\
- End every point with the numbers of the facts it uses in square brackets, such as [{example}].\n\
- WATCH is what comes next and could change the picture: a date, an unclear headline or a price level \
in the facts.\n\
- If there are no facts for a heading, write \"- none\" under it.\n\
\n\
ANSWER IN EXACTLY THIS LAYOUT\n{form}",
        subject = layout.subject,
        view = match section.scope {
            Scope::Macro => "economy, its sector and the market",
            Scope::Micro => "company and its shares",
        },
        facts = layout.sheet.listed(layout.ids),
        guide = section.guide,
        example = layout.ids.first().unwrap_or(&1),
        form = layout.described(),
    )
}

fn build_summary_prompt(analyses: &[(&str, &Checked)], layout: Layout) -> String {
    let points = analyses
        .iter()
        .map(|(title, checked)| format!("{title}:\n{}", checked.cited.trim_end()))
        .collect::<Vec<_>>()
        .join("\n\n");
    let facts_of = |scope| {
        let ids: Vec<usize> = layout
            .sheet
            .ids(scope)
            .into_iter()
            .filter(|id| layout.ids.contains(id))
            .collect();
        layout.sheet.listed(&ids)
    };
    format!(
        "You are condensing checked research on {subject} into one summary for an investor.\n\
\n\
MACRO FACTS\n{macro_facts}\n\
\n\
COMPANY FACTS\n{micro_facts}\n\
\n\
CHECKED POINTS\n{points}\n\
\n\
RULES\n{RULES}\n\
- Every point is one plain sentence under 30 words, and ends with the numbers of the facts it uses \
in square brackets.\n\
- BOTTOM LINE names the strongest good fact, then \"but\", then the strongest bad fact.\n\
- HOW THEY CONNECT names one macro fact and one company fact, and says how the first helps or \
hurts the second.\n\
- WATCH is what comes next and could change the picture.\n\
\n\
ANSWER IN EXACTLY THIS LAYOUT\n{form}",
        subject = layout.subject,
        macro_facts = facts_of(Scope::Macro),
        micro_facts = facts_of(Scope::Micro),
        form = layout.described(),
    )
}

/// The token count that ends every answer.
pub(crate) fn is_generation_footer(chunk: &str) -> bool {
    chunk.starts_with("\n\n[") && chunk.contains("tokens generated in")
}

fn strip_generation_footer(text: &str) -> String {
    let trimmed = text.trim();
    if let Some(start) = trimmed.rfind("\n\n[") {
        let footer = &trimmed[start + 2..];
        if footer.starts_with('[')
            && footer.contains("tokens generated in")
            && footer.ends_with("tokens/sec]")
        {
            return trimmed[..start].trim().to_string();
        }
    }
    trimmed.to_string()
}

/// One event out of an OpenAI-style Server-Sent-Events stream. mlx_lm.server
/// (like most reasoning-model APIs) puts thinking text and the final
/// answer in two SEPARATE delta fields -- `reasoning_content` (sometimes
/// `reasoning`) vs `content` -- rather than one combined text stream. Both
/// are real model output; we surface both.
enum SseEvent {
    Reasoning(String),
    Content(String),
    /// Token-count summary the server sends (when asked via
    /// stream_options.include_usage) -- usually in a final chunk with an
    /// empty choices array, right before [DONE].
    Usage {
        completion_tokens: u64,
    },
    Done,
}

/// Parses a single line of an `mlx_lm.server` streaming response. Checks
/// for reasoning text first (checking both common field names, since this
/// isn't fully standardized across server builds), then falls back to the
/// regular content field. Blank lines, keepalive comment lines, and
/// role-only deltas are ignored -- those are SSE/API protocol framing, not
/// model output.
fn parse_sse_line(line: &str) -> Option<SseEvent> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }

    let data = trimmed.strip_prefix("data: ")?;
    if data == "[DONE]" {
        return Some(SseEvent::Done);
    }

    let parsed: Value = serde_json::from_str(data).ok()?;

    if let Some(completion_tokens) = parsed
        .get("usage")
        .and_then(|usage| usage.get("completion_tokens"))
        .and_then(|value| value.as_u64())
    {
        return Some(SseEvent::Usage { completion_tokens });
    }

    let delta = &parsed["choices"][0]["delta"];

    for reasoning_key in ["reasoning_content", "reasoning"] {
        if let Some(text) = delta.get(reasoning_key).and_then(|v| v.as_str())
            && !text.is_empty()
        {
            return Some(SseEvent::Reasoning(text.to_string()));
        }
    }

    if let Some(text) = delta.get("content").and_then(|v| v.as_str())
        && !text.is_empty()
    {
        return Some(SseEvent::Content(text.to_string()));
    }

    None
}

fn build_generation_body(config: &MlxConfig, prompt: &str) -> Value {
    build_chat_body(config, json!([{"role": "user", "content": prompt}]))
}

fn build_chat_body(config: &MlxConfig, messages: Value) -> Value {
    let mut body = json!({
        "messages": messages,
        "max_tokens": config.max_tokens,
        "temperature": config.temperature,
        "stream": true,
        "stream_options": {"include_usage": true},
        "chat_template_kwargs": {"enable_thinking": config.enable_thinking}
    });
    // mlx_lm.server serves the model it was started with; Ollama and other
    // OpenAI-compatible servers pick the model from the request.
    if config.backend != LlmBackend::Mlx {
        body["model"] = json!(config.model);
    }
    // It would also forbid the thinking that comes before the answer.
    if let Some(grammar) = &config.grammar
        && config.backend == LlmBackend::LlamaCpp
        && !config.enable_thinking
    {
        body["grammar"] = json!(grammar);
    }
    body
}

/// Sends one generation request to the already-running LLM server and
/// streams back model output. If thinking is enabled, reasoning text and final
/// answer are surfaced in-order, with `<think>` / `</think>` markers wrapped
/// around reasoning chunks. If thinking is disabled, we request
/// `enable_thinking=false` via `chat_template_kwargs` so the server emits
/// answer-only content. SSE/JSON protocol framing (role markers, finish_reason,
/// keepalive lines, [DONE]) is stripped -- that's not model output.
fn run_mlx_generation<FChunk>(
    config: &MlxConfig,
    prompt: &str,
    on_chunk: FChunk,
) -> Result<String, Box<dyn Error>>
where
    FChunk: FnMut(&str),
{
    run_chat_generation(config, build_generation_body(config, prompt), on_chunk)
}

fn run_chat_generation<FChunk>(
    config: &MlxConfig,
    body: Value,
    mut on_chunk: FChunk,
) -> Result<String, Box<dyn Error>>
where
    FChunk: FnMut(&str),
{
    let base_url = ensure_server_started(config)?;
    let _permit = RequestPermit::acquire(config.max_concurrent, config.purpose)
        .ok_or_else(|| io::Error::other(SUPERSEDED))?;

    let request = ureq::post(&format!("{base_url}/v1/chat/completions"))
        .set("Content-Type", "application/json");
    let response = with_auth(request, config.api_key.as_deref())
        .send_json(body)
        .map_err(|err| {
            io::Error::other(format!(
                "{} server request failed: {err}",
                config.backend.label()
            ))
        })?;

    let mut reader = response.into_reader();
    let mut full_text = String::new();
    let mut byte_buffer = [0u8; 512];
    // SSE lines can arrive split across multiple socket reads; carry any
    // incomplete trailing line forward instead of dropping/mangling it.
    let mut pending_line = String::new();

    #[derive(PartialEq)]
    enum Mode {
        None,
        Reasoning,
        Content,
    }
    let mut mode = Mode::None;

    let emit = |text: &str, full_text: &mut String, on_chunk: &mut FChunk| {
        full_text.push_str(text);
        on_chunk(text);
    };

    // Timing + token bookkeeping for the "N tokens, X tokens/sec" summary.
    let generation_start = Instant::now();
    let mut chunk_count: u64 = 0;
    let mut usage_completion_tokens: Option<u64> = None;

    loop {
        let read_count = reader.read(&mut byte_buffer)?;
        if read_count == 0 {
            break;
        }
        // Closes the connection, which makes the server stop writing.
        if !config.purpose.is_wanted() {
            return Err(io::Error::other(SUPERSEDED).into());
        }

        pending_line.push_str(&String::from_utf8_lossy(&byte_buffer[..read_count]));

        while let Some(newline_pos) = pending_line.find('\n') {
            let line: String = pending_line.drain(..=newline_pos).collect();
            match parse_sse_line(&line) {
                Some(SseEvent::Reasoning(text)) => {
                    if !config.enable_thinking {
                        continue;
                    }
                    if mode != Mode::Reasoning {
                        emit("<think>\n", &mut full_text, &mut on_chunk);
                        mode = Mode::Reasoning;
                    }
                    chunk_count += 1;
                    emit(&text, &mut full_text, &mut on_chunk);
                }
                Some(SseEvent::Content(text)) => {
                    if mode == Mode::Reasoning {
                        emit("\n</think>\n\n", &mut full_text, &mut on_chunk);
                    }
                    mode = Mode::Content;
                    chunk_count += 1;
                    emit(&text, &mut full_text, &mut on_chunk);
                }
                Some(SseEvent::Usage { completion_tokens }) => {
                    usage_completion_tokens = Some(completion_tokens);
                }
                Some(SseEvent::Done) => {
                    pending_line.clear();
                }
                None => {}
            }
        }
    }

    // Handle a final line with no trailing newline, if the stream ended that way.
    match parse_sse_line(&pending_line) {
        Some(SseEvent::Reasoning(text)) if config.enable_thinking => {
            if mode != Mode::Reasoning {
                emit("<think>\n", &mut full_text, &mut on_chunk);
            }
            chunk_count += 1;
            emit(&text, &mut full_text, &mut on_chunk);
        }
        Some(SseEvent::Reasoning(_)) => {}
        Some(SseEvent::Content(text)) => {
            if mode == Mode::Reasoning {
                emit("\n</think>\n\n", &mut full_text, &mut on_chunk);
            }
            chunk_count += 1;
            emit(&text, &mut full_text, &mut on_chunk);
        }
        Some(SseEvent::Usage { completion_tokens }) => {
            usage_completion_tokens = Some(completion_tokens);
        }
        _ => {}
    }

    if full_text.is_empty() {
        return Err(io::Error::other("LLM server returned no output").into());
    }

    // Prefer the server's own token count (accurate); fall back to counting
    // streamed chunks (each is roughly, not exactly, one token) if the
    // server build doesn't send usage info.
    let elapsed_secs = generation_start.elapsed().as_secs_f64().max(0.001);
    let token_count = usage_completion_tokens.unwrap_or(chunk_count);
    let tokens_per_sec = token_count as f64 / elapsed_secs;
    let summary = format!(
        "\n\n[{token_count} tokens generated in {elapsed_secs:.2}s -- {tokens_per_sec:.1} tokens/sec]"
    );
    emit(&summary, &mut full_text, &mut on_chunk);

    Ok(full_text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guard::Lean;

    /// Facts 1 and 2 are macro, 3 and 4 about the company.
    fn sheet() -> Sheet {
        let mut sheet = Sheet::default();
        for (scope, lean, text) in [
            (Scope::Macro, Lean::Good, "Yields fell to 4.10%"),
            (Scope::Macro, Lean::Bad, "Its sector fell 1.20%"),
            (Scope::Micro, Lean::Good, "Revenue grew 15.06%"),
            (Scope::Micro, Lean::Bad, "The price is 38.01 times earnings"),
        ] {
            sheet.add(scope, lean, "data", text.to_string());
        }
        sheet.miss(Scope::Micro, "short interest");
        sheet
    }

    #[test]
    fn a_section_prompt_has_its_own_facts_the_rules_and_the_layout() {
        let sheet = sheet();
        let ids = sheet.ids(Scope::Micro);
        let prompt = build_section_prompt(
            &SECTIONS[1],
            Layout {
                sheet: &sheet,
                headings: &SECTION_HEADINGS,
                ids: &ids,
                subject: "AAPL (Apple Inc.)",
            },
        );
        assert!(prompt.contains("about AAPL (Apple Inc.)"));
        assert!(prompt.contains("GOOD FACTS\n[3] Revenue grew 15.06%"));
        assert!(prompt.contains("BAD FACTS\n[4] The price is 38.01 times earnings"));
        assert!(!prompt.contains("Yields fell") && prompt.contains(RULES));
        assert!(prompt.contains("WHAT'S WRONG:\n- up to 3 points, citing BAD FACTS only"));
    }

    #[test]
    fn only_llama_cpp_gets_the_grammar() {
        for (backend, thinking, sent) in [
            (LlmBackend::LlamaCpp, false, true),
            (LlmBackend::LlamaCpp, true, false),
            (LlmBackend::Ollama, false, false),
            (LlmBackend::OpenAiCompatible, false, false),
        ] {
            let mut config = test_config(backend);
            config.grammar = Some("root ::= \"x\"".to_string());
            config.enable_thinking = thinking;
            let body = build_generation_body(&config, "hi");
            assert_eq!(body.get("grammar").is_some(), sent, "{backend:?}");
        }
    }

    #[test]
    fn an_answer_without_a_usable_point_is_asked_for_once_more() {
        let run = |answers: [&'static str; 2]| {
            let mut config = test_config(LlmBackend::LlamaCpp);
            config.parallel_workers = 1;
            let asked = std::cell::RefCell::new(Vec::new());
            let sheet = sheet();
            let mut shown = String::new();
            let result = write_section(
                &config,
                "AAPL",
                &sheet,
                &SECTIONS[1],
                &|_, prompt, on_chunk| {
                    let answer = answers[asked.borrow().len()];
                    asked.borrow_mut().push(prompt.to_string());
                    on_chunk(answer);
                    on_chunk("\n\n[9 tokens generated in 1.00s -- 9.0 tokens/sec]");
                    Ok(answer.to_string())
                },
                |text| shown.push_str(&text),
            );
            (result, asked.into_inner(), shown)
        };
        let made_up = "WHAT'S GOOD:\n- Revenue grew 99% [3]\n";
        let (result, asked, shown) = run([made_up, "WHAT'S GOOD:\n- Revenue grew 15.06% [3]\n"]);
        let checked = result.unwrap();
        assert_eq!((checked.points, checked.dropped), (1, 0));
        assert!(checked.text.ends_with("NOT KNOWN: short interest"));
        assert!(asked[1].contains("No line of your last answer could be used"));
        assert!(!shown.contains("99%") && shown.contains("15.06%"));
        let (result, asked, _) = run([made_up, made_up]);
        assert!(result.unwrap_err().contains("matched the data"));
        assert_eq!(asked.len(), 2);
    }

    #[test]
    fn worker_titles_match_worker_count() {
        assert_eq!(worker_section_titles().len(), SECTIONS.len());
    }

    #[test]
    fn effective_parallel_workers_clamps_to_max() {
        assert_eq!(
            effective_parallel_workers(10),
            MAX_MLX_PARALLEL_WORKERS.min(SECTIONS.len())
        );
        assert_eq!(effective_parallel_workers(0), 1);
        assert_eq!(effective_parallel_workers(2), 2);
    }

    #[test]
    fn parse_sse_line_extracts_content() {
        let line = r#"data: {"choices":[{"delta":{"content":"Hello"}}]}"#;
        match parse_sse_line(line) {
            Some(SseEvent::Content(text)) => assert_eq!(text, "Hello"),
            _ => panic!("expected a Content event"),
        }
    }

    #[test]
    fn parse_sse_line_extracts_reasoning_content_field() {
        let line = r#"data: {"choices":[{"delta":{"reasoning_content":"thinking..."}}]}"#;
        match parse_sse_line(line) {
            Some(SseEvent::Reasoning(text)) => assert_eq!(text, "thinking..."),
            _ => panic!("expected a Reasoning event"),
        }
    }

    #[test]
    fn parse_sse_line_extracts_reasoning_field_variant() {
        let line = r#"data: {"choices":[{"delta":{"reasoning":"pondering..."}}]}"#;
        match parse_sse_line(line) {
            Some(SseEvent::Reasoning(text)) => assert_eq!(text, "pondering..."),
            _ => panic!("expected a Reasoning event"),
        }
    }

    #[test]
    fn parse_sse_line_detects_done_marker() {
        assert!(matches!(
            parse_sse_line("data: [DONE]"),
            Some(SseEvent::Done)
        ));
    }

    #[test]
    fn parse_sse_line_ignores_blank_and_non_data_lines() {
        assert!(parse_sse_line("").is_none());
        assert!(parse_sse_line("   ").is_none());
        assert!(parse_sse_line(": keepalive").is_none());
    }

    #[test]
    fn parse_sse_line_ignores_role_only_delta() {
        // First chunk of a chat-completions stream often carries just a
        // role marker with no content or reasoning -- should be skipped.
        let line = r#"data: {"choices":[{"delta":{"role":"assistant"}}]}"#;
        assert!(parse_sse_line(line).is_none());
    }

    #[test]
    fn parse_sse_line_extracts_usage_completion_tokens() {
        let line = r#"data: {"choices":[],"usage":{"completion_tokens":42,"prompt_tokens":10,"total_tokens":52}}"#;
        match parse_sse_line(line) {
            Some(SseEvent::Usage { completion_tokens }) => assert_eq!(completion_tokens, 42),
            _ => panic!("expected a Usage event"),
        }
    }

    #[test]
    fn parse_sse_line_ignores_malformed_json() {
        assert!(parse_sse_line("data: not json").is_none());
    }

    #[test]
    fn stream_chunk_passthrough_appends_in_order() {
        let chunks = ["first ", "second", " third"];
        let mut streamed = String::new();
        for chunk in chunks {
            streamed.push_str(chunk);
        }
        assert_eq!(streamed, "first second third");
    }

    /// Runs the pipeline on a fake model. Returns the prompts it was given
    /// and the summary updates.
    fn run_with_fake_model(
        parallel_workers: usize,
        fake: impl Fn(&str) -> Result<String, String> + Send + Sync + 'static,
    ) -> (Vec<String>, Vec<SummaryUpdate>) {
        let mut config = test_config(LlmBackend::LlamaCpp);
        config.parallel_workers = parallel_workers;
        let prompts = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&prompts);
        let mut summary = Vec::new();
        run_parallel_workers(
            &config,
            "AAPL",
            sheet(),
            move |_, prompt, on_chunk| {
                seen.lock().unwrap().push(prompt.to_string());
                let text = fake(prompt)?;
                on_chunk(&text);
                Ok(text)
            },
            |update| {
                if let AnalysisUpdate::Summary(update) = update {
                    summary.push(update);
                }
            },
        );
        let prompts = prompts.lock().unwrap().clone();
        (prompts, summary)
    }

    /// How to tell the prompts apart.
    const MACRO: &str = "looking only at the economy";
    const MICRO: &str = "looking only at the company";
    const UNKNOWN: &str = "NOT KNOWN: short interest";

    fn fake_section(prompt: &str, slow: &str) -> Result<String, String> {
        for (title, view, text) in [
            ("Macro Outlook", MACRO, "WHAT'S GOOD:\n- Yields fell [1]"),
            ("Micro Outlook", MICRO, "WHAT'S GOOD:\n- Revenue grew [3]"),
        ] {
            if prompt.contains(view) {
                if title == slow {
                    thread::sleep(Duration::from_millis(150));
                }
                return Ok(text.to_string());
            }
        }
        let (cited, word) = if prompt.contains("[3]") {
            (3, "Revenue")
        } else {
            (1, "Yields")
        };
        Ok(format!("BOTTOM LINE:\n- {word} looks sound [{cited}]\n"))
    }

    #[test]
    fn first_worker_to_finish_condenses_both_sections() {
        for (slow, first) in [
            ("Macro Outlook", "Micro Outlook"),
            ("Micro Outlook", "Macro Outlook"),
        ] {
            let (prompts, summary) =
                run_with_fake_model(2, move |prompt| fake_section(prompt, slow));
            assert_eq!(prompts.len(), 3);
            assert!(prompts[2].contains("Macro Outlook:\nWHAT'S GOOD: Yields fell [1]"));
            assert!(prompts[2].contains("Micro Outlook:\nWHAT'S GOOD: Revenue grew [3]"));
            // Only what the sections used.
            assert!(!prompts[2].contains("38.01"));
            let shown = "BOTTOM LINE:\n- Revenue looks sound (data)\n";
            assert_eq!(
                summary,
                vec![
                    SummaryUpdate::Started {
                        worker_title: first.to_string()
                    },
                    SummaryUpdate::Chunk(shown.to_string()),
                    SummaryUpdate::Complete(Ok(format!("{shown}{UNKNOWN}"))),
                ]
            );
        }
    }

    #[test]
    fn sections_use_separate_instances_and_the_first_to_finish_condenses_on_its_own() {
        for (instances, expected) in [(2, [0, 1, 1]), (1, [0, 0, 0])] {
            let mut config = test_config(LlmBackend::LlamaCpp);
            config.parallel_workers = 2;
            config.llama_instances = instances;
            let calls = Arc::new(Mutex::new(Vec::new()));
            let seen = Arc::clone(&calls);
            run_parallel_workers(
                &config,
                "AAPL",
                sheet(),
                move |config, prompt, on_chunk| {
                    let order = if prompt.contains(MACRO) {
                        0
                    } else if prompt.contains(MICRO) {
                        1
                    } else {
                        2
                    };
                    seen.lock().unwrap().push((order, config.instance));
                    let text = fake_section(prompt, "Macro Outlook")?;
                    on_chunk(&text);
                    Ok(text)
                },
                |_| {},
            );
            let mut calls = calls.lock().unwrap().clone();
            calls.sort();
            let used: Vec<usize> = calls.into_iter().map(|(_, instance)| instance).collect();
            assert_eq!(used, expected);
        }
    }

    #[test]
    fn later_instances_use_the_next_port() {
        let base = "http://127.0.0.1:8080";
        assert_eq!(instance_base_url(base, 0).as_deref(), Some(base));
        assert_eq!(
            instance_base_url(base, 1).as_deref(),
            Some("http://127.0.0.1:8081")
        );
        assert_eq!(instance_base_url("http://localhost", 1), None);
    }

    #[test]
    fn waiting_stops_when_the_server_process_exits() {
        let mut child = Some(
            Command::new(std::env::current_exe().unwrap())
                .arg("--list")
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let started = Instant::now();
        let result = wait_for_server_ready(
            "http://127.0.0.1:9",
            &test_config(LlmBackend::LlamaCpp),
            &mut child,
        );
        assert!(result.unwrap_err().to_string().contains("exited"));
        assert!(started.elapsed() < Duration::from_secs(20));
    }

    #[test]
    fn single_worker_still_condenses_both_sections() {
        let (prompts, summary) = run_with_fake_model(1, |prompt| fake_section(prompt, ""));
        assert_eq!(prompts.len(), 3);
        assert!(prompts[2].contains("Revenue grew [3]"));
        assert!(matches!(
            summary.last(),
            Some(SummaryUpdate::Complete(Ok(text))) if text.contains("looks sound")
        ));
    }

    #[test]
    fn summary_names_a_failed_section() {
        let (_, summary) = run_with_fake_model(2, |prompt| {
            if prompt.contains(MACRO) {
                Err("timeout".to_string())
            } else {
                fake_section(prompt, "")
            }
        });
        let Some(SummaryUpdate::Complete(Ok(text))) = summary.last() else {
            panic!("expected a partial summary");
        };
        assert!(text.contains("Missing: Macro Outlook (timeout)"));
        assert!(text.contains("looks sound"));
    }

    #[test]
    fn summary_fails_when_every_section_fails() {
        let (prompts, summary) = run_with_fake_model(2, |_| Err("offline".to_string()));
        assert_eq!(prompts.len(), 2);
        assert!(matches!(
            summary.last(),
            Some(SummaryUpdate::Complete(Err(_)))
        ));
    }

    #[test]
    fn summary_finishes_when_a_worker_panics() {
        let (_, summary) = run_with_fake_model(2, |prompt| {
            assert!(!prompt.contains(MACRO));
            fake_section(prompt, "")
        });
        let Some(SummaryUpdate::Complete(Ok(text))) = summary.last() else {
            panic!("expected a partial summary");
        };
        assert!(text.contains("Missing: Macro Outlook"));
    }

    #[test]
    fn final_answer_drops_reasoning_and_footer() {
        let text =
            "<think>\nhmm\n</think>\n\nAnswer\n\n[9 tokens generated in 1.00s -- 9.0 tokens/sec]";
        assert_eq!(final_answer(text), "Answer");
        assert_eq!(final_answer("<think>\ncut off"), "");
    }

    #[test]
    fn parse_backend_accepts_known_names() {
        assert_eq!(parse_backend("MLX"), Some(LlmBackend::Mlx));
        assert_eq!(parse_backend(" ollama "), Some(LlmBackend::Ollama));
        assert_eq!(
            parse_backend("lmstudio"),
            Some(LlmBackend::OpenAiCompatible)
        );
        assert_eq!(parse_backend("llama.cpp"), Some(LlmBackend::LlamaCpp));
        assert_eq!(parse_backend("llamacpp"), Some(LlmBackend::LlamaCpp));
        assert_eq!(parse_backend("gpu"), None);
    }

    #[test]
    fn default_backend_is_mlx_only_on_apple_silicon() {
        let expected = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            LlmBackend::Mlx
        } else {
            LlmBackend::Ollama
        };
        assert_eq!(default_backend(), expected);
    }

    #[test]
    fn normalize_base_url_handles_ollama_host_forms() {
        assert_eq!(
            normalize_base_url("127.0.0.1:11434"),
            "http://127.0.0.1:11434"
        );
        assert_eq!(
            normalize_base_url("0.0.0.0:11434"),
            "http://127.0.0.1:11434"
        );
        assert_eq!(
            normalize_base_url("http://localhost:1234/v1/"),
            "http://localhost:1234"
        );
        assert_eq!(
            normalize_base_url("https://example.test"),
            "https://example.test"
        );
    }

    #[test]
    fn port_of_reads_port_from_base_url() {
        assert_eq!(port_of("http://127.0.0.1:8712"), Some(8712));
        assert_eq!(port_of("http://localhost"), None);
    }

    #[test]
    fn ollama_tags_include_matches_latest_suffix() {
        let tags = json!({"models": [{"name": "qwen2.5:3b"}, {"name": "llama3.2:latest"}]});
        assert!(ollama_tags_include(&tags, "qwen2.5:3b"));
        assert!(ollama_tags_include(&tags, "llama3.2"));
        assert!(!ollama_tags_include(&tags, "mistral"));
        assert!(!ollama_tags_include(&json!({}), "qwen2.5:3b"));
    }

    fn test_config(backend: LlmBackend) -> MlxConfig {
        MlxConfig {
            backend,
            python_bin: "python".to_string(),
            ollama_bin: "ollama".to_string(),
            base_url_override: None,
            api_key: None,
            llama_server_bin: "llama-server".to_string(),
            llama_model_path: None,
            llama_server_args: Vec::new(),
            llama_instances: 1,
            instance: 0,
            purpose: Purpose::User,
            model: "test-model".to_string(),
            max_tokens: 10,
            temperature: 0.2,
            parallel_workers: 1,
            max_concurrent: 4,
            enable_thinking: false,
            grammar: None,
        }
    }

    #[test]
    fn host_and_port_splits_base_url() {
        assert_eq!(
            host_and_port("http://127.0.0.1:8080"),
            Some(("127.0.0.1".to_string(), 8080))
        );
        assert_eq!(
            host_and_port(&normalize_base_url("http://127.0.0.1:8080/v1")),
            Some(("127.0.0.1".to_string(), 8080))
        );
        assert_eq!(host_and_port("http://localhost"), None);
    }

    #[test]
    fn model_name_comes_from_gguf_file_stem() {
        assert_eq!(
            model_name_from_path("models/Qwen3.5-4B-Q4_K_M.gguf").as_deref(),
            Some("Qwen3.5-4B-Q4_K_M")
        );
    }

    #[test]
    fn request_permits_never_exceed_limit() {
        static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
        static PEAK: AtomicUsize = AtomicUsize::new(0);
        let handles: Vec<_> = (0..12)
            .map(|_| {
                thread::spawn(|| {
                    let _permit = RequestPermit::acquire(4, Purpose::User);
                    let now = IN_FLIGHT.fetch_add(1, Ordering::SeqCst) + 1;
                    PEAK.fetch_max(now, Ordering::SeqCst);
                    thread::sleep(Duration::from_millis(20));
                    IN_FLIGHT.fetch_sub(1, Ordering::SeqCst);
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
        assert!(PEAK.load(Ordering::SeqCst) <= 4);
    }

    #[test]
    fn background_requests_let_the_ticker_on_screen_go_first() {
        // Every slot is taken, so both have to wait.
        let taken: Vec<_> = (0..4)
            .map(|_| RequestPermit::acquire(4, Purpose::User).unwrap())
            .collect();
        let order = Arc::new(Mutex::new(Vec::new()));
        let ask = |purpose: Purpose| {
            let order = Arc::clone(&order);
            thread::spawn(move || {
                let _permit = RequestPermit::acquire(1, purpose).unwrap();
                order.lock().unwrap().push(purpose);
                thread::sleep(Duration::from_millis(20));
            })
        };
        let alert = ask(Purpose::Background);
        thread::sleep(Duration::from_millis(30));
        let summary = ask(Purpose::User);
        thread::sleep(Duration::from_millis(30));
        drop(taken);
        alert.join().unwrap();
        summary.join().unwrap();
        assert_eq!(*order.lock().unwrap(), [Purpose::User, Purpose::Background]);
    }

    #[test]
    fn requests_for_a_replaced_ticker_give_up() {
        use crate::api::net::Load;
        let old = Purpose::Load(Load::start(1));
        assert!(RequestPermit::acquire(4, old).is_some());
        let new = Purpose::Load(Load::start(2));
        assert!(RequestPermit::acquire(4, old).is_none());
        assert!(RequestPermit::acquire(4, new).is_some());
    }

    #[test]
    fn generation_body_sets_model_except_for_mlx() {
        let body = build_generation_body(&test_config(LlmBackend::Ollama), "hi");
        assert_eq!(body["model"], "test-model");
        let body = build_generation_body(&test_config(LlmBackend::Mlx), "hi");
        assert!(body.get("model").is_none());
    }

    #[test]
    fn strip_generation_footer_removes_token_summary_suffix() {
        let body = "Summary body\n\n[120 tokens generated in 4.00s -- 30.0 tokens/sec]";
        assert_eq!(strip_generation_footer(body), "Summary body");
    }

    /// Prints the facts about each stock and what the model makes of them:
    /// `cargo test --release live_analysis -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs the network and the local model"]
    fn live_analysis() {
        let tickers = std::env::var("ROMINALS_TEST_TICKERS").unwrap_or_else(|_| "GOOGL".into());
        ensure_llm_ready(|_| {}).unwrap();
        for ticker in tickers.split(',') {
            let (subject, sheet) = crate::ask::load_sheet(ticker, true).unwrap();
            let ids: Vec<usize> = (1..=sheet.facts.len()).collect();
            println!("===== {subject}\n{}\n", sheet.listed(&ids));
            let started = Instant::now();
            analyze_company_workers(Purpose::User, &subject, sheet, |update| match update {
                AnalysisUpdate::Section(section) => {
                    println!("--- {}\n{}\n", section.title, section.content);
                }
                AnalysisUpdate::Summary(SummaryUpdate::Complete(result)) => {
                    println!("--- SUMMARY\n{}\n", result.unwrap_or_else(|err| err));
                }
                _ => {}
            })
            .unwrap();
            println!("{:.1}s", started.elapsed().as_secs_f64());
        }
    }
}
