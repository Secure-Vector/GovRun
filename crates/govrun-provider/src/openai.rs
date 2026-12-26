//! OpenAI Chat Completions provider, for OpenAI and any OpenAI-compatible
//! endpoint: streaming SSE, function tools, usage with cached tokens. A
//! model the catalog marks `wire = "responses"` goes to the Responses API
//! instead ([`crate::responses`]), at the same pinned base URL.
//!
//! Wire format from the public API reference. The key travels only in the
//! `Authorization` header and is scrubbed from every error string.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{Map, Value, json};

use crate::Provider;
use crate::anthropic::{CONNECT_TIMEOUT, READ_TIMEOUT, RetryPolicy, SseParser};
use crate::catalog::{Catalog, ModelInfo, ProviderKind};
use crate::responses::{ReasoningTable, ResponsesAssembler};
use crate::transport::{
    Counting, MAX_EVENT_BYTES, MAX_TOOL_ARGS_BYTES, backoff, bad_stream, error_message,
    fallback_id, retry_after, retryable, scrub, scrub_error, strip_url_credentials, timed_out,
};
use crate::types::{
    Block, ProviderError, Request, Response, Role, StopReason, StreamEvent, StreamSink, Usage,
};

/// Default endpoint (the `/chat/completions` path is appended).
pub const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";

/// Connection settings. `Debug` never prints the key.
#[derive(Clone)]
pub struct OpenAiConfig {
    /// May be empty for a compatible endpoint that takes no key.
    pub api_key: String,
    pub base_url: String,
    pub org: Option<String>,
}

impl fmt::Debug for OpenAiConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenAiConfig")
            .field("api_key", &"[redacted]")
            .field("base_url", &strip_url_credentials(&self.base_url))
            .field("org", &self.org)
            .finish()
    }
}

