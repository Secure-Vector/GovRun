//! Provider-neutral request, response and streaming types.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Who authored a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
}

/// One content block inside a message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Block {
    Text(String),
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
    ToolResult {
        tool_use_id: String,
        content: String,
        is_error: bool,
    },
    /// An image: its media type and bytes, already within the caps
    /// ([`crate::images::prepare`]). Sent in a user message only.
    Image(Image),
}

/// The image formats every provider here takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageMedia {
    Png,
    Jpeg,
    Gif,
    Webp,
}

impl ImageMedia {
    /// The MIME type (`image/png`).
    pub fn mime(self) -> &'static str {
        match self {
            ImageMedia::Png => "image/png",
            ImageMedia::Jpeg => "image/jpeg",
            ImageMedia::Gif => "image/gif",
            ImageMedia::Webp => "image/webp",
        }
    }

    /// The short format name (`png`), as Bedrock's `format` and Ollama
    /// name it.
    pub fn name(self) -> &'static str {
        match self {
            ImageMedia::Png => "png",
            ImageMedia::Jpeg => "jpeg",
            ImageMedia::Gif => "gif",
            ImageMedia::Webp => "webp",
        }
    }

    /// The format a MIME type names, if it is one of the four.
    pub fn from_mime(mime: &str) -> Option<Self> {
        match mime {
            "image/png" => Some(ImageMedia::Png),
            "image/jpeg" | "image/jpg" => Some(ImageMedia::Jpeg),
            "image/gif" => Some(ImageMedia::Gif),
            "image/webp" => Some(ImageMedia::Webp),
            _ => None,
        }
    }
}

/// One image as sent: its format and bytes. The bytes are shared, so a
/// request clone does not copy them; serialised as base64.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Image {
    pub media: ImageMedia,
    #[serde(with = "b64")]
    pub data: std::sync::Arc<Vec<u8>>,
}

impl Image {
    /// The bytes as standard base64, as every JSON API takes them.
    pub fn base64(&self) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(self.data.as_slice())
    }

    /// A `data:` URL (OpenAI's `image_url`).
    pub fn data_url(&self) -> String {
        format!("data:{};base64,{}", self.media.mime(), self.base64())
    }
}

mod b64 {
    use base64::Engine as _;
    use serde::{Deserialize, Deserializer, Serializer};
    use std::sync::Arc;

    pub fn serialize<S: Serializer>(data: &Arc<Vec<u8>>, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&base64::engine::general_purpose::STANDARD.encode(data.as_slice()))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Arc<Vec<u8>>, D::Error> {
        let text = String::deserialize(d)?;
        base64::engine::general_purpose::STANDARD
            .decode(text)
            .map(Arc::new)
            .map_err(serde::de::Error::custom)
    }
}

/// A conversation message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub blocks: Vec<Block>,
}

impl Message {
    /// A user message holding one text block.
    pub fn user_text(text: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            blocks: vec![Block::Text(text.into())],
        }
    }
}

/// One system prompt block. `cache` marks it as part of the cached prefix.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemBlock {
    pub text: String,
    pub cache: bool,
    /// A short block sent after everything else that never moves a cache
    /// breakpoint (uncached; the breakpoints are placed as if it were not
    /// there).
    #[serde(default)]
    pub tail: bool,
}

/// A tool the model may call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    pub cache: bool,
}

/// How hard the model should reason, in the harness's four words. Each
/// provider maps a level through the model's [`crate::EffortMap`]; a model
/// that cannot map it is sent nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Effort {
    Low,
    Medium,
    High,
    Max,
}

impl Effort {
    /// Every level, lowest first.
    pub const ALL: [Effort; 4] = [Effort::Low, Effort::Medium, Effort::High, Effort::Max];

    /// The config word for this level.
    pub fn as_str(self) -> &'static str {
        match self {
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
            Effort::Max => "max",
        }
    }
}

impl std::fmt::Display for Effort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for Effort {
    type Err = String;

    /// Lowercase words only: `low`, `medium`, `high`, `max`.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Effort::ALL
            .into_iter()
            .find(|e| e.as_str() == s)
            .ok_or_else(|| format!("unknown effort `{s}`: expected one of low, medium, high, max"))
    }
}

impl Serialize for Effort {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for Effort {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let word = String::deserialize(d)?;
        word.parse().map_err(serde::de::Error::custom)
    }
}

/// A complete model request.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Request {
    pub system: Vec<SystemBlock>,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
    pub max_output: u32,
    /// Reasoning effort for this call; `None` sends nothing (the provider's
    /// own default).
    #[serde(default)]
    pub effort: Option<Effort>,
    /// The ceiling on this call (`[limits] call_deadline_s`); `None` sizes
    /// it from `max_output` ([`crate::call_deadline`]). Never sent.
    #[serde(skip)]
    pub deadline: Option<std::time::Duration>,
}

/// Why the model stopped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    EndTurn,
    ToolUse,
    MaxTokens,
    StopSequence,
    Refusal,
    PauseTurn,
    /// A reason this build does not know yet, kept verbatim.
    Other(String),
}

