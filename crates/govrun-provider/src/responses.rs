//! The OpenAI Responses API path of [`crate::OpenAiProvider`], for models
//! the catalog marks `wire = "responses"`: the request body, the stream
//! assembler and the in-memory table of reasoning items.
//!
//! Requests are stateless: `store: false`, the whole conversation every
//! turn, never a `previous_response_id`. The reasoning items a response
//! returns (opaque, with `encrypted_content`) are held in memory only, by
//! the provider instance that received them, and sent back only with the
//! tool calls they came with.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::sync::Mutex;

use serde_json::{Map, Value, json};

use crate::catalog::ModelInfo;
use crate::transport::{MAX_TOOL_ARGS_BYTES, bad_stream, fallback_id};
use crate::types::{
    Block, ProviderError, Request, Response, Role, StopReason, StreamEvent, StreamSink, Usage,
};

/// The smallest `max_output_tokens` sent: reasoning shares the budget, so a
/// small cap can end a response before it writes anything.
pub const MIN_OUTPUT_TOKENS: u32 = 25_000;

/// Largest single reasoning item kept (256 KiB, as JSON).
pub const MAX_REASONING_ITEM_BYTES: usize = 256 * 1024;
/// Largest set of reasoning items kept for one response (1 MiB).
pub const MAX_REASONING_RESPONSE_BYTES: usize = 1024 * 1024;
/// Most responses the table holds; the oldest goes first.
pub const MAX_REASONING_RESPONSES: usize = 64;
/// Largest total the table holds (4 MiB); the oldest goes first.
pub const MAX_REASONING_TOTAL_BYTES: usize = 4 * 1024 * 1024;
/// Most reasoning items kept from one response.
pub const MAX_REASONING_ITEMS: usize = 64;
/// Most output items one response may open (calls and item ids); more is a
/// malformed stream.
pub const MAX_OUTPUT_ITEMS: usize = 256;
/// Longest error code shown, in characters.
const MAX_CODE_CHARS: usize = 64;

struct Entry {
    /// The response's tool call ids, in order.
    key: Vec<String>,
    items: Vec<Value>,
    bytes: usize,
}

#[derive(Default)]
struct Table {
    entries: VecDeque<Entry>,
    bytes: usize,
}

/// Reasoning items of recent responses, keyed by the ordered call ids of
/// the response that returned them. Memory only: never written anywhere,
/// never logged. A lookup that does not match exactly finds nothing, and a
/// request without them is still valid.
#[derive(Default)]
pub struct ReasoningTable {
    inner: Mutex<Table>,
}

impl fmt::Debug for ReasoningTable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReasoningTable")
            .field("responses", &self.len())
            .finish()
    }
}

impl ReasoningTable {
    fn lock(&self) -> std::sync::MutexGuard<'_, Table> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Keep `items` for the response whose calls are `key`. Nothing is kept
    /// for a response without calls, or when an item or the set is over
    /// its cap; older responses are evicted to stay within the table caps.
    pub fn store(&self, key: Vec<String>, items: Vec<Value>) {
        if key.is_empty() || items.is_empty() {
            return;
        }
        let mut bytes = 0usize;
        for it in &items {
            let n = serde_json::to_string(it).map_or(usize::MAX, |s| s.len());
            if n > MAX_REASONING_ITEM_BYTES {
                return;
            }
            bytes = bytes.saturating_add(n);
        }
        if bytes > MAX_REASONING_RESPONSE_BYTES {
            return;
        }
        let mut t = self.lock();
        if let Some(pos) = t.entries.iter().position(|e| e.key == key)
            && let Some(old) = t.entries.remove(pos)
        {
            t.bytes -= old.bytes;
        }
        while !t.entries.is_empty()
            && (t.entries.len() >= MAX_REASONING_RESPONSES
                || t.bytes + bytes > MAX_REASONING_TOTAL_BYTES)
        {
            if let Some(old) = t.entries.pop_front() {
                t.bytes -= old.bytes;
            }
        }
        t.bytes += bytes;
        t.entries.push_back(Entry { key, items, bytes });
    }

