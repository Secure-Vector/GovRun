//! Ollama provider: local models over `/api/chat` (streaming NDJSON), with
//! the context window and tool support read from `/api/show` at runtime.
//!
//! Wire format from Ollama's public API reference. No key is involved; the
//! cost of every call is zero.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{Map, Value, json};

use crate::Provider;
use crate::anthropic::{CONNECT_TIMEOUT, READ_TIMEOUT, RetryPolicy};
use crate::catalog::{Catalog, EffortMap, ModelInfo, ProviderKind, ollama_effort};
use crate::transport::{
    Counting, Lines, backoff, bad_stream, error_message, fallback_id, retryable, scrub_error,
    strip_url_credentials, timed_out,
};
use crate::types::{
    Block, ProviderError, Request, Response, Role, StopReason, StreamEvent, StreamSink, Usage,
};

/// Default local endpoint.
pub const DEFAULT_BASE_URL: &str = "http://127.0.0.1:11434";
/// Window used when `OllamaConfig::num_ctx` is unset. The default is small
/// so a 16 GB machine does not swap; `[ollama] num_ctx` in config raises it
/// toward the model's full window.
pub const DEFAULT_NUM_CTX: u32 = 8_192;
/// Largest window taken from the model on its own: a model that reports a
/// longer context runs at this many tokens unless `[ollama] num_ctx` in
/// the user config says otherwise.
pub const AUTO_NUM_CTX: u32 = 32_768;

/// The window a local model runs at. `configured` is `[ollama] num_ctx`
/// from the user config and wins (capped by what the model reports, when
/// it reports anything); otherwise the model's reported window up to
/// [`AUTO_NUM_CTX`]; a server that reports nothing keeps
/// [`DEFAULT_NUM_CTX`] (or the `fallback` window, capped the same way).
pub fn fit_window(reported: Option<u32>, configured: Option<u32>, fallback: Option<u32>) -> u32 {
    match (reported, configured) {
        (Some(w), Some(c)) => w.min(c),
        (Some(w), None) => w.min(AUTO_NUM_CTX),
        (None, c) => fallback
            .unwrap_or(DEFAULT_NUM_CTX)
            .min(c.unwrap_or(DEFAULT_NUM_CTX)),
    }
}

/// Connection settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OllamaConfig {
    pub base_url: String,
    /// Caps the window sent as `num_ctx` (large windows cost local memory);
    /// unset means the model's own window up to [`AUTO_NUM_CTX`] (see
    /// [`fit_window`]).
    pub num_ctx: Option<u32>,
}

impl Default for OllamaConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_BASE_URL.to_string(),
            num_ctx: None,
        }
    }
}

impl OllamaConfig {
    /// Read `OLLAMA_HOST` (a URL, or `host:port` without a scheme), and
    /// `[ollama] num_ctx` from the user config.
    pub fn from_env() -> Self {
        let settings = govrun_core::Config::load()
            .map(|c| c.ollama)
            .unwrap_or_default();
        Self::from_vars(std::env::var("OLLAMA_HOST").ok()).with_settings(&settings)
    }

    pub fn from_vars(host: Option<String>) -> Self {
        let mut cfg = Self::default();
        if let Some(h) = host.map(|h| h.trim().to_string()).filter(|h| !h.is_empty()) {
            cfg.base_url = if h.contains("://") {
                h
            } else if h.contains(':') {
                format!("http://{h}")
            } else {
                // A bare host takes Ollama's default port.
                format!("http://{h}:11434")
            };
        }
        cfg
    }

    /// This config when the Ollama host is loopback or in the user
    /// config's `[egress].allow`; otherwise the error `provider host <h>
    /// is not the catalog's host and not in [egress].allow`. Ollama has no
    /// catalog host of its own and sends no key, so an allowed host may be
    /// plain http.
    pub fn pinned(self, egress_allow: &crate::pin::UserEgressAllow) -> Result<Self, ProviderError> {
        crate::pin::check_host(&self.base_url, "", egress_allow, false)?;
        Ok(self)
    }

    /// This config with the user config's `[ollama]` settings applied
    /// (`num_ctx`).
    pub fn with_settings(mut self, settings: &govrun_core::config::OllamaSettings) -> Self {
        if settings.num_ctx.is_some() {
            self.num_ctx = settings.num_ctx;
        }
        self
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base_url.trim_end_matches('/'))
    }
}

/// Smallest window accepted from `/api/show`; a smaller `num_ctx` or
/// context length (0 included) is treated as absent.
pub const MIN_WINDOW: u32 = 512;