impl OpenAiConfig {
    pub fn new(api_key: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            base_url: DEFAULT_BASE_URL.to_string(),
            org: None,
        }
    }

    pub fn with_base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = url.into();
        self
    }

    /// Read `OPENAI_API_KEY`, `OPENAI_BASE_URL` and `OPENAI_ORG_ID`. The
    /// base URL is pinned (see [`OpenAiConfig::pinned`]) with the user
    /// config's `[egress].allow`, never the repository policy's.
    pub fn from_env() -> Result<Self, ProviderError> {
        Self::from_env_allowing(&crate::pin::UserEgressAllow::load())
    }

    /// [`OpenAiConfig::from_env`] with the allow list passed in. It takes a
    /// [`crate::UserEgressAllow`], which only the user config builds: a
    /// repository's `.govrun/policy.toml` cannot widen where the key goes.
    pub fn from_env_allowing(
        egress_allow: &crate::pin::UserEgressAllow,
    ) -> Result<Self, ProviderError> {
        Self::from_vars(
            std::env::var("OPENAI_API_KEY").ok(),
            std::env::var("OPENAI_BASE_URL").ok(),
            std::env::var("OPENAI_ORG_ID").ok(),
        )?
        .pinned(egress_allow)
    }

    /// This config when its base URL's host is the catalog's
    /// (`api.openai.com`), loopback, or in the user config's `[egress].allow`,
    /// and it uses https unless the host is loopback; otherwise the error
    /// `provider host <h> is not the catalog's host and not in
    /// [egress].allow` (or one naming the scheme).
    pub fn pinned(self, egress_allow: &crate::pin::UserEgressAllow) -> Result<Self, ProviderError> {
        crate::pin::check_provider_host(&self.base_url, DEFAULT_BASE_URL, egress_allow)?;
        Ok(self)
    }

    /// The config for an OpenAI-compatible model the catalog lists with
    /// its own endpoint (DeepSeek, Mistral, Groq, ...): the model's
    /// `base_url` (the bundled one, or the user config's) and the key read
    /// through `env` from the model's `key_env`. The key is required; the
    /// base URL is pinned to the bundled entry's host
    /// ([`crate::pin::check_catalog_host`]): https, no other host unless
    /// loopback or in the user config's `[egress].allow`.
    pub fn for_catalog_model(
        model: &ModelInfo,
        env: &dyn Fn(&str) -> Option<String>,
        egress_allow: &crate::pin::UserEgressAllow,
    ) -> Result<Self, ProviderError> {
        let Some(base) = model.compatible_endpoint() else {
            return Err(ProviderError::BadRequest(format!(
                "model {} has no OpenAI-compatible endpoint in the catalog",
                model.id
            )));
        };
        // Never another provider's variable: a key goes only where the
        // catalog says it belongs.
        let Some(var) = model.key_env.as_deref().filter(|v| !v.trim().is_empty()) else {
            return Err(ProviderError::BadRequest(format!(
                "model {} has no key variable in the catalog; its key cannot be read",
                model.id
            )));
        };
        let key = env(var).filter(|k| !k.trim().is_empty()).ok_or_else(|| {
            ProviderError::BadRequest(format!("{var} is not set: export it to use {}", model.id))
        })?;
        crate::pin::check_catalog_host(base, &model.id, egress_allow)?;
        Ok(Self::new(key).with_base_url(base))
    }

    /// `from_env` with the values passed in. The key is required for the
    /// default endpoint; a custom (compatible) endpoint may run without one.
    pub fn from_vars(
        key: Option<String>,
        base_url: Option<String>,
        org: Option<String>,
    ) -> Result<Self, ProviderError> {
        let key = key.filter(|k| !k.trim().is_empty());
        let base = base_url.filter(|u| !u.trim().is_empty());
        if key.is_none() && base.is_none() {
            return Err(ProviderError::Auth);
        }
        let mut cfg = Self::new(key.unwrap_or_default());
        if let Some(url) = base {
            cfg.base_url = url;
        }
        cfg.org = org.filter(|o| !o.trim().is_empty());
        Ok(cfg)
    }

    fn endpoint(&self) -> String {
        format!("{}/chat/completions", self.base_url.trim_end_matches('/'))
    }

    /// The Responses API endpoint, derived from the pinned base URL only.
    fn responses_endpoint(&self) -> String {
        format!("{}/responses", self.base_url.trim_end_matches('/'))
    }

    /// The model list a key check asks.
    fn models_endpoint(&self) -> String {
        format!("{}/models", self.base_url.trim_end_matches('/'))
    }
}

/// Refuses a base URL that would send the key in clear text: `http://` is
/// allowed only to a loopback host. Credentials in the URL are never echoed.
pub fn check_base_url(url: &str) -> Result<(), ProviderError> {
    let shown = strip_url_credentials(url);
    let parsed = reqwest::Url::parse(url)
        .map_err(|_| ProviderError::BadRequest(format!("bad base URL `{shown}`")))?;
    match parsed.scheme() {
        "https" => Ok(()),
        "http" => {
            let host = parsed.host_str().unwrap_or("");
            let bare = host.trim_start_matches('[').trim_end_matches(']');
            let loopback = host.eq_ignore_ascii_case("localhost")
                || bare
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback());
            if loopback {
                Ok(())
            } else {
                Err(ProviderError::BadRequest(format!(
                    "base URL `{shown}` is plain http to a remote host; use https"
                )))
            }
        }
        other => Err(ProviderError::BadRequest(format!(
            "base URL scheme `{other}` is not supported"
        ))),
    }
}

/// The OpenAI-compatible provider for one model.
#[derive(Debug, Clone)]
pub struct OpenAiProvider {
    cfg: OpenAiConfig,
    model: ModelInfo,
    retry: RetryPolicy,
    read_timeout: Duration,
    /// The whole call's ceiling when set ([`crate::call_deadline`]).
    deadline: Option<Duration>,
    client: reqwest::Client,
    /// Reasoning items of this instance's recent Responses API answers,
    /// in memory only ([`crate::responses::ReasoningTable`]).
    reasoning: Arc<ReasoningTable>,
}