    /// The items stored for exactly these call ids, in this order.
    pub fn lookup(&self, ids: &[&str]) -> Option<Vec<Value>> {
        if ids.is_empty() {
            return None;
        }
        let t = self.lock();
        t.entries
            .iter()
            .find(|e| e.key.len() == ids.len() && e.key.iter().zip(ids).all(|(a, b)| a == b))
            .map(|e| e.items.clone())
    }

    /// How many responses are held.
    pub fn len(&self) -> usize {
        self.lock().entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Bytes held, all responses together.
    pub fn bytes(&self) -> usize {
        self.lock().bytes
    }
}

/// The output cap sent for a Responses model: the model's clamped output,
/// raised to [`MIN_OUTPUT_TOKENS`] (never past the model's own limit).
pub fn output_cap(model: &ModelInfo, wanted: u32) -> u32 {
    let floor = if model.max_output == 0 {
        MIN_OUTPUT_TOKENS
    } else {
        MIN_OUTPUT_TOKENS.min(model.max_output)
    };
    // The same floor the budget check reads (`ModelInfo::min_output`).
    debug_assert!(!model.uses_responses() || floor == model.min_output());
    model.clamp_output(wanted).max(floor)
}

/// Build the Responses API body. System blocks join into `instructions`;
/// tool uses become `function_call` items and tool results
/// `function_call_output` items (an error result is prefixed `error: `);
/// reasoning items from `reasoning` go back before the calls they came
/// with when the call ids match exactly.
pub fn request_body(model: &ModelInfo, req: &Request, reasoning: &ReasoningTable) -> Value {
    let mut input: Vec<Value> = Vec::new();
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
                if !text.is_empty() {
                    input.push(json!({
                        "role": "assistant",
                        "content": [{ "type": "output_text", "text": text }],
                    }));
                }
                let ids: Vec<&str> = m
                    .blocks
                    .iter()
                    .filter_map(|b| match b {
                        Block::ToolUse { id, .. } => Some(id.as_str()),
                        _ => None,
                    })
                    .collect();
                if let Some(items) = reasoning.lookup(&ids) {
                    input.extend(items);
                }
                for b in &m.blocks {
                    if let Block::ToolUse {
                        id,
                        name,
                        input: args,
                    } = b
                    {
                        input.push(json!({
                            "type": "function_call",
                            "call_id": id,
                            "name": name,
                            "arguments": args.to_string(),
                        }));
                    }
                }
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
                            let output = if *is_error {
                                format!("error: {content}")
                            } else {
                                content.clone()
                            };
                            input.push(json!({
                                "type": "function_call_output",
                                "call_id": tool_use_id,
                                "output": output,
                            }));
                        }
                        Block::Text(t) => texts.push(t.as_str()),
                        Block::Image(img) => images.push(crate::openai::responses_image_part(img)),
                        Block::ToolUse { .. } => {}
                    }
                }
                if !texts.is_empty() || !images.is_empty() {
                    let mut parts: Vec<Value> = Vec::new();
                    if !texts.is_empty() {
                        parts.push(json!({ "type": "input_text", "text": texts.join("\n") }));
                    }
                    parts.extend(images);
                    input.push(json!({ "role": "user", "content": parts }));
                }
            }
        }
    }
    let mut body = Map::new();
    body.insert("model".into(), json!(model.id));
    if !req.system.is_empty() {
        let text: Vec<&str> = req.system.iter().map(|s| s.text.as_str()).collect();
        body.insert("instructions".into(), json!(text.join("\n\n")));
    }
    body.insert("input".into(), Value::Array(input));
    if !req.tools.is_empty() {
        let tools: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.input_schema,
                    "strict": false,
                })
            })
            .collect();
        body.insert("tools".into(), Value::Array(tools));
        body.insert("tool_choice".into(), json!("auto"));
    }
    body.insert(
        "max_output_tokens".into(),
        json!(output_cap(model, req.max_output)),
    );
    if let Some(level) = req.effort
        && let Some((key, value)) = model.effort_param(level)
    {
        body.insert(key.into(), value);
    }
    body.insert("stream".into(), json!(true));
    body.insert("store".into(), json!(false));
    body.insert("include".into(), json!(["reasoning.encrypted_content"]));
    Value::Object(body)
}