/// What `/api/show` reports about a model.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ShowInfo {
    /// `num_ctx` from the model's parameters, if set there and at least
    /// [`MIN_WINDOW`].
    pub num_ctx: Option<u32>,
    /// `<arch>.context_length` from `model_info`, if at least [`MIN_WINDOW`].
    pub context_length: Option<u32>,
    /// The capabilities list includes `tools`.
    pub tools: bool,
    /// `num_predict` from the model's parameters, if set there and positive.
    pub num_predict: Option<u32>,
    /// Whether the capabilities list includes `thinking`; `None` when the
    /// server sent no capabilities list.
    pub thinking: Option<bool>,
    /// The model's parameter count: `general.parameter_count` from
    /// `model_info`, else `details.parameter_size` (`7.6B`, `500M`).
    pub parameters: Option<u64>,
    /// The capabilities list includes `vision`: the model takes images.
    pub vision: bool,
}

/// `7.6B`, `500M`, `1.5b` as a count; `None` for anything else.
fn parameter_size(s: &str) -> Option<u64> {
    let s = s.trim();
    let (num, mult) = match s.chars().last()?.to_ascii_uppercase() {
        'B' => (&s[..s.len() - 1], 1e9),
        'M' => (&s[..s.len() - 1], 1e6),
        'K' => (&s[..s.len() - 1], 1e3),
        _ => return None,
    };
    let n: f64 = num.trim().parse().ok()?;
    (n.is_finite() && n > 0.0).then_some((n * mult) as u64)
}

impl ShowInfo {
    /// Parse a `/api/show` response body.
    pub fn parse(v: &Value) -> Self {
        let param = |name: &str| -> Option<u32> {
            v["parameters"].as_str().and_then(|p| {
                p.lines().find_map(|l| {
                    let mut it = l.split_whitespace();
                    (it.next() == Some(name))
                        .then(|| it.next().and_then(|n| n.parse().ok()))
                        .flatten()
                })
            })
        };
        let num_ctx = param("num_ctx").filter(|n| *n >= MIN_WINDOW);
        let num_predict = param("num_predict").filter(|n| *n > 0);
        let info = &v["model_info"];
        let usable = |n: u64| {
            let n = u32::try_from(n).unwrap_or(u32::MAX);
            (n >= MIN_WINDOW).then_some(n)
        };
        let context_length = info["general.architecture"]
            .as_str()
            .and_then(|arch| info[format!("{arch}.context_length")].as_u64())
            .and_then(usable)
            .or_else(|| {
                info.as_object().and_then(|m| {
                    m.iter()
                        .filter(|(k, _)| k.ends_with(".context_length"))
                        .find_map(|(_, v)| v.as_u64().and_then(usable))
                })
            });
        let tools = v["capabilities"]
            .as_array()
            .is_some_and(|c| c.iter().any(|x| x == "tools"));
        let thinking = v["capabilities"]
            .as_array()
            .map(|c| c.iter().any(|x| x == "thinking"));
        let vision = v["capabilities"]
            .as_array()
            .is_some_and(|c| c.iter().any(|x| x == "vision"));
        let parameters = info["general.parameter_count"]
            .as_u64()
            .filter(|n| *n > 0)
            .or_else(|| {
                v["details"]["parameter_size"]
                    .as_str()
                    .and_then(parameter_size)
            });
        Self {
            num_ctx,
            context_length,
            tools,
            num_predict,
            thinking,
            parameters,
            vision,
        }
    }

    /// The runtime window: the model's `num_ctx` if set, else its context
    /// length.
    pub fn window(&self) -> Option<u32> {
        self.num_ctx.or(self.context_length)
    }
}

fn not_pulled(model: &str) -> ProviderError {
    ProviderError::UnknownModel(format!(
        "{model} (not available in Ollama; run `ollama pull {model}`)"
    ))
}

fn unreachable(base: &str, e: &reqwest::Error) -> ProviderError {
    ProviderError::Transport(format!(
        "cannot reach Ollama at {base} ({e}); is it running?"
    ))
}

/// The client for an Ollama server at `base_url`: never through a proxy
/// when the server is on this machine ([`crate::pin::proxy_rule`]).
fn client(base_url: &str) -> Result<reqwest::Client, ProviderError> {
    crate::pin::proxy_rule(reqwest::Client::builder(), base_url)
        .connect_timeout(CONNECT_TIMEOUT)
        // A redirect would send the request to a host the pin never saw.
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| ProviderError::Transport(e.to_string()))
}