impl OpenAiProvider {
    /// Any model: a compatible endpoint serves ids the catalog does not know
    /// (use a config override for their window).
    pub fn new(cfg: OpenAiConfig, model: ModelInfo) -> Result<Self, ProviderError> {
        check_base_url(&cfg.base_url)?;
        let client = crate::pin::proxy_rule(reqwest::Client::builder(), &cfg.base_url)
            .connect_timeout(CONNECT_TIMEOUT)
            // A redirect would carry the key to a host the pin never saw.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| ProviderError::Transport(scrub(&e.to_string(), &cfg.api_key)))?;
        Ok(Self {
            cfg,
            // Only OpenAI-wire maps are ever sent here.
            model: model.on_wire(ProviderKind::Openai),
            retry: RetryPolicy::default(),
            read_timeout: READ_TIMEOUT,
            deadline: None,
            client,
            reasoning: Arc::new(ReasoningTable::default()),
        })
    }

    /// Look the model up in the catalog; a missing model is `UnknownModel`.
    pub fn from_catalog(
        cfg: OpenAiConfig,
        catalog: &Catalog,
        id: &str,
    ) -> Result<Self, ProviderError> {
        Self::new(cfg, catalog.resolve(id)?.clone())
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

    /// The reasoning items this instance holds (for tests: counts only).
    pub fn reasoning_table(&self) -> &ReasoningTable {
        &self.reasoning
    }

    /// POST `body` to `url` and return the open 200 stream, or the error the
    /// status maps to.
    async fn open_stream(
        &self,
        url: String,
        body: &Value,
    ) -> Result<reqwest::Response, ProviderError> {
        let mut rb = self
            .client
            .post(url)
            .header("content-type", "application/json")
            .header("accept", "text/event-stream")
            .json(body);
        if !self.cfg.api_key.is_empty() {
            rb = rb.bearer_auth(&self.cfg.api_key);
        }
        if let Some(org) = &self.cfg.org {
            rb = rb.header("OpenAI-Organization", org);
        }
        let resp = tokio::time::timeout(self.read_timeout, rb.send())
            .await
            .map_err(|_| timed_out(self.read_timeout))?
            .map_err(|e| ProviderError::Transport(strip_url_credentials(&e.to_string())))?;
        let status = resp.status().as_u16();
        if status != 200 {
            let ra = retry_after(&resp);
            let text = tokio::time::timeout(self.read_timeout, resp.text())
                .await
                .map_err(|_| timed_out(self.read_timeout))?
                .unwrap_or_default();
            if let Some(e) = self.no_responses_route(status) {
                return Err(e);
            }
            return Err(status_error(status, ra, &text, &self.model.id));
        }
        Ok(resp)
    }

    /// A 404 or 405 from `/responses` at a base URL other than OpenAI's: the
    /// endpoint (a gateway or proxy) does not serve the Responses API. Names
    /// the host only.
    fn no_responses_route(&self, status: u16) -> Option<ProviderError> {
        if !self.model.uses_responses() || !matches!(status, 404 | 405) {
            return None;
        }
        let host = reqwest::Url::parse(&self.cfg.base_url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))?;
        let default_host = reqwest::Url::parse(DEFAULT_BASE_URL)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string));
        if Some(&host) == default_host.as_ref() {
            return None;
        }
        Some(ProviderError::BadRequest(format!(
            "{host} does not serve the Responses API, which {} needs for tool calls; \
             use an endpoint that serves /responses or pick a model on Chat Completions",
            self.model.id
        )))
    }

    async fn attempt(
        &self,
        body: &Value,
        sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        let resp = self.open_stream(self.cfg.endpoint(), body).await?;
        let mut asm = ChatAssembler::default();
        let mut sse = SseParser::default();
        let mut stream = resp.bytes_stream();
        loop {
            let chunk = match tokio::time::timeout(self.read_timeout, stream.next()).await {
                Ok(Some(c)) => c.map_err(|e| ProviderError::Transport(e.to_string()))?,
                Ok(None) => break,
                Err(_) => return Err(timed_out(self.read_timeout)),
            };
            for ev in sse.push(&chunk) {
                if ev.data.len() > MAX_EVENT_BYTES {
                    return Err(bad_stream("event over 2 MiB"));
                }
                asm.handle(&ev.data, sink)?;
            }
            if sse.buffered() > MAX_EVENT_BYTES {
                return Err(bad_stream("event over 2 MiB"));
            }
            if asm.is_done() {
                // `[DONE]` ends the stream; do not wait for the socket.
                return asm.finish(&self.model.id, sink);
            }
        }
        for ev in sse.finish() {
            asm.handle(&ev.data, sink)?;
        }
        asm.finish(&self.model.id, sink)
    }

    /// One Responses API attempt: the response and its reasoning items.
    async fn attempt_responses(
        &self,
        body: &Value,
        sink: &mut dyn StreamSink,
    ) -> Result<(Response, Vec<Value>), ProviderError> {
        let resp = self
            .open_stream(self.cfg.responses_endpoint(), body)
            .await?;
        let mut asm = ResponsesAssembler::default();
        let mut sse = SseParser::default();
        let mut stream = resp.bytes_stream();
        loop {
            let chunk = match tokio::time::timeout(self.read_timeout, stream.next()).await {
                Ok(Some(c)) => c.map_err(|e| ProviderError::Transport(e.to_string()))?,
                Ok(None) => break,
                Err(_) => return Err(timed_out(self.read_timeout)),
            };
            for ev in sse.push(&chunk) {
                if ev.data.len() > MAX_EVENT_BYTES {
                    return Err(bad_stream("event over 2 MiB"));
                }
                asm.handle(&ev.data, sink)?;
            }
            if sse.buffered() > MAX_EVENT_BYTES {
                return Err(bad_stream("event over 2 MiB"));
            }
            if asm.is_done() {
                return asm.finish(&self.model.id, sink);
            }
        }
        for ev in sse.finish() {
            asm.handle(&ev.data, sink)?;
        }
        asm.finish(&self.model.id, sink)
    }

    /// One attempt over the model's wire. A Responses answer with tool
    /// calls leaves its reasoning items in the table.
    async fn attempt_wire(
        &self,
        body: &Value,
        sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        if !self.model.uses_responses() {
            return self.attempt(body, sink).await;
        }
        let (r, items) = self.attempt_responses(body, sink).await?;
        self.reasoning.store(crate::responses::call_ids(&r), items);
        Ok(r)
    }
}