fn u32_of(v: &Value) -> u32 {
    v.as_u64()
        .map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX))
}

/// Usage from a Responses API `usage` object. `input_tokens_details` gives
/// `cached_tokens` (read from the cache) and `cache_write_tokens` (written
/// to it); both are taken out of `input` so each is priced once:
/// `input_tokens` includes `cache_write_tokens` (seen on the vendor's
/// responses, 2026-11-12). `output_tokens` includes the reasoning tokens.
pub fn responses_usage(u: &Value) -> Usage {
    let input = u32_of(&u["input_tokens"]);
    let details = &u["input_tokens_details"];
    let cache_read = u32_of(&details["cached_tokens"]);
    let cache_write = u32_of(&details["cache_write_tokens"]);
    Usage {
        input: input.saturating_sub(cache_read).saturating_sub(cache_write),
        output: u32_of(&u["output_tokens"]),
        cache_read,
        cache_write,
    }
}

/// The error a `response.failed` event's `response.error`, or an `error`
/// event, describes. The message is the provider's (shortened), never the
/// raw event.
pub fn event_error(e: &Value) -> ProviderError {
    let code: String = e["code"]
        .as_str()
        .unwrap_or("")
        .to_ascii_lowercase()
        .chars()
        .take(MAX_CODE_CHARS)
        .collect();
    let message: String = e["message"]
        .as_str()
        .filter(|m| !m.trim().is_empty())
        .unwrap_or("the provider reported an error without a message")
        .chars()
        .take(500)
        .collect();
    match code.as_str() {
        "rate_limit_exceeded" => ProviderError::RateLimited { retry_after: None },
        "server_error" => ProviderError::Transport(format!("server_error: {message}")),
        "" => ProviderError::BadRequest(message),
        c => ProviderError::BadRequest(format!("{c}: {message}")),
    }
}

#[derive(Debug, Default)]
struct Call {
    call_id: String,
    name: String,
    args: String,
    started: bool,
    /// The final item from `response.output_item.done`.
    done: Option<(String, String, String)>,
}

#[derive(Debug)]
enum Terminal {
    Completed,
    Incomplete(String),
}

/// Turns Responses API stream events into `StreamEvent`s, a `Response` and
/// the response's reasoning items. `Debug` shows counts only.
#[derive(Default)]
pub struct ResponsesAssembler {
    model: Option<String>,
    text: String,
    text_open: bool,
    /// Function calls by output index.
    calls: BTreeMap<u64, Call>,
    /// Output index of each item id seen.
    items: BTreeMap<String, u64>,
    open_call: Option<u64>,
    reasoning: Vec<Value>,
    /// Bytes of `reasoning`, as JSON.
    reasoning_bytes: usize,
    /// Set once the response's reasoning went over its cap: no more kept.
    reasoning_full: bool,
    terminal: Option<Terminal>,
    usage: Option<Usage>,
    args_bytes: usize,
}

impl fmt::Debug for ResponsesAssembler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResponsesAssembler")
            .field("text_bytes", &self.text.len())
            .field("calls", &self.calls.len())
            .field("items", &self.items.len())
            .field("reasoning_items", &self.reasoning.len())
            .field("reasoning_bytes", &self.reasoning_bytes)
            .field("done", &self.terminal.is_some())
            .finish()
    }
}