/// Ask `/api/show` about `model`. A 404 means the model is not pulled.
pub async fn show(cfg: &OllamaConfig, model: &str) -> Result<ShowInfo, ProviderError> {
    show_within(cfg, model, READ_TIMEOUT).await
}

/// `show` with its own time limit for the headers and for the body.
pub async fn show_within(
    cfg: &OllamaConfig,
    model: &str,
    limit: Duration,
) -> Result<ShowInfo, ProviderError> {
    let resp = client(&cfg.base_url)?
        .post(cfg.url("/api/show"))
        .json(&json!({ "model": model }))
        .send();
    let resp = tokio::time::timeout(limit, resp)
        .await
        .map_err(|_| timed_out(limit))?
        .map_err(|e| unreachable(&cfg.base_url, &e))?;
    let status = resp.status().as_u16();
    let text = tokio::time::timeout(limit, resp.text())
        .await
        .map_err(|_| timed_out(limit))?
        .unwrap_or_default();
    match status {
        200 => {
            let v: Value = serde_json::from_str(&text)
                .map_err(|_| ProviderError::Transport("bad /api/show reply".into()))?;
            Ok(ShowInfo::parse(&v))
        }
        404 => Err(not_pulled(model)),
        _ => Err(ProviderError::Transport(format!(
            "HTTP {status}: {}",
            error_message(&text)
        ))),
    }
}

/// True when an Ollama server answers at the configured address (for
/// `doctor`).
pub async fn reachable(cfg: &OllamaConfig) -> bool {
    let Ok(c) = client(&cfg.base_url) else {
        return false;
    };
    let req = c.get(cfg.url("/api/version")).send();
    matches!(
        tokio::time::timeout(Duration::from_secs(3), req).await,
        Ok(Ok(r)) if r.status().is_success()
    )
}

/// The Ollama provider for one local model.
#[derive(Debug, Clone)]
pub struct OllamaProvider {
    cfg: OllamaConfig,
    model: ModelInfo,
    tools: bool,
    retry: RetryPolicy,
    read_timeout: Duration,
    /// The whole call's ceiling when set ([`crate::call_deadline`]).
    deadline: Option<Duration>,
    client: reqwest::Client,
}

impl OllamaProvider {
    /// A provider for a model whose window and tool support are already
    /// known.
    pub fn new(cfg: OllamaConfig, model: ModelInfo, tools: bool) -> Result<Self, ProviderError> {
        let client = client(&cfg.base_url)?;
        Ok(Self {
            cfg,
            model: model.on_wire(ProviderKind::Ollama),
            tools,
            retry: RetryPolicy::default(),
            read_timeout: READ_TIMEOUT,
            deadline: None,
            client,
        })
    }

    /// Ask the server about `id` and build the provider. The window comes
    /// from `/api/show`, fitted by [`fit_window`] (`cfg.num_ctx` wins, else
    /// up to [`AUTO_NUM_CTX`]); when the server reports none, the catalog
    /// entry (a config override) is used, capped by `cfg.num_ctx` or
    /// [`DEFAULT_NUM_CTX`], else `UnknownModel`.
    pub async fn connect(
        cfg: OllamaConfig,
        catalog: &Catalog,
        id: &str,
    ) -> Result<Self, ProviderError> {
        let info = show(&cfg, id).await?;
        remember_parameters(&cfg, id, info.parameters);
        let window = match (info.window(), catalog.get(id)) {
            (Some(w), _) => fit_window(Some(w), cfg.num_ctx, None),
            (None, Some(m)) => fit_window(None, cfg.num_ctx, Some(m.context_window)),
            (None, None) => return Err(ProviderError::UnknownModel(id.to_string())),
        };
        let mut model = runtime_model(id, window, &cfg.base_url);
        model.vision = info.vision;
        Self::new(cfg, model, info.tools)
    }