fn status_error(status: u16, ra: Option<Duration>, body: &str, model: &str) -> ProviderError {
    match status {
        401 | 403 => ProviderError::Auth,
        404 => ProviderError::UnknownModel(format!("{model} ({})", error_message(body))),
        429 => ProviderError::RateLimited { retry_after: ra },
        503 | 529 => ProviderError::Overloaded,
        400..=499 => ProviderError::BadRequest(error_message(body)),
        _ => ProviderError::Transport(format!("HTTP {status}: {}", error_message(body))),
    }
}

#[async_trait::async_trait]
impl Provider for OpenAiProvider {
    fn model(&self) -> &ModelInfo {
        &self.model
    }

    fn checks_key(&self) -> bool {
        !self.cfg.api_key.is_empty()
    }

    /// `GET {base}/models` with the call's bearer key: free, no tokens.
    async fn check_key(&self) -> crate::KeyCheck {
        if !self.checks_key() {
            return crate::KeyCheck::Skipped;
        }
        let mut rb = self
            .client
            .get(self.cfg.models_endpoint())
            .bearer_auth(&self.cfg.api_key);
        if let Some(org) = &self.cfg.org {
            rb = rb.header("OpenAI-Organization", org);
        }
        crate::transport::send_key_check(rb, &self.cfg.api_key).await
    }