impl ResponsesAssembler {
    /// True once `response.completed` or `response.incomplete` arrived.
    pub fn is_done(&self) -> bool {
        self.terminal.is_some()
    }

    fn close_open(&mut self, sink: &mut dyn StreamSink) {
        if self.text_open || self.open_call.take().is_some() {
            self.text_open = false;
            sink.event(StreamEvent::BlockDone);
        }
    }

    fn text(&mut self, t: &str, sink: &mut dyn StreamSink) -> Result<(), ProviderError> {
        if t.is_empty() {
            return Ok(());
        }
        if !self.text_open {
            self.close_open(sink);
            self.text_open = true;
        }
        if self.text.len() + t.len() > crate::transport::MAX_TEXT_BYTES {
            return Err(crate::transport::text_over());
        }
        self.text.push_str(t);
        sink.event(StreamEvent::TextDelta(t.to_string()));
        Ok(())
    }

    fn index_of(&self, v: &Value) -> Option<u64> {
        v["output_index"].as_u64().or_else(|| {
            v["item_id"]
                .as_str()
                .and_then(|id| self.items.get(id).copied())
        })
    }

    /// The call at `idx`, created when new, within [`MAX_OUTPUT_ITEMS`].
    fn call_at(&mut self, idx: u64) -> Result<&mut Call, ProviderError> {
        if !self.calls.contains_key(&idx) && self.calls.len() >= MAX_OUTPUT_ITEMS {
            return Err(bad_stream("more than 256 output items"));
        }
        Ok(self.calls.entry(idx).or_default())
    }

    /// Remember the output index of item `id`, within [`MAX_OUTPUT_ITEMS`].
    fn note_item(&mut self, id: &str, idx: u64) -> Result<(), ProviderError> {
        if !self.items.contains_key(id) && self.items.len() >= MAX_OUTPUT_ITEMS {
            return Err(bad_stream("more than 256 output items"));
        }
        self.items.insert(id.to_string(), idx);
        Ok(())
    }

    /// Keep one reasoning item within the per-item, per-response and count
    /// caps: an item over its cap is dropped; past the response cap nothing
    /// more is kept.
    fn keep_reasoning(&mut self, item: &Value) {
        if self.reasoning_full {
            return;
        }
        let n = serde_json::to_string(item).map_or(usize::MAX, |s| s.len());
        if n > MAX_REASONING_ITEM_BYTES {
            return;
        }
        if self.reasoning.len() >= MAX_REASONING_ITEMS
            || self.reasoning_bytes.saturating_add(n) > MAX_REASONING_RESPONSE_BYTES
        {
            self.reasoning_full = true;
            return;
        }
        self.reasoning_bytes += n;
        self.reasoning.push(item.clone());
    }

    fn add_args(&mut self, n: usize) -> Result<(), ProviderError> {
        self.args_bytes = self.args_bytes.saturating_add(n);
        if self.args_bytes > MAX_TOOL_ARGS_BYTES {
            return Err(crate::transport::args_over());
        }
        Ok(())
    }

    fn start(&mut self, idx: u64, sink: &mut dyn StreamSink) {
        if self.open_call != Some(idx) {
            self.close_open(sink);
            self.open_call = Some(idx);
        }
        let Some(call) = self.calls.get_mut(&idx) else {
            return;
        };
        if call.started || call.name.is_empty() {
            return;
        }
        if call.call_id.is_empty() {
            call.call_id = fallback_id();
        }
        call.started = true;
        sink.event(StreamEvent::ToolUseStart {
            id: call.call_id.clone(),
            name: call.name.clone(),
        });
        if !call.args.is_empty() {
            sink.event(StreamEvent::ToolUseInputDelta {
                id: call.call_id.clone(),
                partial_json: call.args.clone(),
            });
        }
    }