impl StopReason {
    /// Map the API's `stop_reason` string; unknown values are kept, not lost.
    pub fn from_api(s: &str) -> Self {
        match s {
            "end_turn" => Self::EndTurn,
            "tool_use" => Self::ToolUse,
            "max_tokens" => Self::MaxTokens,
            "stop_sequence" => Self::StopSequence,
            "refusal" => Self::Refusal,
            "pause_turn" => Self::PauseTurn,
            other => Self::Other(other.to_string()),
        }
    }
}

/// Token accounting for one call, as reported by the provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Usage {
    pub input: u32,
    pub output: u32,
    pub cache_read: u32,
    pub cache_write: u32,
}

/// The assembled result of one call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    pub blocks: Vec<Block>,
    pub stop: StopReason,
    pub usage: Usage,
    /// False when the stream ended without any usage report: `usage` is then
    /// zero and means "unknown", never "free".
    #[serde(default = "usage_reported_default")]
    pub usage_reported: bool,
    pub model: String,
}

fn usage_reported_default() -> bool {
    true
}

/// Incremental events emitted while a response streams in.
#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    TextDelta(String),
    ToolUseStart { id: String, name: String },
    ToolUseInputDelta { id: String, partial_json: String },
    BlockDone,
    Done(Usage),
}

/// Receives stream events as they arrive.
pub trait StreamSink: Send {
    fn event(&mut self, e: StreamEvent);

    /// A request opened its stream (the vendor may bill it) and the stream
    /// failed; the provider may retry it. Called once per such attempt so
    /// the caller can record what it cost. The default ignores it.
    fn attempt_failed(&mut self) {}

    /// The provider was rate limited and waits `wait` before retry
    /// `retry` of `of`. Called before the wait; no stream event. The
    /// default ignores it.
    fn retrying(&mut self, _retry: u32, _of: u32, _wait: std::time::Duration) {}
}

/// A sink that drops every event.
#[derive(Debug, Default, Clone, Copy)]
pub struct NullSink;

impl StreamSink for NullSink {
    fn event(&mut self, _e: StreamEvent) {}
}

/// A sink that keeps every event, in order.
#[derive(Debug, Default, Clone)]
pub struct VecSink(pub Vec<StreamEvent>);

impl StreamSink for VecSink {
    fn event(&mut self, e: StreamEvent) {
        self.0.push(e);
    }
}

/// How long a key check ([`crate::Provider::check_key`]) waits for the
/// vendor before it gives up and lets the session start.
pub const KEY_CHECK_DEADLINE: Duration = Duration::from_secs(5);

/// What a key check found: a free request (a model list, never a
/// generation) sent with the key the provider's calls carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyCheck {
    /// The vendor took the key.
    Ok,
    /// The vendor refused the key: HTTP 401.
    Rejected { status: u16 },
    /// No answer either way: the network, the time running out, a 5xx or
    /// a 429. The reason, never the key.
    Unknown(String),
    /// No free check for this provider (local, Bedrock, an endpoint with
    /// no model list, no key to check).
    Skipped,
}

impl KeyCheck {
    /// The word the audit records: `ok`, `rejected`, `unknown`, `skipped`.
    pub fn outcome(&self) -> &'static str {
        match self {
            KeyCheck::Ok => "ok",
            KeyCheck::Rejected { .. } => "rejected",
            KeyCheck::Unknown(_) => "unknown",
            KeyCheck::Skipped => "skipped",
        }
    }

    /// The check for an HTTP status: 2xx takes the key, 401 refuses it,
    /// 404 and 405 mean the endpoint has no model list, and anything else
    /// says nothing about the key: a 403 (a valid key may lack the scope
    /// to list models, or a gateway may refuse the list), a 429, a 5xx.
    pub fn of_status(status: u16) -> KeyCheck {
        match status {
            200..=299 => KeyCheck::Ok,
            401 => KeyCheck::Rejected { status },
            403 => {
                KeyCheck::Unknown("the vendor does not let this key list models (403)".to_string())
            }
            404 | 405 => KeyCheck::Skipped,
            429 => KeyCheck::Unknown("rate limited (HTTP 429)".to_string()),
            s => KeyCheck::Unknown(format!("HTTP {s}")),
        }
    }
}

/// Errors any provider can return. Messages never carry credentials.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ProviderError {
    #[error("authentication failed (check the API key)")]
    Auth,
    #[error("rate limited")]
    RateLimited { retry_after: Option<Duration> },
    #[error("provider overloaded")]
    Overloaded,
    #[error("bad request: {0}")]
    BadRequest(String),
    #[error("transport error: {0}")]
    Transport(String),
    #[error("unknown model `{0}`: add it to the catalog or set its context window in config")]
    UnknownModel(String),
    /// A local model the catalog does not list that the Ollama server could
    /// not resolve; the text names the server URL and the model.
    #[error("{0}")]
    LocalModel(String),
    /// A decision model's vendor refused the key or the account: HTTP
    /// 401, 402 or 403. The message is the vendor's, scrubbed of the key.
    #[error("HTTP {status}: {message}")]
    Refused { status: u16, message: String },
}