    pub fn with_retry(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    pub fn with_read_timeout(mut self, t: Duration) -> Self {
        self.read_timeout = t;
        self
    }

    /// Override the whole call's ceiling ([`crate::call_deadline`]).
    pub fn with_deadline(mut self, d: Duration) -> Self {
        self.deadline = Some(d);
        self
    }

    /// Whether requests carry tools.
    pub fn supports_tools(&self) -> bool {
        self.tools
    }

    /// A line for the pane when the model cannot call tools.
    pub fn note(&self) -> Option<String> {
        (!self.tools).then(|| {
            format!(
                "{} does not support tools in Ollama; running text-only",
                self.model.id
            )
        })
    }

    async fn attempt(
        &self,
        body: &Value,
        sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        let req = self
            .client
            .post(self.cfg.url("/api/chat"))
            .json(body)
            .send();
        let resp = tokio::time::timeout(self.read_timeout, req)
            .await
            .map_err(|_| timed_out(self.read_timeout))?
            .map_err(|e| unreachable(&self.cfg.base_url, &e))?;
        let status = resp.status().as_u16();
        if status != 200 {
            let text = tokio::time::timeout(self.read_timeout, resp.text())
                .await
                .map_err(|_| timed_out(self.read_timeout))?
                .unwrap_or_default();
            return Err(match status {
                404 => not_pulled(&self.model.id),
                429 => ProviderError::RateLimited { retry_after: None },
                503 => ProviderError::Overloaded,
                400..=499 => ProviderError::BadRequest(error_message(&text)),
                _ => ProviderError::Transport(format!("HTTP {status}: {}", error_message(&text))),
            });
        }
        let mut asm = NdjsonAssembler::default();
        let mut lines = Lines::default();
        let mut stream = resp.bytes_stream();
        loop {
            let chunk = match tokio::time::timeout(self.read_timeout, stream.next()).await {
                Ok(Some(c)) => c.map_err(|e| ProviderError::Transport(e.to_string()))?,
                Ok(None) => break,
                Err(_) => return Err(timed_out(self.read_timeout)),
            };
            for l in lines.push(&chunk)? {
                asm.handle(&l, sink)?;
            }
        }
        if let Some(l) = lines.finish() {
            asm.handle(&l, sink)?;
        }
        asm.finish(&self.model.id, sink)
    }
}

/// A catalog-shaped entry for a runtime-reported local model: zero prices.
pub fn runtime_model(id: &str, window: u32, base_url: &str) -> ModelInfo {
    ModelInfo {
        id: id.to_string(),
        api: ProviderKind::Ollama,
        provider: "ollama".to_string(),
        base_url: None,
        key_env: None,
        auth: None,
        display: None,
        context_window: window,
        max_output: 0,
        input_per_mtok: 0.0,
        output_per_mtok: 0.0,
        cache_read_per_mtok: 0.0,
        cache_write_per_mtok: 0.0,
        source_url: format!("{}/api/show", base_url.trim_end_matches('/')),
        source_date: String::new(),
        note: Some("window reported by Ollama at runtime".to_string()),
        reasoning: false,
        stream_usage: true,
        max_completion_tokens: false,
        effort: ollama_effort(id),
        family: None,
        smoke: None,
        vision: false,
        wire: crate::catalog::OpenaiWire::Chat,
        effort_max: None,
    }
}

/// The `source_url` of a model resolved from a local Ollama server
/// ([`local_model`]); `govrun models` prints it as `ollama (local)`.
pub const LOCAL_SOURCE: &str = "ollama";
/// The `source_date` of a model resolved from a local Ollama server.
pub const LOCAL_SOURCE_DATE: &str = "local";
/// Output cap of a local model whose parameters set no `num_predict`: 0,
/// "no model limit", which is Ollama's own default (`num_predict = -1`,
/// generate until the model stops); the request's own cap applies.
pub const LOCAL_DEFAULT_MAX_OUTPUT: u32 = 0;
/// Time limit for `/api/show` when resolving a model at start.
pub const RESOLVE_TIMEOUT: Duration = Duration::from_secs(10);
/// Time limit for the whole local-server part of `govrun models`
/// (`/api/tags` and every `/api/show` together), so the listing stays fast
/// when Ollama is absent or slow.
pub const LIST_PROBE: Duration = Duration::from_millis(50);

/// A catalog entry for a local model the catalog does not list, from what
/// `/api/show` reported: the window is [`ShowInfo::window`] (the model's
/// `num_ctx` parameter, else its `.context_length`, each ignored below
/// [`MIN_WINDOW`]), exactly what [`OllamaProvider::connect`] uses, fitted as
/// it fits it ([`fit_window`]) so the entry matches what runs; the output cap is `num_predict`, else
/// [`LOCAL_DEFAULT_MAX_OUTPUT`]; prices are zero. Effort follows
/// [`ollama_effort`] (the verified thinking families only) and is `none`
/// when the server lists capabilities without `thinking`. `None` when the
/// server reports no window.
pub fn local_model(cfg: &OllamaConfig, id: &str, info: &ShowInfo) -> Option<ModelInfo> {
    let window = fit_window(Some(info.window()?), cfg.num_ctx, None);
    let effort = if info.thinking == Some(false) {
        EffortMap::None
    } else {
        ollama_effort(id)
    };
    Some(ModelInfo {
        id: id.to_string(),
        api: ProviderKind::Ollama,
        provider: "ollama".to_string(),
        base_url: None,
        key_env: None,
        auth: None,
        display: None,
        context_window: window,
        max_output: info.num_predict.unwrap_or(LOCAL_DEFAULT_MAX_OUTPUT),
        input_per_mtok: 0.0,
        output_per_mtok: 0.0,
        cache_read_per_mtok: 0.0,
        cache_write_per_mtok: 0.0,
        source_url: LOCAL_SOURCE.to_string(),
        source_date: LOCAL_SOURCE_DATE.to_string(),
        note: Some(format!("window reported by Ollama at {}", shown_base(cfg))),
        reasoning: false,
        stream_usage: true,
        max_completion_tokens: false,
        effort,
        family: None,
        smoke: None,
        vision: info.vision,
        wire: crate::catalog::OpenaiWire::Chat,
        effort_max: None,
    })
}

type LocalCache = Mutex<HashMap<(String, Option<u32>, String), ModelInfo>>;

/// Resolved local models, kept for the life of the process: an entry never
/// expires, so a model re-pulled or re-configured on the server while the
/// process runs keeps the window first seen.
fn local_cache() -> &'static LocalCache {
    static CACHE: OnceLock<LocalCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache_key(cfg: &OllamaConfig, id: &str) -> (String, Option<u32>, String) {
    (
        cfg.base_url.trim_end_matches('/').to_string(),
        cfg.num_ctx,
        id.to_string(),
    )
}

type ParamCache = Mutex<HashMap<(String, String), u64>>;

fn param_cache() -> &'static ParamCache {
    static CACHE: OnceLock<ParamCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn remember_parameters(cfg: &OllamaConfig, id: &str, n: Option<u64>) {
    if let (Some(n), Ok(mut c)) = (n, param_cache().lock()) {
        c.insert(
            (
                cfg.base_url.trim_end_matches('/').to_string(),
                id.to_string(),
            ),
            n,
        );
    }
}

/// The parameter count `/api/show` reported for `id` on the server at
/// `cfg`, when this process has asked it (resolving or connecting).
pub fn parameter_count(cfg: &OllamaConfig, id: &str) -> Option<u64> {
    param_cache()
        .lock()
        .ok()?
        .get(&(
            cfg.base_url.trim_end_matches('/').to_string(),
            id.to_string(),
        ))
        .copied()
}

fn remember(cfg: &OllamaConfig, m: &ModelInfo) {
    if let Ok(mut c) = local_cache().lock() {
        c.insert(cache_key(cfg, &m.id), m.clone());
    }
}

/// The server URL for messages, without any credentials in it.
fn shown_base(cfg: &OllamaConfig) -> String {
    strip_url_credentials(cfg.base_url.trim_end_matches('/'))
}

fn local_error(cfg: &OllamaConfig, id: &str, e: &ProviderError) -> ProviderError {
    let base = shown_base(cfg);
    let e = scrub_error(e.clone(), "");
    ProviderError::LocalModel(match &e {
        ProviderError::UnknownModel(_) => format!(
            "`{id}` is not in the catalog and is not installed in Ollama at {base}; run `ollama pull {id}`"
        ),
        other => format!(
            "`{id}` is not in the catalog and Ollama at {base} did not answer ({other}); start Ollama, and run `ollama pull {id}` if the model is not installed"
        ),
    })
}

/// Resolve a local model the catalog does not list by asking the server
/// (`POST /api/show`), see [`local_model`]. The answer is cached for the
/// life of the process and never expires. Errors name the server URL and the model and suggest
/// `ollama pull <id>`.
pub async fn resolve_local(cfg: &OllamaConfig, id: &str) -> Result<ModelInfo, ProviderError> {
    if let Some(m) = local_cache()
        .lock()
        .ok()
        .and_then(|c| c.get(&cache_key(cfg, id)).cloned())
    {
        return Ok(m);
    }
    let info = show_within(cfg, id, RESOLVE_TIMEOUT)
        .await
        .map_err(|e| local_error(cfg, id, &e))?;
    remember_parameters(cfg, id, info.parameters);
    let m = local_model(cfg, id, &info).ok_or_else(|| {
        ProviderError::LocalModel(format!(
            "Ollama at {} reports no usable context length for `{id}`; set its context window in config",
            shown_base(cfg)
        ))
    })?;
    remember(cfg, &m);
    Ok(m)
}

/// [`resolve_local`] from synchronous code; safe inside or outside a Tokio
/// runtime (it runs on a thread of its own).
pub fn resolve_local_blocking(cfg: &OllamaConfig, id: &str) -> Result<ModelInfo, ProviderError> {
    run_blocking(resolve_local(cfg, id)).unwrap_or_else(|| {
        Err(local_error(
            cfg,
            id,
            &ProviderError::Transport("could not start a runtime".into()),
        ))
    })
}

/// Longest model name taken from `/api/tags`, in bytes.
pub const MAX_TAG_NAME: usize = 200;

/// Names from a `/api/tags` body (`models[].name`, else `.model`). A name
/// with a control character, longer than [`MAX_TAG_NAME`] bytes, or that
/// does not route to Ollama (`<name>:<tag>`) is dropped.
fn tag_names(v: &Value) -> Vec<String> {
    v["models"]
        .as_array()
        .map(|ms| {
            ms.iter()
                .filter_map(|m| m["name"].as_str().or_else(|| m["model"].as_str()))
                .filter(|n| {
                    !n.is_empty()
                        && n.len() <= MAX_TAG_NAME
                        && !n.chars().any(char::is_control)
                        && ProviderKind::route(n) == Some(ProviderKind::Ollama)
                })
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// The models installed on the server (`GET /api/tags`), each resolved
/// through `/api/show` ([`local_model`]), in the server's order. The whole
/// listing (tags and every show) runs under the one time limit `budget`;
/// at most [`MAX_LISTED`] models are asked about. A server that does not
/// answer in time adds nothing, and a model whose `/api/show` has not
/// answered by then, or that reports no usable window, is left out, so a
/// cold server may list only some models, or none.
pub async fn installed(cfg: &OllamaConfig, budget: Duration) -> Vec<ModelInfo> {
    let Ok(c) = client(&cfg.base_url) else {
        return Vec::new();
    };
    let found = Mutex::new(Vec::new());
    let work = async {
        let r = c.get(cfg.url("/api/tags")).send().await.ok()?;
        if !r.status().is_success() {
            return None;
        }
        let body = r.json::<Value>().await.ok()?;
        let mut names = tag_names(&body);
        names.truncate(MAX_LISTED);
        let shows = names.iter().enumerate().map(|(i, n)| {
            let c = &c;
            let found = &found;
            async move {
                let r = c
                    .post(cfg.url("/api/show"))
                    .json(&json!({ "model": n }))
                    .send()
                    .await
                    .ok()
                    .filter(|r| r.status().is_success())?;
                let v = r.json::<Value>().await.ok()?;
                let m = local_model(cfg, n, &ShowInfo::parse(&v))?;
                if let Ok(mut f) = found.lock() {
                    f.push((i, m));
                }
                Some(())
            }
        });
        futures_util::future::join_all(shows).await;
        Some(())
    };
    let _ = tokio::time::timeout(budget, work).await;
    let mut found = found.into_inner().unwrap_or_default();
    found.sort_by_key(|(i, _)| *i);
    found
        .into_iter()
        .map(|(_, m)| {
            remember(cfg, &m);
            m
        })
        .collect()
}

/// Most models `govrun models` asks a local server about.
pub const MAX_LISTED: usize = 64;

/// [`installed`] from synchronous code; empty when no runtime can start.
pub fn installed_blocking(cfg: &OllamaConfig, budget: Duration) -> Vec<ModelInfo> {
    run_blocking(installed(cfg, budget)).unwrap_or_default()
}

/// Run `f` to completion on a fresh current-thread runtime on a scoped
/// thread, so it works whether or not the caller is inside a runtime.
fn run_blocking<F>(f: F) -> Option<F::Output>
where
    F: std::future::Future + Send,
    F::Output: Send,
{
    std::thread::scope(|s| {
        s.spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()
                .map(|rt| rt.block_on(f))
        })
        .join()
        .ok()
        .flatten()
    })
}

#[async_trait::async_trait]
impl Provider for OllamaProvider {
    fn model(&self) -> &ModelInfo {
        &self.model
    }

    async fn complete(
        &self,
        req: &Request,
        sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        let limit = crate::transport::call_deadline(self.deadline.or(req.deadline), req.max_output);
        crate::transport::within_deadline(limit, async move {
            let body = request_body(&self.model, req, self.tools);
            let mut attempt = 0;
            loop {
                let mut counted = Counting {
                    inner: &mut *sink,
                    n: 0,
                };
                let result = self.attempt(&body, &mut counted).await;
                let emitted = counted.n > 0;
                match result {
                    Ok(r) => return Ok(r),
                    Err(e) if retryable(&e) && !emitted && attempt < self.retry.max_retries => {
                        let wait = backoff(&self.retry, attempt, None);
                        // A rate limit's wait is said on the state line
                        // (same wait, same count as without it).
                        if matches!(e, ProviderError::RateLimited { .. }) {
                            sink.retrying(attempt + 1, self.retry.max_retries, wait);
                        }
                        tokio::time::sleep(wait).await;
                        attempt += 1;
                    }
                    Err(e) => return Err(e),
                }
            }
        })
        .await
    }
}

/// Build the `/api/chat` body. `tools` false omits the tool list (a model
/// without tool support). `num_ctx` is always sent so the server runs with
/// the window the harness plans for.
pub fn request_body(model: &ModelInfo, req: &Request, tools: bool) -> Value {
    let mut messages = Vec::new();
    if !req.system.is_empty() {
        let text: Vec<&str> = req.system.iter().map(|s| s.text.as_str()).collect();
        messages.push(json!({ "role": "system", "content": text.join("\n\n") }));
    }
    // Tool names by call id, for tool result messages.
    let mut names: std::collections::HashMap<&str, &str> = Default::default();
    for m in &req.messages {
        match m.role {
            Role::Assistant => {
                let mut text = Vec::new();
                let mut calls = Vec::new();
                for b in &m.blocks {
                    match b {
                        Block::Text(t) => text.push(t.as_str()),
                        Block::ToolUse { id, name, input } => {
                            names.insert(id, name);
                            calls.push(json!({ "function": { "name": name, "arguments": input } }));
                        }
                        Block::ToolResult { .. } | Block::Image(_) => {}
                    }
                }
                let mut msg = json!({ "role": "assistant", "content": text.join("\n") });
                if !calls.is_empty() {
                    msg["tool_calls"] = Value::Array(calls);
                }
                messages.push(msg);
            }
            Role::User => {
                let mut texts = Vec::new();
                let mut images: Vec<Value> = Vec::new();
                for b in &m.blocks {
                    match b {
                        Block::ToolResult {
                            tool_use_id,
                            content,
                            is_error,
                        } => {
                            let content = if *is_error {
                                format!("error: {content}")
                            } else {
                                content.clone()
                            };
                            let mut msg = json!({ "role": "tool", "content": content });
                            if let Some(n) = names.get(tool_use_id.as_str()) {
                                msg["tool_name"] = json!(n);
                            }
                            messages.push(msg);
                        }
                        Block::Text(t) => texts.push(t.as_str()),
                        // Only a model that lists `vision` gets images.
                        Block::Image(img) if model.vision => images.push(json!(img.base64())),
                        Block::Image(_) | Block::ToolUse { .. } => {}
                    }
                }
                if !images.is_empty() {
                    messages.push(json!({
                        "role": "user",
                        "content": texts.join("\n"),
                        "images": images,
                    }));
                } else if !texts.is_empty() {
                    messages.push(json!({ "role": "user", "content": texts.join("\n") }));
                }
            }
        }
    }
    let mut options = Map::new();
    options.insert("num_ctx".into(), json!(model.context_window));
    let max = model.clamp_output(req.max_output);
    if max > 0 {
        options.insert("num_predict".into(), json!(max));
    }
    let mut body = json!({
        "model": model.id,
        "messages": messages,
        "stream": true,
        "options": options,
    });
    if tools && !req.tools.is_empty() {
        body["tools"] = Value::Array(
            req.tools
                .iter()
                .map(|t| {
                    json!({
                        "type": "function",
                        "function": {
                            "name": t.name,
                            "description": t.description,
                            "parameters": t.input_schema,
                        },
                    })
                })
                .collect(),
        );
    }
    // `think` only for a model of a known thinking family.
    if let Some(level) = req.effort
        && let Some((key, value)) = model.effort_param(level)
    {
        body[key] = value;
    }
    body
}

/// Turns `/api/chat` NDJSON lines into `StreamEvent`s and a `Response`.
#[derive(Debug, Default)]
pub struct NdjsonAssembler {
    model: Option<String>,
    text: String,
    text_open: bool,
    calls: Vec<Block>,
    done: Option<(String, Usage)>,
    /// Tool-argument bytes of every call so far, against the shared cap.
    args_bytes: usize,
}

fn u32_of(v: &Value) -> u32 {
    v.as_u64()
        .map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX))
}