    /// Handle one `data:` payload.
    pub fn handle(&mut self, data: &str, sink: &mut dyn StreamSink) -> Result<(), ProviderError> {
        let data = data.trim();
        if data.is_empty() || data == "[DONE]" {
            return Ok(());
        }
        let v: Value = serde_json::from_str(data).map_err(|_| bad_stream("event is not JSON"))?;
        match v["type"].as_str().unwrap_or("") {
            "response.output_text.delta" | "response.refusal.delta" => {
                self.text(v["delta"].as_str().unwrap_or(""), sink)?;
            }
            "response.output_item.added" => {
                let item = &v["item"];
                let idx = v["output_index"]
                    .as_u64()
                    .unwrap_or(self.calls.len() as u64);
                if let Some(id) = item["id"].as_str() {
                    self.note_item(id, idx)?;
                }
                if item["type"] == "function_call" {
                    let call = self.call_at(idx)?;
                    if !call.started {
                        if let Some(c) = item["call_id"].as_str().filter(|s| !s.is_empty()) {
                            call.call_id = c.to_string();
                        }
                        if let Some(n) = item["name"].as_str().filter(|s| !s.is_empty()) {
                            call.name = n.to_string();
                        }
                    }
                    self.start(idx, sink);
                }
            }
            "response.function_call_arguments.delta" => {
                let Some(idx) = self.index_of(&v) else {
                    return Err(bad_stream("arguments for an unknown output item"));
                };
                let delta = v["delta"].as_str().unwrap_or("");
                if delta.is_empty() {
                    return Ok(());
                }
                self.add_args(delta.len())?;
                let call = self.call_at(idx)?;
                call.args.push_str(delta);
                if call.started {
                    let id = call.call_id.clone();
                    if self.open_call != Some(idx) {
                        self.close_open(sink);
                        self.open_call = Some(idx);
                    }
                    sink.event(StreamEvent::ToolUseInputDelta {
                        id,
                        partial_json: delta.to_string(),
                    });
                }
            }
            "response.output_item.done" => {
                let item = &v["item"];
                match item["type"].as_str().unwrap_or("") {
                    "function_call" => {
                        let idx = self.index_of(&v).unwrap_or(self.calls.len() as u64);
                        let args = item["arguments"].as_str().unwrap_or("");
                        let have = self.calls.get(&idx).map_or(0, |c| c.args.len());
                        self.add_args(args.len().saturating_sub(have))?;
                        let call = self.call_at(idx)?;
                        if call.done.is_some() {
                            return Ok(());
                        }
                        if !call.started {
                            if let Some(c) = item["call_id"].as_str().filter(|s| !s.is_empty()) {
                                call.call_id = c.to_string();
                            }
                            if let Some(n) = item["name"].as_str().filter(|s| !s.is_empty()) {
                                call.name = n.to_string();
                            }
                            if call.args.is_empty() {
                                call.args = args.to_string();
                            }
                        }
                        self.start(idx, sink);
                        let Some(call) = self.calls.get_mut(&idx) else {
                            return Ok(());
                        };
                        if call.name.is_empty() {
                            return Err(bad_stream("tool call without a name"));
                        }
                        let final_args = if args.is_empty() {
                            call.args.clone()
                        } else {
                            args.to_string()
                        };
                        call.done = Some((call.call_id.clone(), call.name.clone(), final_args));
                    }
                    "reasoning" => self.keep_reasoning(item),
                    _ => {}
                }
            }
            "response.completed" => {
                self.final_response(&v["response"]);
                self.terminal = Some(Terminal::Completed);
            }
            "response.incomplete" => {
                self.final_response(&v["response"]);
                let reason = v["response"]["incomplete_details"]["reason"]
                    .as_str()
                    .unwrap_or("unknown")
                    .to_string();
                self.terminal = Some(Terminal::Incomplete(reason));
            }
            "response.failed" => return Err(event_error(&v["response"]["error"])),
            "error" => {
                let e = if v["error"].is_object() {
                    &v["error"]
                } else {
                    &v
                };
                return Err(event_error(e));
            }
            _ => {}
        }
        Ok(())
    }