    async fn complete(
        &self,
        req: &Request,
        sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        // A Responses model asks for at least the raised cap: size the
        // ceiling from what is sent.
        let max_output = if self.model.uses_responses() {
            crate::responses::output_cap(&self.model, req.max_output)
        } else {
            req.max_output
        };
        let limit = crate::transport::call_deadline(self.deadline.or(req.deadline), max_output);
        crate::transport::within_deadline(limit, async move {
            let body = if self.model.uses_responses() {
                crate::responses::request_body(&self.model, req, &self.reasoning)
            } else {
                request_body(&self.model, req)
            };
            let mut attempt = 0;
            loop {
                let mut counted = Counting {
                    inner: &mut *sink,
                    n: 0,
                };
                let result = self
                    .attempt_wire(&body, &mut counted)
                    .await
                    .map_err(|e| scrub_error(e, &self.cfg.api_key));
                let emitted = counted.n > 0;
                match result {
                    Ok(r) => return Ok(r),
                    Err(e) if retryable(&e) && !emitted && attempt < self.retry.max_retries => {
                        let ra = match &e {
                            ProviderError::RateLimited { retry_after } => *retry_after,
                            _ => None,
                        };
                        let wait = backoff(&self.retry, attempt, ra);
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

/// Build the Chat Completions body. System blocks join into one `system`
/// message; tool uses become `assistant.tool_calls`; tool results become
/// `tool` messages (an error result is prefixed `error: `, since the API has
/// no error flag); cache flags are ignored (the API caches stable prefixes
/// on its own).
pub fn request_body(model: &ModelInfo, req: &Request) -> Value {
    let mut messages = Vec::new();
    if !req.system.is_empty() {
        let text: Vec<&str> = req.system.iter().map(|s| s.text.as_str()).collect();
        messages.push(json!({ "role": "system", "content": text.join("\n\n") }));
    }
    for m in &req.messages {
        match m.role {
            Role::Assistant => {
                let text: String = m
                    .blocks
                    .iter()
                    .filter_map(|b| match b {
                        Block::Text(t) => Some(t.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let calls: Vec<Value> = m
                    .blocks
                    .iter()
                    .filter_map(|b| match b {
                        Block::ToolUse { id, name, input } => Some(json!({
                            "id": id,
                            "type": "function",
                            "function": { "name": name, "arguments": input.to_string() },
                        })),
                        _ => None,
                    })
                    .collect();
                let mut msg = json!({
                    "role": "assistant",
                    "content": if text.is_empty() { Value::Null } else { Value::String(text) },
                });
                if !calls.is_empty() {
                    msg["tool_calls"] = Value::Array(calls);
                }
                messages.push(msg);
            }
            Role::User => {
                // Tool results must follow the assistant turn directly.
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
                            messages.push(json!({
                                "role": "tool",
                                "tool_call_id": tool_use_id,
                                "content": content,
                            }));
                        }
                        Block::Text(t) => texts.push(t.as_str()),
                        Block::Image(img) => images.push(chat_image_part(img)),
                        Block::ToolUse { .. } => {}
                    }
                }
                // Images ride in a user message after the tool results (a
                // tool message carries text only), as content parts.
                if !images.is_empty() {
                    let mut parts: Vec<Value> = Vec::new();
                    if !texts.is_empty() {
                        parts.push(json!({ "type": "text", "text": texts.join("\n") }));
                    }
                    parts.extend(images);
                    messages.push(json!({ "role": "user", "content": parts }));
                } else if !texts.is_empty() {
                    messages.push(json!({ "role": "user", "content": texts.join("\n") }));
                }
            }
        }
    }
    let mut body = Map::new();
    body.insert("model".into(), json!(model.id));
    body.insert("messages".into(), Value::Array(messages));
    body.insert("stream".into(), json!(true));
    if model.stream_usage {
        body.insert("stream_options".into(), json!({ "include_usage": true }));
    }
    let max = model.clamp_output(req.max_output);
    if max > 0 {
        let field = if model.reasoning || model.max_completion_tokens {
            "max_completion_tokens"
        } else {
            "max_tokens"
        };
        body.insert(field.into(), json!(max));
    }
    if !req.tools.is_empty() {
        let tools: Vec<Value> = req
            .tools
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
            .collect();
        body.insert("tools".into(), Value::Array(tools));
        body.insert("tool_choice".into(), json!("auto"));
    }
    if let Some(level) = req.effort
        && let Some((key, value)) = model.effort_param(level)
    {
        body.insert(key.into(), value);
    }
    Value::Object(body)
}

/// Maps a `finish_reason`.
pub fn stop_reason(s: &str) -> StopReason {
    match s {
        "stop" => StopReason::EndTurn,
        "tool_calls" | "function_call" => StopReason::ToolUse,
        "length" => StopReason::MaxTokens,
        "content_filter" => StopReason::Refusal,
        other => StopReason::Other(other.to_string()),
    }
}

#[derive(Debug, Default)]
struct Call {
    id: String,
    name: String,
    args: String,
    started: bool,
}

/// Turns Chat Completions stream chunks into `StreamEvent`s and a `Response`.
#[derive(Debug, Default)]
pub struct ChatAssembler {
    model: Option<String>,
    text: String,
    text_open: bool,
    calls: BTreeMap<u64, Call>,
    /// The tool call whose block is open.
    open_call: Option<u64>,
    finish: Option<String>,
    usage: Option<Usage>,
    done: bool,
    /// Tool-argument bytes of every call so far, against the shared cap.
    args_bytes: usize,
}

fn u32_of(v: &Value) -> u32 {
    v.as_u64()
        .map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX))
}

/// An in-stream `{"error": ...}` mapped by its type, code or status.
fn stream_error(e: &Value, raw: &str) -> ProviderError {
    let field = |k: &str| e[k].as_str().unwrap_or("").to_ascii_lowercase();
    let status = e["status"].as_u64().or_else(|| e["code"].as_u64());
    let words = format!("{} {}", field("type"), field("code"));
    if status == Some(429) || words.contains("rate_limit") {
        ProviderError::RateLimited { retry_after: None }
    } else if matches!(status, Some(503 | 529)) || words.contains("overloaded") {
        ProviderError::Overloaded
    } else {
        ProviderError::BadRequest(error_message(raw))
    }
}

impl ChatAssembler {
    /// True once `[DONE]` has arrived.
    pub fn is_done(&self) -> bool {
        self.done
    }

    fn close_open(&mut self, sink: &mut dyn StreamSink) {
        if self.text_open || self.open_call.take().is_some() {
            self.text_open = false;
            sink.event(StreamEvent::BlockDone);
        }
    }

    /// Handle one `data:` payload.
    pub fn handle(&mut self, data: &str, sink: &mut dyn StreamSink) -> Result<(), ProviderError> {
        let data = data.trim();
        if data.is_empty() {
            return Ok(());
        }
        if data == "[DONE]" {
            self.done = true;
            return Ok(());
        }
        let v: Value = serde_json::from_str(data).map_err(|_| bad_stream("chunk is not JSON"))?;
        if !v["error"].is_null() {
            return Err(stream_error(&v["error"], data));
        }
        if let Some(m) = v["model"].as_str() {
            self.model.get_or_insert_with(|| m.to_string());
        }
        if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
            let prompt = u32_of(&u["prompt_tokens"]);
            let cached = u32_of(&u["prompt_tokens_details"]["cached_tokens"]).min(prompt);
            self.usage = Some(Usage {
                // `input` is uncached input; the cached part is priced apart.
                input: prompt - cached,
                output: u32_of(&u["completion_tokens"]),
                cache_read: cached,
                cache_write: 0,
            });
        }
        let Some(choice) = v["choices"].as_array().and_then(|c| c.first()) else {
            return Ok(());
        };
        let delta = &choice["delta"];
        if let Some(t) = delta["content"].as_str().filter(|t| !t.is_empty()) {
            if !self.text_open {
                self.close_open(sink);
                self.text_open = true;
            }
            if self.text.len() + t.len() > crate::transport::MAX_TEXT_BYTES {
                return Err(crate::transport::text_over());
            }
            self.text.push_str(t);
            sink.event(StreamEvent::TextDelta(t.to_string()));
        }
        if let Some(calls) = delta["tool_calls"].as_array() {
            for c in calls {
                // No index: continue the open call, else start a new one.
                let idx = c["index"]
                    .as_u64()
                    .or(self.open_call)
                    .unwrap_or(self.calls.len() as u64);
                if self.open_call != Some(idx) {
                    self.close_open(sink);
                    self.open_call = Some(idx);
                }
                let call = self.calls.entry(idx).or_default();
                // Id and name are set, never appended (some servers repeat
                // them in every delta), and fixed once the call started.
                if !call.started {
                    if let Some(id) = c["id"].as_str().filter(|s| !s.is_empty()) {
                        call.id = id.to_string();
                    }
                    if let Some(n) = c["function"]["name"].as_str().filter(|s| !s.is_empty()) {
                        call.name = n.to_string();
                    }
                }
                if !call.started && !call.name.is_empty() {
                    if call.id.is_empty() {
                        call.id = fallback_id();
                    }
                    call.started = true;
                    sink.event(StreamEvent::ToolUseStart {
                        id: call.id.clone(),
                        name: call.name.clone(),
                    });
                    if !call.args.is_empty() {
                        sink.event(StreamEvent::ToolUseInputDelta {
                            id: call.id.clone(),
                            partial_json: call.args.clone(),
                        });
                    }
                }
                if let Some(a) = c["function"]["arguments"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                {
                    self.args_bytes = self.args_bytes.saturating_add(a.len());
                    if self.args_bytes > MAX_TOOL_ARGS_BYTES {
                        return Err(crate::transport::args_over());
                    }
                    call.args.push_str(a);
                    if call.started {
                        sink.event(StreamEvent::ToolUseInputDelta {
                            id: call.id.clone(),
                            partial_json: a.to_string(),
                        });
                    }
                }
            }
        }
        if let Some(f) = choice["finish_reason"].as_str() {
            self.finish = Some(f.to_string());
        }
        Ok(())
    }

    /// The assembled response once the stream has ended.
    pub fn finish(
        mut self,
        fallback_model: &str,
        sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        let Some(finish) = self.finish.take() else {
            return Err(bad_stream("stream ended before a finish_reason"));
        };
        self.close_open(sink);
        let mut blocks = Vec::new();
        if !self.text.is_empty() {
            blocks.push(Block::Text(std::mem::take(&mut self.text)));
        }
        for (_, c) in std::mem::take(&mut self.calls) {
            if c.name.is_empty() {
                return Err(bad_stream("tool call without a name"));
            }
            let input = if c.args.trim().is_empty() {
                json!({})
            } else {
                // Kept as text for the turn loop's one strict repair
                // (`govrun_tools::repair`); never run as is.
                serde_json::from_str(&c.args).unwrap_or_else(|_| Value::String(c.args.clone()))
            };
            blocks.push(Block::ToolUse {
                id: c.id,
                name: c.name,
                input,
            });
        }
        let usage_reported = self.usage.is_some();
        let usage = self.usage.unwrap_or_default();
        sink.event(StreamEvent::Done(usage));
        Ok(Response {
            blocks,
            stop: stop_reason(&finish),
            usage,
            usage_reported,
            model: self.model.unwrap_or_else(|| fallback_model.to_string()),
        })
    }
}

/// Assemble a complete SSE body (for tests and replays).
pub fn assemble_sse(body: &str, sink: &mut dyn StreamSink) -> Result<Response, ProviderError> {
    let mut sse = SseParser::default();
    let mut asm = ChatAssembler::default();
    let mut events = sse.push(body.as_bytes());
    events.extend(sse.finish());
    for ev in events {
        asm.handle(&ev.data, sink)?;
    }
    asm.finish("", sink)
}

/// An image as a Chat Completions content part (`image_url` with a data
/// URL).
pub fn chat_image_part(img: &crate::Image) -> Value {
    json!({ "type": "image_url", "image_url": { "url": img.data_url() } })
}

/// An image as a Responses API input part (`input_image`).
pub fn responses_image_part(img: &crate::Image) -> Value {
    json!({ "type": "input_image", "image_url": img.data_url() })
}