impl NdjsonAssembler {
    pub fn handle(&mut self, line: &str, sink: &mut dyn StreamSink) -> Result<(), ProviderError> {
        let v: Value = serde_json::from_str(line).map_err(|_| bad_stream("line is not JSON"))?;
        if let Some(e) = v["error"].as_str() {
            return Err(ProviderError::BadRequest(e.chars().take(500).collect()));
        }
        if let Some(m) = v["model"].as_str() {
            self.model.get_or_insert_with(|| m.to_string());
        }
        let msg = &v["message"];
        if let Some(t) = msg["content"].as_str().filter(|t| !t.is_empty()) {
            if self.text.len() + t.len() > crate::transport::MAX_TEXT_BYTES {
                return Err(crate::transport::text_over());
            }
            self.text_open = true;
            self.text.push_str(t);
            sink.event(StreamEvent::TextDelta(t.to_string()));
        }
        if let Some(calls) = msg["tool_calls"].as_array() {
            for c in calls {
                if self.text_open {
                    self.text_open = false;
                    sink.event(StreamEvent::BlockDone);
                }
                let f = &c["function"];
                let name = f["name"]
                    .as_str()
                    .filter(|n| !n.is_empty())
                    .ok_or_else(|| bad_stream("tool call without a name"))?
                    .to_string();
                let input = match &f["arguments"] {
                    Value::Null => json!({}),
                    // Kept as text for the turn loop's one strict repair
                    // (`govrun_tools::repair`); never run as is.
                    Value::String(s) => {
                        serde_json::from_str(s).unwrap_or_else(|_| Value::String(s.clone()))
                    }
                    v => v.clone(),
                };
                let size = match &input {
                    Value::String(s) => s.len(),
                    v => v.to_string().len(),
                };
                self.args_bytes = self.args_bytes.saturating_add(size);
                if self.args_bytes > crate::transport::MAX_TOOL_ARGS_BYTES {
                    return Err(crate::transport::args_over());
                }
                let id = c["id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map_or_else(fallback_id, str::to_string);
                sink.event(StreamEvent::ToolUseStart {
                    id: id.clone(),
                    name: name.clone(),
                });
                sink.event(StreamEvent::ToolUseInputDelta {
                    id: id.clone(),
                    partial_json: input.to_string(),
                });
                sink.event(StreamEvent::BlockDone);
                self.calls.push(Block::ToolUse { id, name, input });
            }
        }
        if v["done"].as_bool() == Some(true) {
            let reason = v["done_reason"].as_str().unwrap_or("stop").to_string();
            let usage = Usage {
                input: u32_of(&v["prompt_eval_count"]),
                output: u32_of(&v["eval_count"]),
                cache_read: 0,
                cache_write: 0,
            };
            self.done = Some((reason, usage));
        }
        Ok(())
    }

    pub fn finish(
        mut self,
        fallback_model: &str,
        sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        let Some((reason, usage)) = self.done.take() else {
            return Err(bad_stream("stream ended before done"));
        };
        if self.text_open {
            sink.event(StreamEvent::BlockDone);
        }
        let mut blocks = Vec::new();
        if !self.text.is_empty() {
            blocks.push(Block::Text(std::mem::take(&mut self.text)));
        }
        let has_calls = !self.calls.is_empty();
        blocks.append(&mut self.calls);
        let stop = if has_calls {
            StopReason::ToolUse
        } else {
            match reason.as_str() {
                "stop" => StopReason::EndTurn,
                "length" => StopReason::MaxTokens,
                other => StopReason::Other(other.to_string()),
            }
        };
        sink.event(StreamEvent::Done(usage));
        Ok(Response {
            usage_reported: true,
            blocks,
            stop,
            usage,
            model: self.model.unwrap_or_else(|| fallback_model.to_string()),
        })
    }
}

/// Assemble a complete NDJSON body (for tests and replays).
pub fn assemble_ndjson(body: &str, sink: &mut dyn StreamSink) -> Result<Response, ProviderError> {
    let mut asm = NdjsonAssembler::default();
    for l in body.lines().map(str::trim).filter(|l| !l.is_empty()) {
        asm.handle(l, sink)?;
    }
    asm.finish("", sink)
}