    fn final_response(&mut self, r: &Value) {
        if let Some(m) = r["model"].as_str() {
            self.model.get_or_insert_with(|| m.to_string());
        }
        if let Some(u) = r.get("usage").filter(|u| u.is_object()) {
            self.usage = Some(responses_usage(u));
        }
    }

    /// The assembled response and its reasoning items, once the stream has
    /// ended.
    pub fn finish(
        mut self,
        fallback_model: &str,
        sink: &mut dyn StreamSink,
    ) -> Result<(Response, Vec<Value>), ProviderError> {
        let Some(terminal) = self.terminal.take() else {
            return Err(bad_stream("stream ended before response.completed"));
        };
        let mut blocks = Vec::new();
        if !self.text.is_empty() {
            blocks.push(Block::Text(std::mem::take(&mut self.text)));
        }
        let complete = matches!(terminal, Terminal::Completed);
        for (_, c) in std::mem::take(&mut self.calls) {
            let Some((id, name, args)) = c.done else {
                // A call cut off by an incomplete response is dropped; in a
                // completed one it is a broken stream.
                if complete {
                    return Err(bad_stream("tool call without output_item.done"));
                }
                continue;
            };
            let input = if args.trim().is_empty() {
                json!({})
            } else {
                // Kept as text for the turn loop's one strict repair
                // (`govrun_tools::repair`); never run as is.
                serde_json::from_str(&args).unwrap_or(Value::String(args))
            };
            blocks.push(Block::ToolUse { id, name, input });
        }
        let has_calls = blocks.iter().any(|b| matches!(b, Block::ToolUse { .. }));
        let stop = match terminal {
            Terminal::Completed if has_calls => StopReason::ToolUse,
            Terminal::Completed => StopReason::EndTurn,
            Terminal::Incomplete(reason) => match reason.as_str() {
                "max_output_tokens" if !blocks.is_empty() => StopReason::MaxTokens,
                "max_output_tokens" => {
                    return Err(ProviderError::BadRequest(
                        "the response reached max_output_tokens before any answer \
                         (reasoning used the whole budget); try a lower effort"
                            .to_string(),
                    ));
                }
                "content_filter" if !blocks.is_empty() => StopReason::Refusal,
                "content_filter" => {
                    return Err(ProviderError::BadRequest(
                        "the response was stopped by the provider's content filter".to_string(),
                    ));
                }
                other => {
                    return Err(ProviderError::BadRequest(format!(
                        "the response ended incomplete ({other})"
                    )));
                }
            },
        };
        self.close_open(sink);
        let usage_reported = self.usage.is_some();
        let usage = self.usage.unwrap_or_default();
        sink.event(StreamEvent::Done(usage));
        let reasoning = if has_calls {
            std::mem::take(&mut self.reasoning)
        } else {
            Vec::new()
        };
        Ok((
            Response {
                blocks,
                stop,
                usage,
                usage_reported,
                model: self.model.unwrap_or_else(|| fallback_model.to_string()),
            },
            reasoning,
        ))
    }
}

/// The ordered tool call ids of a response: the reasoning table's key.
pub fn call_ids(r: &Response) -> Vec<String> {
    r.blocks
        .iter()
        .filter_map(|b| match b {
            Block::ToolUse { id, .. } => Some(id.clone()),
            _ => None,
        })
        .collect()
}

/// Assemble a complete Responses SSE body (for tests and replays).
pub fn assemble_sse(
    body: &str,
    sink: &mut dyn StreamSink,
) -> Result<(Response, Vec<Value>), ProviderError> {
    let mut sse = crate::anthropic::SseParser::default();
    let mut asm = ResponsesAssembler::default();
    let mut events = sse.push(body.as_bytes());
    events.extend(sse.finish());
    for ev in events {
        asm.handle(&ev.data, sink)?;
    }
    asm.finish("", sink)
}
