//! The bundled model catalog: per-model context window, output limit and
//! pricing, each traceable to the public page it was read from.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::types::{Effort, ProviderError, Usage};

const CATALOG_TOML: &str = include_str!("../assets/catalog.toml");

/// Which provider family serves a model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    Anthropic,
    Openai,
    Google,
    Ollama,
    /// Amazon Bedrock's Converse API, signed with AWS credentials. The
    /// provider is built only with the cargo feature `bedrock`.
    Bedrock,
}

/// True for a Bedrock model or inference profile id:
/// `anthropic.claude-...`, `openai.gpt-...` or `amazon.nova-...`, or one
/// behind a geography prefix (`us.`, `eu.`, `apac.`, `global.`, ...).
/// Checked before the Ollama colon rule, since Bedrock ids end in `:0`.
pub fn is_bedrock_id(id: &str) -> bool {
    BedrockFamily::of_id(id).is_some()
}

/// The model id a Bedrock id names, without its geography prefix:
/// `us.amazon.nova-pro-v1:0` is `amazon.nova-pro-v1:0`. An id that is not
/// a Bedrock id comes back as it is.
pub fn bedrock_base_id(id: &str) -> &str {
    match id.split_once('.') {
        Some((geo, rest))
            if !geo.is_empty()
                && geo.len() <= 8
                && geo.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
                && !BedrockFamily::ALL.iter().any(|f| f.vendor_prefix() == geo) =>
        {
            rest
        }
        _ => id,
    }
}

/// The model families GovRun runs on Bedrock. The family decides the
/// request shape: cache points only for Claude, and the effort field each
/// vendor documents for Converse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BedrockFamily {
    /// Anthropic Claude (`anthropic.claude-*`).
    Claude,
    /// OpenAI GPT and gpt-oss (`openai.gpt-*`).
    Gpt,
    /// Amazon Nova (`amazon.nova-*`).
    Nova,
}

impl BedrockFamily {
    pub const ALL: [BedrockFamily; 3] = [Self::Claude, Self::Gpt, Self::Nova];

    /// The family of a Bedrock model or profile id; `None` for any other id.
    pub fn of_id(id: &str) -> Option<Self> {
        let base = bedrock_base_id(id);
        Self::ALL
            .into_iter()
            .find(|f| base.starts_with(f.id_prefix()))
    }

    /// The family's catalog name (`claude`, `gpt`, `nova`).
    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Gpt => "gpt",
            Self::Nova => "nova",
        }
    }

    /// The family named `name` (as [`BedrockFamily::name`] writes it).
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.name() == name)
    }

    /// Who sells the family, as the Bedrock console names the vendor
    /// (`Anthropic`, `OpenAI`, `Amazon`).
    pub fn vendor(self) -> &'static str {
        match self {
            Self::Claude => "Anthropic",
            Self::Gpt => "OpenAI",
            Self::Nova => "Amazon",
        }
    }

    /// The vendor part of the model id (`anthropic`, `openai`, `amazon`).
    pub fn vendor_prefix(self) -> &'static str {
        match self {
            Self::Claude => "anthropic",
            Self::Gpt => "openai",
            Self::Nova => "amazon",
        }
    }

    /// How the family's model ids start, without a geography prefix.
    pub fn id_prefix(self) -> &'static str {
        match self {
            Self::Claude => "anthropic.claude",
            Self::Gpt => "openai.gpt",
            Self::Nova => "amazon.nova",
        }
    }
}

/// The catalog's `smoke` value for a Bedrock family whose tool-call smoke
/// (`scripts/smoke_providers.py --provider bedrock --family <f>`) has not
/// passed against a real account yet.
pub const SMOKE_PENDING: &str = "pending";

/// The note a model list adds to a row whose family's smoke is pending.
pub const TOOL_USE_UNTESTED: &str = "tool use untested";

impl ProviderKind {
    /// Routing guess for a model named only in config. It picks the wire
    /// protocol, never a number: windows and prices always come from the
    /// catalog or from the config override.
    pub fn infer(id: &str) -> Self {
        if is_bedrock_id(id) {
            Self::Bedrock
        } else if id.starts_with("claude-") {
            Self::Anthropic
        } else if id.contains(':') {
            // `<name>:<tag>` is a local Ollama model (`gpt-oss:20b` too):
            // checked before the OpenAI prefixes so code never leaves the
            // machine by accident.
            Self::Ollama
        } else if id.starts_with("gpt-")
            || (id.starts_with('o') && id[1..].starts_with(char::is_numeric))
        {
            Self::Openai
        } else if id.starts_with("gemini-") {
            Self::Google
        } else {
            Self::Ollama
        }
    }
}

impl ProviderKind {
    /// Routing by model name alone, or `None` when only config can decide:
    /// a Bedrock id ([`is_bedrock_id`]) is Bedrock, `claude-*` is Anthropic, `gpt-*` and `o<digit>*` are OpenAI,
    /// `gemini-*` is Google, and `<name>:<tag>` (a colon) is Ollama; the colon
    /// is checked before the OpenAI prefixes (`gpt-oss:20b` is local).
    /// Unlike [`ProviderKind::infer`] it never guesses.
    pub fn route(id: &str) -> Option<Self> {
        if is_bedrock_id(id) {
            Some(Self::Bedrock)
        } else if id.starts_with("claude-") {
            Some(Self::Anthropic)
        } else if id.contains(':') {
            Some(Self::Ollama)
        } else if id.starts_with("gpt-")
            || (id.starts_with('o') && id[1..].starts_with(|c: char| c.is_ascii_digit()))
        {
            Some(Self::Openai)
        } else if id.starts_with("gemini-") {
            Some(Self::Google)
        } else {
            None
        }
    }
}

impl ProviderKind {
    /// Whether this build has a provider that runs the family's models.
    /// Google models are listed for pricing and the picker only; Bedrock
    /// models run only in a build with the cargo feature `bedrock`.
    pub fn runs_in_this_build(self) -> bool {
        !(matches!(self, Self::Google)
            || (matches!(self, Self::Bedrock) && !cfg!(feature = "bedrock")))
    }
}

/// The mark `govrun models` and the pickers show beside a model this build
/// cannot run.
pub const NOT_IN_THIS_BUILD: &str = "not in this build";

impl ProviderKind {
    /// The family's lower-case name (`anthropic`, `openai`, `google`,
    /// `ollama`, `bedrock`), as the catalog's `api` key writes it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::Openai => "openai",
            Self::Google => "google",
            Self::Ollama => "ollama",
            Self::Bedrock => "bedrock",
        }
    }

    /// The family named `name` (as [`ProviderKind::name`] writes it).
    pub fn from_name(name: &str) -> Option<Self> {
        [
            Self::Anthropic,
            Self::Openai,
            Self::Google,
            Self::Ollama,
            Self::Bedrock,
        ]
        .into_iter()
        .find(|k| k.name() == name)
    }
}

/// The catalog's `auth` value for a model signed with AWS credentials.
pub const AUTH_AWS: &str = "aws";

/// `source_url` of an entry whose numbers come from the user's config.
pub const CONFIG_SOURCE: &str = "config";

/// The unit on every price the pickers and tables show.
pub const PER_UNIT: &str = "per 1M tokens";

/// A company that sells models in the catalog: the picker's groups, in
/// order. `key_env` is the conventional variable for its key; `None` for a
/// local server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Vendor {
    /// The catalog's `provider` value.
    pub id: &'static str,
    /// Display name.
    pub name: &'static str,
    pub key_env: Option<&'static str>,
}

const VENDORS: [Vendor; 16] = [
    Vendor {
        id: "anthropic",
        name: "Anthropic",
        key_env: Some("ANTHROPIC_API_KEY"),
    },
    Vendor {
        id: "openai",
        name: "OpenAI",
        key_env: Some("OPENAI_API_KEY"),
    },
    Vendor {
        id: "google",
        name: "Google",
        key_env: Some("GEMINI_API_KEY"),
    },
    Vendor {
        id: "deepseek",
        name: "DeepSeek",
        key_env: Some("DEEPSEEK_API_KEY"),
    },
    Vendor {
        id: "mistral",
        name: "Mistral",
        key_env: Some("MISTRAL_API_KEY"),
    },
    Vendor {
        id: "xai",
        name: "xAI",
        key_env: Some("XAI_API_KEY"),
    },
    Vendor {
        id: "groq",
        name: "Groq",
        key_env: Some("GROQ_API_KEY"),
    },
    Vendor {
        id: "together",
        name: "Together AI",
        key_env: Some("TOGETHER_API_KEY"),
    },
    Vendor {
        id: "fireworks",
        name: "Fireworks AI",
        key_env: Some("FIREWORKS_API_KEY"),
    },
    Vendor {
        id: "cerebras",
        name: "Cerebras",
        key_env: Some("CEREBRAS_API_KEY"),
    },
    Vendor {
        id: "moonshot",
        name: "Moonshot AI",
        key_env: Some("MOONSHOT_API_KEY"),
    },
    Vendor {
        id: "zhipu",
        name: "Z.ai (Zhipu)",
        key_env: Some("ZAI_API_KEY"),
    },
    Vendor {
        id: "qwen",
        name: "Qwen",
        key_env: Some("DASHSCOPE_API_KEY"),
    },
    Vendor {
        id: "minimax",
        name: "MiniMax",
        key_env: Some("MINIMAX_API_KEY"),
    },
    // Credentials come from the AWS chain (environment, profile, SSO,
    // role), never from one variable.
    Vendor {
        id: "bedrock",
        name: "Amazon Bedrock",
        key_env: None,
    },
    Vendor {
        id: "ollama",
        name: "Ollama (local)",
        key_env: None,
    },
];

/// Every vendor, in picker order.
pub fn vendors() -> &'static [Vendor] {
    &VENDORS
}

/// The vendor with this catalog `provider` id.
pub fn vendor(id: &str) -> Option<&'static Vendor> {
    VENDORS.iter().find(|v| v.id == id)
}

/// A provider the harness can run, for pickers and doctor output. Keys are
/// read from the environment only; nothing here holds a secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ProviderEntry {
    /// Stable id used in config (`[model] provider = "..."`).
    pub id: &'static str,
    /// Display name.
    pub name: &'static str,
    /// Environment variable holding the API key, if the provider takes one.
    pub env_key: Option<&'static str>,
    /// Environment variable that overrides the endpoint.
    pub base_url_env: &'static str,
    /// Default endpoint.
    pub default_base_url: &'static str,
    /// A request fails without a key.
    pub needs_key: bool,
    /// The catalog family whose models this provider serves.
    pub kind: ProviderKind,
}

const PROVIDERS: [ProviderEntry; 5] = [
    ProviderEntry {
        id: "anthropic",
        name: "Anthropic",
        env_key: Some("ANTHROPIC_API_KEY"),
        base_url_env: "ANTHROPIC_BASE_URL",
        default_base_url: crate::anthropic::DEFAULT_BASE_URL,
        needs_key: true,
        kind: ProviderKind::Anthropic,
    },
    ProviderEntry {
        id: "openai",
        name: "OpenAI",
        env_key: Some("OPENAI_API_KEY"),
        base_url_env: "OPENAI_BASE_URL",
        default_base_url: crate::openai::DEFAULT_BASE_URL,
        needs_key: true,
        kind: ProviderKind::Openai,
    },
    ProviderEntry {
        id: "openai-compatible",
        name: "OpenAI-compatible endpoint",
        env_key: Some("OPENAI_API_KEY"),
        base_url_env: "OPENAI_BASE_URL",
        default_base_url: crate::openai::DEFAULT_BASE_URL,
        needs_key: false,
        kind: ProviderKind::Openai,
    },
    // No key variable: the AWS credential chain signs each request. The
    // endpoint is computed from the region (`bedrock-runtime.<region>.
    // amazonaws.com`, see [`crate::pin::bedrock_host`]), so there is no
    // fixed default; the variable is the AWS SDK's own override name,
    // pinned like every other base URL.
    ProviderEntry {
        id: "bedrock",
        name: "Amazon Bedrock",
        env_key: None,
        base_url_env: "AWS_ENDPOINT_URL_BEDROCK_RUNTIME",
        default_base_url: "",
        needs_key: false,
        kind: ProviderKind::Bedrock,
    },
    ProviderEntry {
        id: "ollama",
        name: "Ollama (local)",
        env_key: None,
        base_url_env: "OLLAMA_HOST",
        default_base_url: crate::ollama::DEFAULT_BASE_URL,
        needs_key: false,
        kind: ProviderKind::Ollama,
    },
];

/// Every provider this build can run, in picker order: Bedrock only in a
/// build with the cargo feature `bedrock`. [`provider`] still finds it by
/// id, so a Bedrock model in a build without it gets a clear refusal.
pub fn providers() -> &'static [ProviderEntry] {
    static RUNNABLE: std::sync::OnceLock<Vec<ProviderEntry>> = std::sync::OnceLock::new();
    RUNNABLE.get_or_init(|| {
        PROVIDERS
            .iter()
            .filter(|p| p.kind.runs_in_this_build())
            .copied()
            .collect()
    })
}

/// The provider entry with this config id.
pub fn provider(id: &str) -> Option<&'static ProviderEntry> {
    PROVIDERS.iter().find(|p| p.id == id)
}

/// Which provider serves `model`: the configured provider id wins; else the
/// model name routes it ([`ProviderKind::route`]); else, when
/// `OPENAI_BASE_URL` is set, the OpenAI-compatible endpoint; else `None`
/// (config must say). Google has no runtime provider yet, so Gemini names
/// resolve to `None` too. `env` reads a variable (the process env in use).
pub fn select(
    model: &str,
    configured: Option<&str>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Option<&'static ProviderEntry> {
    if let Some(id) = configured {
        return provider(id);
    }
    match ProviderKind::route(model) {
        Some(ProviderKind::Anthropic) => provider("anthropic"),
        Some(ProviderKind::Openai) => provider("openai"),
        Some(ProviderKind::Ollama) => provider("ollama"),
        Some(ProviderKind::Bedrock) => provider("bedrock"),
        Some(ProviderKind::Google) => None,
        None => env("OPENAI_BASE_URL")
            .filter(|v| !v.trim().is_empty())
            .and_then(|_| provider("openai-compatible")),
    }
}

/// How a model maps the harness's four effort levels onto its wire format.
/// The per-model capability table: a model whose provider documents no
/// effort control is `None`, and nothing is ever sent for it. The TOML form
/// is the kebab-case name (`effort = "anthropic-effort"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EffortMap {
    /// Anthropic Messages `output_config: {"effort": level}`; never a
    /// `thinking` field.
    AnthropicEffort,
    /// Chat Completions `reasoning_effort`; `max` is sent as `xhigh`. Only
    /// for entries with `reasoning = true`.
    OpenaiReasoning,
    /// Ollama `/api/chat` top-level `think` string; `max` clamps to `high`.
    /// Only for the known thinking families ([`OLLAMA_THINKING_FAMILIES`]).
    OllamaThink,
    /// Moonshot Kimi K3 `reasoning_effort` (`low`, `high`, `max`); `medium`
    /// clamps up to `high`.
    KimiK3,
    /// MiniMax M3 top-level `thinking: {"type": ...}`: `low` disables it,
    /// every other level is `adaptive`.
    MinimaxToggle,
    /// Anthropic's `output_config: {"effort": level}` on Bedrock: Converse
    /// has no field for it, so the Bedrock provider sends it inside
    /// `additionalModelRequestFields` (Bedrock's Anthropic parameter
    /// reference, "Effort parameter").
    BedrockAnthropic,
    /// OpenAI Responses API `reasoning: {"effort": level}`; `max` is sent as
    /// `xhigh` unless the row names another word (`effort_max`). Only for
    /// entries with `wire = "responses"`.
    OpenaiResponses,
    /// Nothing is sent at any level.
    #[default]
    None,
}

/// Ollama model name prefixes that document the `think` parameter.
pub const OLLAMA_THINKING_FAMILIES: [&str; 2] = ["deepseek-r1", "qwen3"];

impl EffortMap {
    /// The exact key and value this map writes at the top level of the
    /// request body for `level`, or `None` when nothing must be sent.
    ///
    /// This is the map alone. To learn whether a request for a model
    /// actually carries the parameter, ask [`ModelInfo::effort_param`]: it
    /// adds the per-model conditions (the `reasoning` flag, the Ollama
    /// thinking families) and is what every request builder calls.
    pub fn param(&self, level: Effort) -> Option<(&'static str, serde_json::Value)> {
        use serde_json::json;
        let word = level.as_str();
        match self {
            Self::AnthropicEffort | Self::BedrockAnthropic => {
                Some(("output_config", json!({ "effort": word })))
            }
            Self::OpenaiReasoning => {
                let v = if level == Effort::Max { "xhigh" } else { word };
                Some(("reasoning_effort", json!(v)))
            }
            Self::OllamaThink => {
                let v = if level == Effort::Max { "high" } else { word };
                Some(("think", json!(v)))
            }
            Self::KimiK3 => {
                let v = if level == Effort::Medium {
                    "high"
                } else {
                    word
                };
                Some(("reasoning_effort", json!(v)))
            }
            Self::OpenaiResponses => {
                let v = if level == Effort::Max { "xhigh" } else { word };
                Some(("reasoning", json!({ "effort": v })))
            }
            Self::MinimaxToggle => {
                let t = if level == Effort::Low {
                    "disabled"
                } else {
                    "adaptive"
                };
                Some(("thinking", json!({ "type": t })))
            }
            Self::None => None,
        }
    }

    /// True when some level sends a parameter.
    pub fn is_mapped(&self) -> bool {
        !matches!(self, Self::None)
    }

    /// The TOML name of the map (`anthropic-effort`, ..., `none`).
    pub fn name(&self) -> &'static str {
        match self {
            Self::AnthropicEffort => "anthropic-effort",
            Self::OpenaiReasoning => "openai-reasoning",
            Self::OllamaThink => "ollama-think",
            Self::KimiK3 => "kimi-k3",
            Self::MinimaxToggle => "minimax-toggle",
            Self::BedrockAnthropic => "bedrock-anthropic",
            Self::OpenaiResponses => "openai-responses",
            Self::None => "none",
        }
    }

    /// The wire this map is written for: Anthropic Messages, Chat
    /// Completions (`Openai`), or Ollama `/api/chat`; `None` for `None`.
    pub fn wire(&self) -> Option<ProviderKind> {
        match self {
            Self::AnthropicEffort => Some(ProviderKind::Anthropic),
            Self::OpenaiReasoning | Self::KimiK3 | Self::MinimaxToggle | Self::OpenaiResponses => {
                Some(ProviderKind::Openai)
            }
            Self::OllamaThink => Some(ProviderKind::Ollama),
            Self::BedrockAnthropic => Some(ProviderKind::Bedrock),
            Self::None => None,
        }
    }

    /// The word a models table shows: `effort` when mapped, `–` when not.
    pub fn column(&self) -> &'static str {
        if self.is_mapped() { "effort" } else { "–" }
    }
}

/// The effort map for a model id the catalog does not list: Kimi K3
/// (`kimi-k3*`) and MiniMax M3 (`MiniMax-M3*`, any case) by prefix, `None`
/// for everything else, MiniMax M2.x included. Never a guess.
pub fn effort_for_unknown(id: &str) -> EffortMap {
    let lower = id.to_ascii_lowercase();
    if lower.starts_with("kimi-k3") {
        EffortMap::KimiK3
    } else if lower.starts_with("minimax-m3") {
        EffortMap::MinimaxToggle
    } else {
        EffortMap::None
    }
}

/// The effort map for a local Ollama model: `OllamaThink` for the known
/// thinking families by name prefix, `None` otherwise.
pub fn ollama_effort(id: &str) -> EffortMap {
    if is_ollama_thinking(id) {
        EffortMap::OllamaThink
    } else {
        EffortMap::None
    }
}

/// Whether an Ollama model name starts with a known thinking family.
pub fn is_ollama_thinking(id: &str) -> bool {
    OLLAMA_THINKING_FAMILIES.iter().any(|f| id.starts_with(f))
}

/// Which OpenAI endpoint serves a model: Chat Completions (the default,
/// and the only one an OpenAI-compatible vendor gets) or the Responses API.
/// The TOML form is `wire = "chat"` or `wire = "responses"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OpenaiWire {
    #[default]
    Chat,
    Responses,
}

impl OpenaiWire {
    pub fn is_chat(&self) -> bool {
        matches!(self, Self::Chat)
    }
}

/// One catalog entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "ModelInfoFile")]
pub struct ModelInfo {
    pub id: String,
    /// The wire protocol the model is served over (the TOML `api` key).
    pub api: ProviderKind,
    /// Who sells the model, as the catalog names it (`anthropic`,
    /// `deepseek`, `groq`): the picker's group and [`vendor`] key.
    pub provider: String,
    /// The endpoint of an OpenAI-compatible provider other than OpenAI
    /// (https; the key goes to this host only, see [`crate::pin`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// The environment variable holding the provider's key; `None` for a
    /// local model. The key itself is never stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_env: Option<String>,
    /// Where the credential comes from when it is not one key variable:
    /// `aws` (the AWS credential chain) for Bedrock. `None` otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<String>,
    /// The provider's own name for the model (`Claude Sonnet 5`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<String>,
    pub context_window: u32,
    /// Maximum output tokens; 0 when unknown (a config override, or a
    /// provider page that does not state it).
    pub max_output: u32,
    pub input_per_mtok: f64,
    pub output_per_mtok: f64,
    pub cache_read_per_mtok: f64,
    pub cache_write_per_mtok: f64,
    /// Public page the numbers were taken from; `config` for overrides.
    pub source_url: String,
    /// Date the page was read, YYYY-MM-DD; empty for a window-only
    /// override, the day it was written for a price override.
    pub source_date: String,
    #[serde(default)]
    pub note: Option<String>,
    /// A reasoning model: OpenAI-style requests send `max_completion_tokens`
    /// and no `temperature`.
    #[serde(default)]
    pub reasoning: bool,
    /// Whether OpenAI-style requests ask for a final usage chunk
    /// (`stream_options`); false for a provider that rejects the field.
    #[serde(default = "default_true")]
    pub stream_usage: bool,
    /// Whether OpenAI-style requests send `max_completion_tokens` instead of
    /// the deprecated `max_tokens` (reasoning models always do).
    #[serde(default)]
    pub max_completion_tokens: bool,
    /// How this model maps the four effort levels; `none` when absent.
    #[serde(default)]
    pub effort: EffortMap,
    /// A Bedrock row's model family (`claude`, `gpt`, `nova`): the request
    /// shape. `None` off Bedrock; an override takes it from the id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<BedrockFamily>,
    /// `pending` while the family's tool-call smoke has not passed against
    /// a real account ([`SMOKE_PENDING`]); `None` once it has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub smoke: Option<String>,
    /// The model takes images as input (the vendor's page says so);
    /// false when unknown.
    #[serde(default)]
    pub vision: bool,
    /// The OpenAI endpoint the model is served over: `responses` only on an
    /// OpenAI row at the default endpoint (checked at load).
    #[serde(default, skip_serializing_if = "OpenaiWire::is_chat")]
    pub wire: OpenaiWire,
    /// The word `openai-responses` sends for the `max` level when the
    /// vendor documents one above `xhigh`; `None` sends `xhigh`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort_max: Option<String>,
}

/// A catalog entry as written. `api` may be left out when `provider` is
/// itself a wire family (`anthropic`, `openai`, `google`, `ollama`), the
/// shape older catalogs and session files use.
#[derive(Deserialize)]
struct ModelInfoFile {
    id: String,
    #[serde(default)]
    api: Option<ProviderKind>,
    provider: String,
    #[serde(default)]
    base_url: Option<String>,
    #[serde(default)]
    key_env: Option<String>,
    #[serde(default)]
    auth: Option<String>,
    #[serde(default)]
    display: Option<String>,
    context_window: u32,
    max_output: u32,
    input_per_mtok: f64,
    output_per_mtok: f64,
    cache_read_per_mtok: f64,
    cache_write_per_mtok: f64,
    source_url: String,
    source_date: String,
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    reasoning: bool,
    #[serde(default = "default_true")]
    stream_usage: bool,
    #[serde(default)]
    max_completion_tokens: bool,
    #[serde(default)]
    effort: EffortMap,
    #[serde(default)]
    family: Option<BedrockFamily>,
    #[serde(default)]
    smoke: Option<String>,
    #[serde(default)]
    vision: bool,
    #[serde(default)]
    wire: OpenaiWire,
    #[serde(default)]
    effort_max: Option<String>,
}

fn default_true() -> bool {
    true
}

impl TryFrom<ModelInfoFile> for ModelInfo {
    type Error = String;

    fn try_from(f: ModelInfoFile) -> Result<Self, String> {
        let api = match f.api {
            Some(a) => a,
            None => ProviderKind::from_name(&f.provider).ok_or_else(|| {
                format!(
                    "model `{}`: provider `{}` needs an `api` (anthropic, openai, google, ollama or bedrock)",
                    f.id, f.provider
                )
            })?,
        };
        match (api, f.auth.as_deref()) {
            (ProviderKind::Bedrock, Some(AUTH_AWS)) if f.key_env.is_none() => {}
            (ProviderKind::Bedrock, _) => {
                return Err(format!(
                    "model `{}`: api = \"bedrock\" needs auth = \"aws\" and no key_env",
                    f.id
                ));
            }
            (_, None) => {}
            (_, Some(a)) => {
                return Err(format!(
                    "model `{}`: auth = \"{a}\" is only for api = \"bedrock\"",
                    f.id
                ));
            }
        }
        if let Some(fam) = f.family {
            if api != ProviderKind::Bedrock {
                return Err(format!(
                    "model `{}`: family is only for api = \"bedrock\"",
                    f.id
                ));
            }
            if BedrockFamily::of_id(&f.id) != Some(fam) {
                return Err(format!(
                    "model `{}`: family = \"{}\" does not match the id",
                    f.id,
                    fam.name()
                ));
            }
        }
        if let Some(sm) = f.smoke.as_deref()
            && sm != SMOKE_PENDING
        {
            return Err(format!(
                "model `{}`: smoke = \"{sm}\" (only \"{SMOKE_PENDING}\" is known)",
                f.id
            ));
        }
        if f.wire == OpenaiWire::Responses
            && (api != ProviderKind::Openai || f.provider != "openai" || f.base_url.is_some())
        {
            return Err(format!(
                "model `{}`: wire = \"responses\" is only for api = \"openai\", provider = \"openai\" at the default endpoint (no base_url)",
                f.id
            ));
        }
        if f.effort == EffortMap::OpenaiResponses && f.wire != OpenaiWire::Responses {
            return Err(format!(
                "model `{}`: effort = \"openai-responses\" needs wire = \"responses\"",
                f.id
            ));
        }
        if let Some(w) = f.effort_max.as_deref()
            && (f.effort != EffortMap::OpenaiResponses
                || w.is_empty()
                || w.len() > 16
                || !w.bytes().all(|b| b.is_ascii_lowercase()))
        {
            return Err(format!(
                "model `{}`: effort_max = \"{w}\" needs effort = \"openai-responses\" and one lowercase word",
                f.id
            ));
        }
        Ok(Self {
            id: f.id,
            api,
            provider: f.provider,
            base_url: f.base_url,
            key_env: f.key_env,
            auth: f.auth,
            display: f.display,
            context_window: f.context_window,
            max_output: f.max_output,
            input_per_mtok: f.input_per_mtok,
            output_per_mtok: f.output_per_mtok,
            cache_read_per_mtok: f.cache_read_per_mtok,
            cache_write_per_mtok: f.cache_write_per_mtok,
            source_url: f.source_url,
            source_date: f.source_date,
            note: f.note,
            reasoning: f.reasoning,
            stream_usage: f.stream_usage,
            max_completion_tokens: f.max_completion_tokens,
            effort: f.effort,
            family: f.family,
            smoke: f.smoke,
            vision: f.vision,
            wire: f.wire,
            effort_max: f.effort_max,
        })
    }
}

impl ModelInfo {
    /// Entry for a model the catalog does not know, with the window supplied
    /// by config. Prices are zero because nothing public backs them.
    pub fn from_override(id: &str, context_window: u32) -> Self {
        let api = ProviderKind::infer(id);
        Self {
            id: id.to_string(),
            api,
            provider: api.name().to_string(),
            base_url: None,
            key_env: None,
            auth: (api == ProviderKind::Bedrock).then(|| AUTH_AWS.to_string()),
            display: None,
            context_window,
            max_output: 0,
            input_per_mtok: 0.0,
            output_per_mtok: 0.0,
            cache_read_per_mtok: 0.0,
            cache_write_per_mtok: 0.0,
            source_url: "config".to_string(),
            source_date: String::new(),
            note: Some("context window set in config".to_string()),
            reasoning: false,
            stream_usage: true,
            max_completion_tokens: false,
            effort: match effort_for_unknown(id) {
                EffortMap::None => ollama_effort(id),
                m => m,
            },
            family: BedrockFamily::of_id(id).filter(|_| api == ProviderKind::Bedrock),
            smoke: None,
            vision: false,
            wire: OpenaiWire::Chat,
            effort_max: None,
        }
    }

    /// The Bedrock family that shapes this model's requests, read from the
    /// id (a catalog row's `family` must match it, see the parse); `None`
    /// off Bedrock.
    pub fn bedrock_family(&self) -> Option<BedrockFamily> {
        if self.api != ProviderKind::Bedrock {
            return None;
        }
        BedrockFamily::of_id(&self.id)
    }

    /// True while the family's tool-call smoke is pending: lists add
    /// [`TOOL_USE_UNTESTED`]; the model stays pickable.
    pub fn tool_use_untested(&self) -> bool {
        self.smoke.as_deref() == Some(SMOKE_PENDING)
    }

    /// [`NOT_IN_THIS_BUILD`] when no provider in this build runs the model.
    pub fn build_note(&self) -> Option<&'static str> {
        (!self.api.runs_in_this_build()).then_some(NOT_IN_THIS_BUILD)
    }

    /// True when this entry was resolved from a local Ollama server
    /// ([`crate::ollama::local_model`]) rather than read from the catalog.
    pub fn is_local(&self) -> bool {
        self.api == ProviderKind::Ollama && self.source_url == crate::ollama::LOCAL_SOURCE
    }

    /// True when this entry came from config rather than a public page:
    /// a model the catalog does not list, run with a configured window and
    /// no prices. A price override ([`ModelInfo::is_price_override`]) is
    /// still priced.
    pub fn is_override(&self) -> bool {
        self.source_url == CONFIG_SOURCE && self.source_date.is_empty()
    }

    /// True when the user config's `[models."<id>"]` set this entry's
    /// prices (`/model cost update`).
    pub fn is_price_override(&self) -> bool {
        self.source_url == CONFIG_SOURCE && !self.source_date.is_empty()
    }

    /// The name the pickers show: the provider's own (`display`), else
    /// the id.
    pub fn display_name(&self) -> &str {
        self.display.as_deref().unwrap_or(&self.id)
    }

    /// The key variable this model needs when it is not set (or empty) in
    /// `env`; `None` when it is set or the model takes no key.
    pub fn missing_key(&self, env: &dyn Fn(&str) -> Option<String>) -> Option<&str> {
        let var = self.key_env.as_deref()?;
        let set = env(var).is_some_and(|v| !v.trim().is_empty());
        (!set).then_some(var)
    }

    /// The endpoint of an OpenAI-compatible provider other than OpenAI:
    /// the model is served over the OpenAI transport at this base URL with
    /// its own key variable.
    pub fn compatible_endpoint(&self) -> Option<&str> {
        (self.api == ProviderKind::Openai && self.provider != "openai")
            .then_some(self.base_url.as_deref())
            .flatten()
    }

    /// The price as every picker and table shows it, with its unit:
    /// `$3.00 in / $15.00 out per 1M tokens`; `local · $0` for a local
    /// model.
    pub fn price_text(&self) -> String {
        if self.api == ProviderKind::Ollama {
            return "local · $0".to_string();
        }
        format!(
            "${:.2} in / ${:.2} out {PER_UNIT}",
            self.input_per_mtok, self.output_per_mtok
        )
    }

    /// The effort parameter a request for this model carries at `level`:
    /// the exact top-level key and value, or `None` when nothing is sent.
    /// The single source of truth: the request builders call only this, and
    /// a footer or `/effort` list that asks it agrees with the wire. On top
    /// of [`EffortMap::param`] it requires `reasoning = true` for
    /// `openai-reasoning` and a known thinking family
    /// ([`OLLAMA_THINKING_FAMILIES`]) for `ollama-think`. A map written for
    /// another wire is dropped when a provider takes the model
    /// ([`ModelInfo::on_wire`]), so a provider's own `model()` answers for
    /// that provider.
    pub fn effort_param(&self, level: Effort) -> Option<(&'static str, serde_json::Value)> {
        let sends = match self.effort {
            EffortMap::OpenaiReasoning => self.reasoning,
            EffortMap::OllamaThink => is_ollama_thinking(&self.id),
            EffortMap::OpenaiResponses => self.wire == OpenaiWire::Responses,
            EffortMap::AnthropicEffort
            | EffortMap::KimiK3
            | EffortMap::MinimaxToggle
            | EffortMap::BedrockAnthropic => true,
            EffortMap::None => false,
        };
        if sends {
            if self.effort == EffortMap::OpenaiResponses
                && level == Effort::Max
                && let Some(w) = self.effort_max.as_deref()
            {
                return Some(("reasoning", serde_json::json!({ "effort": w })));
            }
            self.effort.param(level)
        } else {
            None
        }
    }

    /// True when some level sends an effort parameter
    /// ([`ModelInfo::effort_param`]); `false` means `effort n/a`.
    pub fn sends_effort(&self) -> bool {
        Effort::ALL.iter().any(|l| self.effort_param(*l).is_some())
    }

    /// This model as served over `wire`: an effort map written for another
    /// wire becomes `None`, so nothing of it is ever sent there, and off the
    /// OpenAI transport the OpenAI endpoint choice is back to `chat`.
    pub fn on_wire(mut self, wire: ProviderKind) -> Self {
        if self.effort.wire() != Some(wire) {
            self.effort = EffortMap::None;
            self.effort_max = None;
        }
        if wire != ProviderKind::Openai {
            self.wire = OpenaiWire::Chat;
        }
        self
    }

    /// True when the model is served over the OpenAI Responses API.
    pub fn uses_responses(&self) -> bool {
        self.api == ProviderKind::Openai && self.wire == OpenaiWire::Responses
    }

    /// The smallest reply allowance the provider sends whatever is asked:
    /// a Responses model's raised cap ([`crate::responses::MIN_OUTPUT_TOKENS`],
    /// never past the model's own limit); 0 for the others.
    pub fn min_output(&self) -> u32 {
        if !self.uses_responses() {
            0
        } else if self.max_output == 0 {
            crate::responses::MIN_OUTPUT_TOKENS
        } else {
            crate::responses::MIN_OUTPUT_TOKENS.min(self.max_output)
        }
    }

    /// Output cap to request: `wanted`, bounded by the model limit if known.
    pub fn clamp_output(&self, wanted: u32) -> u32 {
        if self.max_output == 0 {
            wanted
        } else {
            wanted.min(self.max_output)
        }
    }
}

/// A price an override may set: finite, above zero for input and output,
/// zero or more for the cache prices.
fn price_ok(v: f64, positive: bool) -> bool {
    v.is_finite() && (v > 0.0 || (!positive && v == 0.0))
}

/// The fields of an override that [`Catalog::with_user_models`] ignores,
/// one line each: `price input_per_mtok 0 ignored (must be > 0)`.
pub fn override_problems(o: &govrun_core::ModelOverride) -> Vec<String> {
    [
        ("input_per_mtok", o.input_per_mtok, true),
        ("output_per_mtok", o.output_per_mtok, true),
        ("cache_read_per_mtok", o.cache_read_per_mtok, false),
        ("cache_write_per_mtok", o.cache_write_per_mtok, false),
    ]
    .into_iter()
    .filter_map(|(name, v, positive)| {
        let v = v?;
        (!price_ok(v, positive)).then(|| {
            format!(
                "price {name} {v} ignored (must be {})",
                if positive { "> 0" } else { ">= 0" }
            )
        })
    })
    .collect()
}

/// [`Catalog::with_user_models`] for one entry.
fn apply_override(m: &mut ModelInfo, o: &govrun_core::ModelOverride) {
    let was = format!(
        "{} from {} ({})",
        m.price_text(),
        m.source_url,
        m.source_date
    );
    let mut priced = false;
    let mut set = |slot: &mut f64, v: Option<f64>, positive: bool| {
        if let Some(v) = v.filter(|v| price_ok(*v, positive)) {
            *slot = v;
            priced = true;
        }
    };
    set(&mut m.input_per_mtok, o.input_per_mtok, true);
    set(&mut m.output_per_mtok, o.output_per_mtok, true);
    set(&mut m.cache_read_per_mtok, o.cache_read_per_mtok, false);
    set(&mut m.cache_write_per_mtok, o.cache_write_per_mtok, false);
    if priced {
        m.source_url = CONFIG_SOURCE.to_string();
        m.source_date = o
            .source_date
            .clone()
            .filter(|d| !d.trim().is_empty())
            .unwrap_or_else(|| "undated".to_string());
        m.note = Some(format!("price set in your config; the catalog had {was}"));
    }
    if let Some(url) = o.base_url.as_ref().filter(|u| !u.trim().is_empty())
        && m.compatible_endpoint().is_some()
    {
        m.base_url = Some(url.trim().to_string());
    }
}

/// The wire protocol of a decision model (the `[[decision]]` row's `api`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DecisionApi {
    /// TypeSafe's `POST /v1/systemone` (Jev).
    Systemone,
    /// OpenAI's `POST /v1/decisions`.
    Decisions,
}

/// A decision model from the catalog's `[[decision]]` table: a model that
/// answers typed questions (a choice, a score, a yes or no) about a state
/// and never writes text. It sits beside the LLM; it never replaces it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionInfo {
    pub id: String,
    /// Who sells the model (`typesafe`, `openai`).
    pub provider: String,
    pub api: DecisionApi,
    /// The endpoint root (https; the key goes to this host only). Absent
    /// for OpenAI, whose endpoint is [`crate::openai::DEFAULT_BASE_URL`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// The environment variable holding the key. The key is never stored.
    pub key_env: String,
    /// Tokens one request may carry; 0 when the page does not say.
    #[serde(default)]
    pub context_window: u32,
    pub input_per_mtok: f64,
    pub output_per_mtok: f64,
    pub source_url: String,
    pub source_date: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl DecisionInfo {
    /// The endpoint root the bundled row names: its `base_url`, or the
    /// OpenAI API's for an OpenAI row without one.
    pub fn catalog_base(&self) -> &str {
        match (&self.base_url, self.api) {
            (Some(u), _) => u,
            (None, DecisionApi::Decisions) => crate::openai::DEFAULT_BASE_URL,
            (None, DecisionApi::Systemone) => "",
        }
    }

    /// The cost of one call in USD: the row's prices times the tokens.
    pub fn cost_usd(&self, input_tokens: u64, output_tokens: u64) -> f64 {
        (input_tokens as f64 * self.input_per_mtok + output_tokens as f64 * self.output_per_mtok)
            / 1_000_000.0
    }

    /// `$0.042 in / free out per 1M tokens`: cents always shown, a third
    /// decimal only when the price has one.
    pub fn price_text(&self) -> String {
        let usd = |v: f64| {
            let t = format!("{v:.3}");
            match t.strip_suffix('0') {
                Some(two) => format!("${two}"),
                None => format!("${t}"),
            }
        };
        let out = if self.output_per_mtok == 0.0 {
            "free out".to_string()
        } else {
            format!("{} out", usd(self.output_per_mtok))
        };
        format!("{} in / {out} {PER_UNIT}", usd(self.input_per_mtok))
    }
}

#[derive(Deserialize)]
struct CatalogFile {
    model: Vec<ModelInfo>,
    #[serde(default)]
    decision: Vec<DecisionInfo>,
}

/// The model table, keyed by model id.
#[derive(Debug, Clone)]
pub struct Catalog {
    models: BTreeMap<String, ModelInfo>,
    /// The decision models (`[[decision]]`), keyed by id.
    decisions: BTreeMap<String, DecisionInfo>,
}

impl Catalog {
    /// The catalog bundled with this build, parsed at first use.
    pub fn bundled() -> Self {
        static BUNDLED: std::sync::OnceLock<Catalog> = std::sync::OnceLock::new();
        BUNDLED
            .get_or_init(|| Self::parse(CATALOG_TOML).expect("bundled catalog.toml is valid"))
            .clone()
    }

    /// The bundled catalog with the user config's `[models."<id>"]`
    /// overrides applied ([`Catalog::with_user_models`]). A config that
    /// does not load adds nothing. Never reads a repository's policy.
    pub fn for_user() -> Self {
        let models = govrun_core::Config::load()
            .map(|c| c.models)
            .unwrap_or_default();
        Self::for_user_in(govrun_core::paths::config_dir().as_deref(), &models)
    }

    /// [`Catalog::for_user`] for the config folder `config_dir` and the
    /// user config's `[models]` entries: the bundled catalog, then the
    /// user's price file (`govrun prices check`, `/prices`) in that folder,
    /// then the entries. A price file that does not read adds nothing.
    pub fn for_user_in(
        config_dir: Option<&std::path::Path>,
        models: &BTreeMap<String, govrun_core::ModelOverride>,
    ) -> Self {
        let bundled = Self::bundled();
        let prices =
            config_dir.and_then(|d| crate::prices::load_override(d, &bundled).ok().flatten());
        match prices {
            Some(f) => bundled.with_price_file(&f),
            None => bundled,
        }
        .with_user_models(models)
    }

    /// Applies the user's price file ([`crate::prices::PriceFile`], read
    /// and checked by [`crate::prices::read_override`]): the four prices
    /// of each model it names, with their source. Nothing else changes.
    pub fn with_price_file(mut self, f: &crate::prices::PriceFile) -> Self {
        for (id, row) in &f.models {
            if let Some(m) = self.models.get_mut(id) {
                let was = format!(
                    "{} from {} ({})",
                    m.price_text(),
                    m.source_url,
                    m.source_date
                );
                m.input_per_mtok = row.input_per_mtok;
                m.output_per_mtok = row.output_per_mtok;
                m.cache_read_per_mtok = row.cache_read_per_mtok;
                m.cache_write_per_mtok = row.cache_write_per_mtok;
                m.source_url = row.source_url.clone();
                m.source_date = row.source_date.clone();
                m.note = Some(format!(
                    "price from the published price file, read {}; the catalog had {was}",
                    row.retrieved
                ));
            }
        }
        self
    }

    /// Applies the user config's overrides to the models the catalog
    /// lists (an unknown id is skipped: `/model cost update` refuses one).
    /// A price that is not finite, negative, or zero for input or output
    /// is ignored; a set price makes the entry's source `config` with the
    /// day it was set. A `base_url` replaces an OpenAI-compatible
    /// provider's endpoint; it is pinned when the provider is built
    /// ([`crate::pin::check_catalog_host`]).
    pub fn with_user_models(
        mut self,
        overrides: &BTreeMap<String, govrun_core::ModelOverride>,
    ) -> Self {
        for (id, o) in overrides {
            if let Some(m) = self.models.get_mut(id) {
                apply_override(m, o);
            }
            // A decision row takes an endpoint (a loopback fake, a local
            // proxy) the same way; it is pinned when the client is built.
            if let Some(d) = self.decisions.get_mut(id)
                && let Some(url) = o.base_url.as_ref().filter(|u| !u.trim().is_empty())
            {
                d.base_url = Some(url.trim().to_string());
            }
        }
        self
    }

    /// Parse a catalog document. Duplicate ids are an error.
    pub fn parse(text: &str) -> Result<Self, String> {
        let file: CatalogFile = toml::from_str(text).map_err(|e| e.to_string())?;
        let mut models = BTreeMap::new();
        for m in file.model {
            let id = m.id.clone();
            for (name, v) in [
                ("input_per_mtok", m.input_per_mtok),
                ("output_per_mtok", m.output_per_mtok),
                ("cache_read_per_mtok", m.cache_read_per_mtok),
                ("cache_write_per_mtok", m.cache_write_per_mtok),
            ] {
                if !v.is_finite() || v < 0.0 {
                    return Err(format!(
                        "model `{id}`: {name} must be a finite, non-negative price, got {v}"
                    ));
                }
            }
            if m.effort == EffortMap::OpenaiReasoning && !m.reasoning {
                return Err(format!(
                    "model `{id}`: effort = \"openai-reasoning\" needs reasoning = true"
                ));
            }
            if models.insert(id.clone(), m).is_some() {
                return Err(format!("duplicate model id `{id}`"));
            }
        }
        let mut decisions = BTreeMap::new();
        for d in file.decision {
            let id = d.id.clone();
            for (name, v) in [
                ("input_per_mtok", d.input_per_mtok),
                ("output_per_mtok", d.output_per_mtok),
            ] {
                if !v.is_finite() || v < 0.0 {
                    return Err(format!(
                        "decision `{id}`: {name} must be a finite, non-negative price, got {v}"
                    ));
                }
            }
            if d.key_env.trim().is_empty() {
                return Err(format!("decision `{id}`: key_env is required"));
            }
            // An id may also name an LLM (`gpt-6-luna` writes text over
            // Chat Completions and answers questions over Decisions): the
            // two tables are apart.
            if decisions.insert(id.clone(), d).is_some() {
                return Err(format!("duplicate decision id `{id}`"));
            }
        }
        Ok(Self { models, decisions })
    }

    /// The decision model `id` (`[[decision]]`), if the catalog lists it.
    pub fn decision(&self, id: &str) -> Option<&DecisionInfo> {
        self.decisions.get(id)
    }

    /// Every decision model, by id.
    pub fn decisions(&self) -> impl Iterator<Item = &DecisionInfo> {
        self.decisions.values()
    }

    pub fn get(&self, id: &str) -> Option<&ModelInfo> {
        self.models.get(id)
    }

    /// Like `get`, but a missing model is `UnknownModel`.
    pub fn resolve(&self, id: &str) -> Result<&ModelInfo, ProviderError> {
        self.get(id)
            .ok_or_else(|| ProviderError::UnknownModel(id.to_string()))
    }

    /// Apply a config override: a known model gets the configured window, an
    /// unknown one is added with it. This is the only way to run a model the
    /// catalog does not list.
    pub fn with_override(mut self, id: &str, context_window: u32) -> Self {
        match self.models.get_mut(id) {
            Some(m) => m.context_window = context_window,
            None => {
                self.models
                    .insert(id.to_string(), ModelInfo::from_override(id, context_window));
            }
        }
        self
    }

    /// Like [`Catalog::resolve`], but a model that routes to Ollama
    /// (`<name>:<tag>`) and is not listed is resolved from the server at
    /// `cfg` ([`crate::ollama::resolve_local`], cached for the process):
    /// window from `/api/show`, zero prices, source `ollama`. Other unknown
    /// ids stay `UnknownModel`. Blocks for at most the `/api/show` limit;
    /// safe inside a Tokio runtime.
    pub fn resolve_or_local(
        &self,
        id: &str,
        cfg: &crate::ollama::OllamaConfig,
    ) -> Result<ModelInfo, ProviderError> {
        if let Some(m) = self.get(id) {
            return Ok(m.clone());
        }
        if ProviderKind::route(id) == Some(ProviderKind::Ollama) {
            return crate::ollama::resolve_local_blocking(cfg, id);
        }
        Err(ProviderError::UnknownModel(id.to_string()))
    }

    /// Add models found elsewhere (the installed Ollama models); an id the
    /// catalog already lists keeps its catalog entry.
    pub fn with_installed(mut self, models: impl IntoIterator<Item = ModelInfo>) -> Self {
        for m in models {
            self.models.entry(m.id.clone()).or_insert(m);
        }
        self
    }

    /// The catalog plus the models installed on the Ollama server at `cfg`
    /// that it does not list, each with the window the server reports and
    /// source `ollama (local)`. The whole server part runs within
    /// [`crate::ollama::LIST_PROBE`]; a server that does not answer in time
    /// adds nothing, and a slow one may add only some models.
    pub fn with_local_ollama(self, cfg: &crate::ollama::OllamaConfig) -> Self {
        self.with_installed(crate::ollama::installed_blocking(
            cfg,
            crate::ollama::LIST_PROBE,
        ))
    }

    pub fn iter(&self) -> impl Iterator<Item = &ModelInfo> {
        self.models.values()
    }

    pub fn len(&self) -> usize {
        self.models.len()
    }

    pub fn is_empty(&self) -> bool {
        self.models.is_empty()
    }
}

/// Cost of one call in micro-dollars (1 USD = 1,000,000).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Cost {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl Cost {
    pub fn total(&self) -> u64 {
        self.input
            .saturating_add(self.output)
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_write)
    }
}

impl std::ops::AddAssign for Cost {
    fn add_assign(&mut self, o: Self) {
        self.input = self.input.saturating_add(o.input);
        self.output = self.output.saturating_add(o.output);
        self.cache_read = self.cache_read.saturating_add(o.cache_read);
        self.cache_write = self.cache_write.saturating_add(o.cache_write);
    }
}

/// tokens * (USD per million tokens) is exactly micro-dollars.
fn micros(tokens: u32, per_mtok: f64) -> u64 {
    (f64::from(tokens) * per_mtok).round() as u64
}

impl Usage {
    /// Price this usage with the model's four rates. `input` is the uncached
    /// input, as the providers report it; cache reads and writes are separate.
    pub fn cost(&self, m: &ModelInfo) -> Cost {
        Cost {
            input: micros(self.input, m.input_per_mtok),
            output: micros(self.output, m.output_per_mtok),
            cache_read: micros(self.cache_read, m.cache_read_per_mtok),
            cache_write: micros(self.cache_write, m.cache_write_per_mtok),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    /// The traceability test, over the bundled TOML: unique ids, an https
    /// source page and a date for every entry, positive prices, a key
    /// variable for every provider that is not local, an https `base_url`
    /// for every OpenAI-compatible provider other than OpenAI, and every
    /// provider in the vendor table.
    /// Every model row says whether the model takes images, so none is
    /// left to the default by accident; Claude rows all do.
    #[test]
    fn a_responses_model_has_a_minimum_reply_allowance() {
        let c = Catalog::bundled();
        let r = c.iter().find(|m| m.uses_responses()).unwrap();
        let limit = if r.max_output == 0 {
            u32::MAX
        } else {
            r.max_output
        };
        assert_eq!(
            r.min_output(),
            crate::responses::MIN_OUTPUT_TOKENS.min(limit)
        );
        // What the provider sends for a tiny cap is that minimum.
        assert_eq!(crate::responses::output_cap(r, 1), r.min_output());
        assert_eq!(c.get("claude-sonnet-5").unwrap().min_output(), 0);
    }

    #[test]
    fn every_model_row_says_whether_it_takes_images() {
        for row in CATALOG_TOML.split("\n[[model]]\n").skip(1) {
            let row = row.split("\n[[").next().unwrap_or(row);
            assert!(
                row.lines()
                    .any(|l| l == "vision = true" || l == "vision = false"),
                "{}",
                row.lines().next().unwrap_or("")
            );
        }
        let c = Catalog::bundled();
        assert!(c.get("claude-sonnet-5-5").is_some_and(|m| m.vision));
        assert!(c.get("openai.gpt-oss-120b-1:0").is_some_and(|m| !m.vision));
    }

    #[test]
    fn bundled_catalog_parses_and_is_traceable() {
        let c = Catalog::bundled();
        assert!(c.len() >= 90, "{} entries", c.len());
        let mut ids = HashSet::new();
        for m in c.iter() {
            assert!(ids.insert(m.id.clone()), "duplicate {}", m.id);
            assert!(m.context_window > 0, "{}", m.id);
            if matches!(
                m.provider.as_str(),
                "anthropic" | "openai" | "google" | "bedrock"
            ) {
                assert!(m.max_output > 0, "{}", m.id);
            }
            assert!(m.source_url.starts_with("https://"), "{}", m.id);
            let d = m.source_date.as_bytes();
            assert!(
                d.len() == 10
                    && d[4] == b'-'
                    && d[7] == b'-'
                    && m.source_date
                        .replace('-', "")
                        .bytes()
                        .all(|b| b.is_ascii_digit()),
                "{} date {}",
                m.id,
                m.source_date
            );
            assert!(
                m.input_per_mtok > 0.0 && m.output_per_mtok > 0.0,
                "{}",
                m.id
            );
            assert!(
                m.cache_read_per_mtok >= 0.0 && m.cache_write_per_mtok >= 0.0,
                "{}",
                m.id
            );
            assert_ne!(m.api, ProviderKind::Ollama, "ollama reports at runtime");
            let v = vendor(&m.provider).unwrap_or_else(|| panic!("{}: {}", m.id, m.provider));
            // Bedrock signs with the AWS chain: no key variable anywhere,
            // `auth = "aws"` instead; every other family keeps its key rule.
            if m.api == ProviderKind::Bedrock {
                assert_eq!(m.provider, "bedrock", "{}", m.id);
                assert_eq!(m.auth.as_deref(), Some(AUTH_AWS), "{}", m.id);
                assert!(m.key_env.is_none() && v.key_env.is_none(), "{}", m.id);
                assert!(is_bedrock_id(&m.id), "{}", m.id);
                assert!(
                    m.source_url
                        .starts_with("https://aws.amazon.com/bedrock/pricing")
                        || m.source_url.starts_with(
                            "https://docs.aws.amazon.com/bedrock/latest/userguide/model-card-"
                        ),
                    "{}",
                    m.id
                );
                assert!(m.base_url.is_none(), "{}", m.id);
                assert!(
                    m.display.as_deref().is_some_and(|d| !d.is_empty()),
                    "{}",
                    m.id
                );
                continue;
            }
            assert!(m.auth.is_none(), "{}", m.id);
            let key = m
                .key_env
                .as_deref()
                .unwrap_or_else(|| panic!("{} key_env", m.id));
            assert!(
                !key.is_empty()
                    && key
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'),
                "{} key_env {key}",
                m.id
            );
            assert_eq!(Some(key), v.key_env, "{}", m.id);
            assert!(
                m.display.as_deref().is_some_and(|d| !d.is_empty()),
                "{}",
                m.id
            );
            if m.api == ProviderKind::Openai && m.provider != "openai" {
                let base = m
                    .base_url
                    .as_deref()
                    .unwrap_or_else(|| panic!("{} base_url", m.id));
                assert!(base.starts_with("https://"), "{} {base}", m.id);
                assert!(crate::pin::url_host(base).is_some(), "{} {base}", m.id);
                assert_eq!(m.compatible_endpoint(), Some(base));
            } else {
                assert!(m.base_url.is_none(), "{}", m.id);
                assert_eq!(m.compatible_endpoint(), None);
            }
        }
    }

    #[test]
    fn bedrock_ids_route_to_bedrock_before_the_ollama_colon_rule() {
        for id in [
            "us.anthropic.claude-haiku-4-5-20251001-v1:0",
            "global.anthropic.claude-haiku-5-5",
            "eu.anthropic.claude-sonnet-5-5",
            "apac.anthropic.claude-opus-5-5",
            "anthropic.claude-haiku-4-5-20251001-v1:0",
        ] {
            assert!(is_bedrock_id(id), "{id}");
            assert_eq!(ProviderKind::route(id), Some(ProviderKind::Bedrock), "{id}");
            assert_eq!(ProviderKind::infer(id), ProviderKind::Bedrock, "{id}");
            let none = |_: &str| None;
            assert_eq!(select(id, None, &none).map(|p| p.id), Some("bedrock"));
        }
        for id in [
            "claude-haiku-5-5",
            "qwen3:8b",
            "anthropic",
            "us.meta.llama3-70b",
            "notanthropic.claude-x",
            "verylonggeo.anthropic.claude-x",
        ] {
            assert!(!is_bedrock_id(id), "{id}");
        }
        assert_eq!(
            ProviderKind::from_name("bedrock"),
            Some(ProviderKind::Bedrock)
        );
        assert_eq!(ProviderKind::Bedrock.name(), "bedrock");
        assert_eq!(
            ProviderKind::Bedrock.runs_in_this_build(),
            cfg!(feature = "bedrock")
        );
        let p = provider("bedrock").unwrap();
        assert!(!p.needs_key && p.env_key.is_none());
        assert_eq!(p.kind, ProviderKind::Bedrock);
        assert_eq!(vendor("bedrock").unwrap().key_env, None);
    }

    #[test]
    fn bedrock_entries_need_aws_auth_and_no_key_variable() {
        let row = |extra: &str| {
            format!(
                "[[model]]\nid = \"us.anthropic.claude-x\"\nprovider = \"bedrock\"\napi = \"bedrock\"\n{extra}context_window = 1\nmax_output = 1\ninput_per_mtok = 1.0\noutput_per_mtok = 1.0\ncache_read_per_mtok = 0.0\ncache_write_per_mtok = 0.0\nsource_url = \"https://aws.amazon.com/bedrock/pricing/\"\nsource_date = \"2026-10-14\"\n"
            )
        };
        let ok = Catalog::parse(&row("auth = \"aws\"\n")).unwrap();
        let m = ok.get("us.anthropic.claude-x").unwrap();
        assert_eq!(m.auth.as_deref(), Some(AUTH_AWS));
        assert_eq!(m.missing_key(&|_| None), None, "no key variable to miss");
        assert!(
            Catalog::parse(&row(""))
                .unwrap_err()
                .contains("auth = \"aws\"")
        );
        assert!(Catalog::parse(&row("auth = \"aws\"\nkey_env = \"AWS_ACCESS_KEY_ID\"\n")).is_err());
        let anthropic_with_auth = "[[model]]\nid = \"claude-x\"\nprovider = \"anthropic\"\nauth = \"aws\"\ncontext_window = 1\nmax_output = 1\ninput_per_mtok = 1.0\noutput_per_mtok = 1.0\ncache_read_per_mtok = 0.0\ncache_write_per_mtok = 0.0\nsource_url = \"https://x\"\nsource_date = \"2026-10-14\"\n";
        assert!(
            Catalog::parse(anthropic_with_auth)
                .unwrap_err()
                .contains("only for api")
        );
        // An override for a Bedrock id is a Bedrock model, signed by AWS.
        let o = ModelInfo::from_override("eu.anthropic.claude-y", 1000);
        assert_eq!(
            (o.api, o.provider.as_str()),
            (ProviderKind::Bedrock, "bedrock")
        );
        assert_eq!(o.auth.as_deref(), Some(AUTH_AWS));
    }

    #[test]
    fn bedrock_effort_rides_in_output_config_on_the_bedrock_wire_only() {
        let m = EffortMap::BedrockAnthropic;
        assert_eq!(m.name(), "bedrock-anthropic");
        assert_eq!(m.wire(), Some(ProviderKind::Bedrock));
        assert_eq!(
            m.param(Effort::Medium),
            Some(("output_config", serde_json::json!({ "effort": "medium" })))
        );
        let mut info = ModelInfo::from_override("us.anthropic.claude-x", 1000);
        info.effort = EffortMap::BedrockAnthropic;
        assert!(info.clone().on_wire(ProviderKind::Bedrock).sends_effort());
        assert!(!info.clone().on_wire(ProviderKind::Anthropic).sends_effort());
        let mut direct = ModelInfo::from_override("claude-x", 1000);
        direct.effort = EffortMap::AnthropicEffort;
        assert!(!direct.on_wire(ProviderKind::Bedrock).sends_effort());
    }

    #[test]
    fn the_bundled_bedrock_rows_are_the_checked_profiles() {
        let c = Catalog::bundled();
        let rows: Vec<&ModelInfo> = c
            .iter()
            .filter(|m| m.api == ProviderKind::Bedrock)
            .collect();
        let ids: Vec<&str> = rows.iter().map(|m| m.id.as_str()).collect();
        for id in [
            "global.anthropic.claude-fable-5-2",
            "global.anthropic.claude-haiku-4-5-20251001-v1:0",
            "global.anthropic.claude-haiku-5-5",
            "us.anthropic.claude-fable-5-2",
            "us.anthropic.claude-haiku-4-5-20251001-v1:0",
            "us.anthropic.claude-haiku-5-5",
        ] {
            assert!(ids.contains(&id), "{id}");
        }
        // The three families, from the account's inventory.
        let count = |f: BedrockFamily| rows.iter().filter(|m| m.family == Some(f)).count();
        assert_eq!(
            (
                count(BedrockFamily::Claude),
                count(BedrockFamily::Gpt),
                count(BedrockFamily::Nova)
            ),
            (31, 22, 5)
        );
        let h = c
            .get("us.anthropic.claude-haiku-4-5-20251001-v1:0")
            .unwrap();
        assert_eq!((h.input_per_mtok, h.output_per_mtok), (1.1, 5.5));
        let g = c.get("global.anthropic.claude-haiku-5-5").unwrap();
        assert_eq!((g.input_per_mtok, g.output_per_mtok), (0.1, 0.5));
    }

    #[test]
    fn every_bedrock_row_has_a_price_a_source_and_a_family() {
        let c = Catalog::bundled();
        let mut seen = 0;
        for m in c.iter().filter(|m| m.api == ProviderKind::Bedrock) {
            seen += 1;
            let fam = m.family.unwrap_or_else(|| panic!("{}: no family", m.id));
            assert_eq!(BedrockFamily::of_id(&m.id), Some(fam), "{}", m.id);
            assert_eq!(m.bedrock_family(), Some(fam), "{}", m.id);
            assert!(
                m.input_per_mtok > 0.0 && m.output_per_mtok > 0.0,
                "{}",
                m.id
            );
            assert!(
                m.cache_read_per_mtok >= 0.0 && m.cache_write_per_mtok >= 0.0,
                "{}",
                m.id
            );
            assert!(m.source_url.starts_with("https://"), "{}", m.id);
            assert_eq!(m.source_date.len(), 10, "{}", m.id);
            // Windows and output limits come from the vendor's page, per model.
            assert!(m.context_window >= 100_000 && m.max_output > 0, "{}", m.id);
            // A pending family is listed, marked, and its rows say so alike.
            let pending = m.tool_use_untested();
            assert!(
                c.iter()
                    .filter(|o| o.family == Some(fam))
                    .all(|o| o.tool_use_untested() == pending),
                "{}: one smoke state per family",
                m.id
            );
            // GPT rows send no effort the cards do not name.
            if fam != BedrockFamily::Claude {
                assert_eq!(m.effort, EffortMap::None, "{}", m.id);
            }
        }
        assert_eq!(seen, 58);
        // Claude's smoke has passed; GPT and Nova wait for theirs.
        assert!(
            !c.get("us.anthropic.claude-haiku-5-5")
                .unwrap()
                .tool_use_untested()
        );
        assert!(c.get("us.openai.gpt-6-luna").unwrap().tool_use_untested());
        assert!(
            c.get("us.amazon.nova-pro-v1:0")
                .unwrap()
                .tool_use_untested()
        );
        // No row without a published price or limit.
        for gone in [
            "us.openai.gpt-5.4",
            "global.openai.gpt-5.5",
            "us.amazon.nova-premier-v1:0",
        ] {
            assert!(c.get(gone).is_none(), "{gone}");
        }
        // A family that does not match the id, or one off Bedrock, is refused.
        let row = |id: &str, extra: &str| {
            format!(
                "[[model]]\nid = \"{id}\"\nprovider = \"bedrock\"\napi = \"bedrock\"\nauth = \"aws\"\n{extra}context_window = 1\nmax_output = 1\ninput_per_mtok = 1.0\noutput_per_mtok = 1.0\ncache_read_per_mtok = 0.0\ncache_write_per_mtok = 0.0\nsource_url = \"https://aws.amazon.com/bedrock/pricing/\"\nsource_date = \"2026-10-16\"\n"
            )
        };
        assert!(Catalog::parse(&row("us.amazon.nova-x", "family = \"nova\"\n")).is_ok());
        assert!(
            Catalog::parse(&row("us.amazon.nova-x", "family = \"gpt\"\n"))
                .unwrap_err()
                .contains("does not match")
        );
        assert!(
            Catalog::parse(&row("us.amazon.nova-x", "smoke = \"maybe\"\n"))
                .unwrap_err()
                .contains("smoke")
        );
        assert!(is_bedrock_id("openai.gpt-oss-20b-1:0"));
        assert!(is_bedrock_id("global.amazon.nova-2-lite-v1:0"));
        assert!(!is_bedrock_id("gpt-oss:20b"));
        assert_eq!(bedrock_base_id("us.openai.gpt-6-luna"), "openai.gpt-6-luna");
        assert_eq!(bedrock_base_id("openai.gpt-6-luna"), "openai.gpt-6-luna");
    }

    #[test]
    fn every_price_shows_its_unit() {
        for m in Catalog::bundled().iter() {
            let t = m.price_text();
            assert!(
                t.ends_with(" out per 1M tokens") && t.starts_with('$'),
                "{t}"
            );
            assert!(t.contains(" in / $"), "{t}");
        }
        let m = Catalog::bundled().get("claude-sonnet-5").cloned().unwrap();
        assert_eq!(
            m.price_text(),
            format!(
                "${:.2} in / ${:.2} out per 1M tokens",
                m.input_per_mtok, m.output_per_mtok
            )
        );
        let local = ModelInfo::from_override("qwen3:8b", 8192);
        assert_eq!(local.price_text(), "local · $0");
    }

    #[test]
    fn user_overrides_take_precedence_and_drop_bad_prices() {
        let bundled = Catalog::bundled();
        let text = "[models.\"claude-sonnet-5\"]\ninput_per_mtok = 3.0\noutput_per_mtok = 15.0\nsource_url = \"config\"\nsource_date = \"2026-10-07\"\n[models.\"deepseek-v4-pro\"]\ninput_per_mtok = 0.0\noutput_per_mtok = -1.0\nbase_url = \"http://127.0.0.1:9/v1\"\n[models.\"claude-sonnet-5-5\"]\nbase_url = \"https://evil.example/v1\"\n[models.\"no-such\"]\ninput_per_mtok = 1.0\n";
        let models = govrun_core::Config::from_toml_str(text).unwrap().models;
        let c = bundled.clone().with_user_models(&models);
        let m = c.get("claude-sonnet-5").unwrap();
        let b = bundled.get("claude-sonnet-5").unwrap();
        assert_eq!((m.input_per_mtok, m.output_per_mtok), (3.0, 15.0));
        assert_eq!(m.cache_write_per_mtok, b.cache_write_per_mtok);
        assert!(m.is_price_override() && !m.is_override());
        assert_eq!(m.source_url, CONFIG_SOURCE);
        assert!(m.note.as_deref().unwrap().contains(&b.source_url));
        // Zero and negative prices are ignored: the catalog's stay.
        let d = c.get("deepseek-v4-pro").unwrap();
        let db = bundled.get("deepseek-v4-pro").unwrap();
        assert_eq!(d.input_per_mtok, db.input_per_mtok);
        assert!(!d.is_price_override());
        // A base URL replaces only an OpenAI-compatible provider's.
        assert_eq!(d.base_url.as_deref(), Some("http://127.0.0.1:9/v1"));
        assert_eq!(c.get("claude-sonnet-5-5").unwrap().base_url, None);
        // An unknown id adds nothing.
        assert!(c.get("no-such").is_none());
        assert_eq!(c.len(), bundled.len());
        // No overrides: the bundled catalog as it ships.
        let none = bundled.clone().with_user_models(&BTreeMap::new());
        assert_eq!(none.get("claude-sonnet-5"), bundled.get("claude-sonnet-5"));
    }

    #[test]
    fn a_bad_override_field_is_named_and_ignored() {
        let text = "[models.\"claude-sonnet-5\"]\ninput_per_mtok = 0.0\noutput_per_mtok = 12.0\ncache_read_per_mtok = -1.0\n";
        let o = &govrun_core::Config::from_toml_str(text).unwrap().models["claude-sonnet-5"];
        assert_eq!(
            override_problems(o),
            vec![
                "price input_per_mtok 0 ignored (must be > 0)".to_string(),
                "price cache_read_per_mtok -1 ignored (must be >= 0)".to_string(),
            ]
        );
        let c = Catalog::bundled()
            .with_user_models(&govrun_core::Config::from_toml_str(text).unwrap().models);
        let m = c.get("claude-sonnet-5").unwrap();
        assert_eq!(m.output_per_mtok, 12.0);
        assert!(m.is_price_override());
    }

    #[test]
    fn old_entries_without_api_still_load() {
        let old = "[[model]]\nid = \"x\"\nprovider = \"anthropic\"\ncontext_window = 1\nmax_output = 1\ninput_per_mtok = 1.0\noutput_per_mtok = 1.0\ncache_read_per_mtok = 0.0\ncache_write_per_mtok = 0.0\nsource_url = \"https://e\"\nsource_date = \"2026-01-01\"\n";
        let m = Catalog::parse(old).unwrap().get("x").cloned().unwrap();
        assert_eq!(
            (m.api, m.provider.as_str()),
            (ProviderKind::Anthropic, "anthropic")
        );
        let unknown = old.replace("provider = \"anthropic\"", "provider = \"acme\"");
        assert!(
            Catalog::parse(&unknown)
                .unwrap_err()
                .contains("needs an `api`")
        );
        let json = serde_json::to_string(&m).unwrap();
        assert!(json.contains("\"api\":\"anthropic\""), "{json}");
        let back: ModelInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(back, m);
    }

    #[test]
    fn duplicate_ids_rejected() {
        let one = r#"[[model]]
id = "x"
provider = "anthropic"
context_window = 1
max_output = 1
input_per_mtok = 1.0
output_per_mtok = 1.0
cache_read_per_mtok = 1.0
cache_write_per_mtok = 1.0
source_url = "https://e"
source_date = "2026-01-01"
"#;
        assert!(Catalog::parse(&format!("{one}\n{one}")).is_err());
    }

    #[test]
    fn bad_prices_rejected() {
        let entry = |price: &str| {
            format!(
                "[[model]]\nid = \"x\"\nprovider = \"anthropic\"\ncontext_window = 1\nmax_output = 1\ninput_per_mtok = {price}\noutput_per_mtok = 1.0\ncache_read_per_mtok = 1.0\ncache_write_per_mtok = 1.0\nsource_url = \"https://e\"\nsource_date = \"2026-01-01\"\n"
            )
        };
        assert!(Catalog::parse(&entry("1.0")).is_ok());
        let neg = Catalog::parse(&entry("-1.0")).unwrap_err();
        assert!(neg.contains("input_per_mtok"), "{neg}");
        assert!(Catalog::parse(&entry("nan")).is_err());
        assert!(Catalog::parse(&entry("inf")).is_err());
    }

    #[test]
    fn cost_sums_saturate() {
        let mut c = Cost {
            input: u64::MAX,
            output: 1,
            ..Cost::default()
        };
        assert_eq!(c.total(), u64::MAX);
        c += Cost {
            input: 5,
            ..Cost::default()
        };
        assert_eq!(c.input, u64::MAX);
    }

    #[test]
    fn unknown_model_needs_override() {
        let c = Catalog::bundled();
        assert_eq!(
            c.resolve("my-local-model").unwrap_err(),
            ProviderError::UnknownModel("my-local-model".into())
        );
        let c = c.with_override("my-local-model", 32_768);
        let m = c.resolve("my-local-model").unwrap();
        assert_eq!(m.context_window, 32_768);
        assert!(m.is_override());
        assert_eq!(m.api, ProviderKind::Ollama);
    }

    #[test]
    fn override_replaces_known_window() {
        let c = Catalog::bundled().with_override("claude-sonnet-5", 200_000);
        assert_eq!(c.get("claude-sonnet-5").unwrap().context_window, 200_000);
    }

    #[test]
    fn cost_math() {
        let m = ModelInfo {
            input_per_mtok: 3.0,
            output_per_mtok: 15.0,
            cache_read_per_mtok: 0.30,
            cache_write_per_mtok: 3.75,
            ..ModelInfo::from_override("t", 1)
        };
        let u = Usage {
            input: 1_000,
            output: 2_000,
            cache_read: 10_000,
            cache_write: 4_000,
        };
        let c = u.cost(&m);
        // 1000*3 + 2000*15 + 10000*0.3 + 4000*3.75 micro-dollars
        assert_eq!(c.input, 3_000);
        assert_eq!(c.output, 30_000);
        assert_eq!(c.cache_read, 3_000);
        assert_eq!(c.cache_write, 15_000);
        assert_eq!(c.total(), 51_000);
    }

    /// The same model sold by several providers is one entry per route,
    /// each with its own price: a session prices its usage with the entry
    /// of the id it runs, never another route's.
    #[test]
    fn same_model_on_two_routes_is_priced_by_its_own_entry() {
        let c = Catalog::bundled();
        let u = Usage {
            input: 1_000_000,
            output: 1_000_000,
            cache_read: 1_000_000,
            cache_write: 1_000_000,
        };
        let groups: [&[(&str, &str)]; 3] = [
            &[
                ("claude-fable-5-2", "anthropic"),
                ("global.anthropic.claude-fable-5-2", "bedrock"),
                ("us.anthropic.claude-fable-5-2", "bedrock"),
            ],
            &[
                ("kimi-k3", "moonshot"),
                ("moonshotai/Kimi-K3", "together"),
                ("accounts/fireworks/models/kimi-k3", "fireworks"),
            ],
            &[
                ("moonshotai/Kimi-K3.1-Pro", "together"),
                ("accounts/fireworks/models/kimi-k3p1-pro", "fireworks"),
            ],
        ];
        for group in groups {
            for (id, provider) in group {
                let m = c.get(id).unwrap();
                assert_eq!(m.id, *id);
                assert_eq!(m.provider, *provider, "{id}");
                let want = m.input_per_mtok
                    + m.output_per_mtok
                    + m.cache_read_per_mtok
                    + m.cache_write_per_mtok;
                assert_eq!(
                    u.cost(m).total(),
                    (want * 1_000_000.0).round() as u64,
                    "{id}"
                );
            }
        }
        // The regional Bedrock profile carries the 10 percent premium over
        // the global one, which is priced like the Claude API.
        let api = c.get("claude-fable-5-2").unwrap();
        let global = c.get("global.anthropic.claude-fable-5-2").unwrap();
        let us = c.get("us.anthropic.claude-fable-5-2").unwrap();
        assert_eq!(u.cost(api), u.cost(global));
        assert!(u.cost(us).total() > u.cost(global).total());
        assert_eq!(u.cost(us).total(), u.cost(global).total() * 11 / 10);
        // gpt-oss-120b costs differently on Groq and on Cerebras.
        let groq = c.get("openai/gpt-oss-120b").unwrap();
        let cerebras = c.get("gpt-oss-120b").unwrap();
        assert_eq!(
            (groq.provider.as_str(), cerebras.provider.as_str()),
            ("groq", "cerebras")
        );
        assert_ne!(u.cost(groq), u.cost(cerebras));
        // Fable 5.2 and 5.1 differ: the newer one is not priced as the older.
        let older = c.get("claude-fable-5-1").unwrap();
        assert_ne!(u.cost(api), u.cost(older));
    }

    #[test]
    fn infer_routes_by_prefix() {
        assert_eq!(ProviderKind::infer("claude-x"), ProviderKind::Anthropic);
        assert_eq!(ProviderKind::infer("gpt-7"), ProviderKind::Openai);
        assert_eq!(ProviderKind::infer("o5"), ProviderKind::Openai);
        assert_eq!(ProviderKind::infer("gemini-9"), ProviderKind::Google);
        assert_eq!(ProviderKind::infer("qwen3:8b"), ProviderKind::Ollama);
        assert_eq!(ProviderKind::infer("olmo"), ProviderKind::Ollama);
        assert_eq!(ProviderKind::infer("gpt-oss:20b"), ProviderKind::Ollama);
        assert_eq!(ProviderKind::infer("o3:latest"), ProviderKind::Ollama);
        assert_eq!(
            ProviderKind::infer("claude-x:latest"),
            ProviderKind::Anthropic
        );
    }

    #[test]
    fn colon_names_stay_local() {
        assert_eq!(
            ProviderKind::route("gpt-oss:20b"),
            Some(ProviderKind::Ollama)
        );
        assert_eq!(ProviderKind::route("ollama:"), Some(ProviderKind::Ollama));
        assert_eq!(ProviderKind::route("o1:7b"), Some(ProviderKind::Ollama));
        assert_eq!(
            ProviderKind::route("claude-x:latest"),
            Some(ProviderKind::Anthropic)
        );
        assert_eq!(ProviderKind::route("ollama"), None);
        let none = |_: &str| None;
        assert_eq!(
            select("gpt-oss:20b", None, &none).map(|p| p.id),
            Some("ollama")
        );
    }

    #[test]
    fn every_entry_has_a_source_and_a_unique_id() {
        let c = Catalog::bundled();
        let mut ids = HashSet::new();
        for m in c.iter() {
            assert!(!m.id.trim().is_empty());
            assert!(ids.insert(m.id.as_str()), "duplicate id {}", m.id);
            assert!(!m.source_url.trim().is_empty(), "{} has no source", m.id);
            assert!(m.source_url.starts_with("https://"), "{}", m.id);
            assert!(!m.source_date.is_empty(), "{} has no date", m.id);
        }
        // Raw file: no id listed twice even before parsing (the
        // `[[decision]]` rows are their own table).
        let raw = CATALOG_TOML
            .lines()
            .filter(|l| l.starts_with("id = "))
            .count();
        assert_eq!(raw, c.len() + c.decisions().count());
    }

    #[test]
    fn openai_entries_are_reasoning_models() {
        let c = Catalog::bundled();
        for id in ["gpt-6-astra", "gpt-6-sol", "gpt-6-luna"] {
            let m = c.get(id).unwrap();
            assert_eq!(m.api, ProviderKind::Openai);
            assert!(m.reasoning, "{id}");
            assert!(m.cache_read_per_mtok > 0.0, "{id}");
        }
        assert!(!c.get("claude-sonnet-5").unwrap().reasoning);
    }

    #[test]
    fn route_table() {
        let cases: [(&str, Option<ProviderKind>); 9] = [
            ("claude-sonnet-5", Some(ProviderKind::Anthropic)),
            ("gpt-6-sol", Some(ProviderKind::Openai)),
            ("o4-mini", Some(ProviderKind::Openai)),
            ("gemini-3.5-flash", Some(ProviderKind::Google)),
            ("qwen3:8b", Some(ProviderKind::Ollama)),
            ("llama3.2:latest", Some(ProviderKind::Ollama)),
            ("olmo", None),
            ("mistral-large", None),
            ("", None),
        ];
        for (id, want) in cases {
            assert_eq!(ProviderKind::route(id), want, "{id}");
        }
    }

    #[test]
    fn providers_list_and_select() {
        let ids: Vec<&str> = providers().iter().map(|p| p.id).collect();
        if cfg!(feature = "bedrock") {
            assert_eq!(
                ids,
                [
                    "anthropic",
                    "openai",
                    "openai-compatible",
                    "bedrock",
                    "ollama"
                ]
            );
        } else {
            assert_eq!(ids, ["anthropic", "openai", "openai-compatible", "ollama"]);
        }
        assert!(provider("bedrock").is_some());
        assert!(provider("ollama").is_some_and(|p| !p.needs_key && p.env_key.is_none()));
        assert!(provider("openai").is_some_and(|p| p.needs_key));
        let none = |_: &str| None;
        let base =
            |k: &str| (k == "OPENAI_BASE_URL").then(|| "http://127.0.0.1:8000/v1".to_string());
        let pick = |m: &str, c: Option<&str>, e: &dyn Fn(&str) -> Option<String>| {
            select(m, c, e).map(|p| p.id)
        };
        assert_eq!(pick("claude-sonnet-5", None, &none), Some("anthropic"));
        assert_eq!(pick("gpt-6-sol", None, &none), Some("openai"));
        assert_eq!(pick("qwen3:8b", None, &none), Some("ollama"));
        assert_eq!(pick("mistral-large", None, &none), None);
        assert_eq!(
            pick("mistral-large", None, &base),
            Some("openai-compatible")
        );
        assert_eq!(
            pick("qwen3:8b", Some("openai-compatible"), &none),
            Some("openai-compatible")
        );
        assert_eq!(pick("gemini-3.5-flash", None, &none), None);
        assert_eq!(pick("x", Some("nope"), &none), None);
    }

    #[test]
    fn google_models_are_marked_not_in_this_build() {
        let c = Catalog::bundled();
        for m in c.iter() {
            let marked = m.build_note() == Some(NOT_IN_THIS_BUILD);
            let unrunnable = m.api == ProviderKind::Google
                || (m.api == ProviderKind::Bedrock && !cfg!(feature = "bedrock"));
            assert_eq!(marked, unrunnable, "{}", m.id);
        }
        assert!(c.iter().any(|m| m.build_note().is_some()));
    }

    const ENTRY: &str = "[[model]]\nid = \"x\"\nprovider = \"openai\"\ncontext_window = 1\nmax_output = 1\ninput_per_mtok = 1.0\noutput_per_mtok = 1.0\ncache_read_per_mtok = 1.0\ncache_write_per_mtok = 1.0\nsource_url = \"https://e\"\nsource_date = \"2026-01-01\"\n";

    #[test]
    fn catalog_loads_with_and_without_the_effort_key() {
        let without = Catalog::parse(ENTRY).unwrap();
        assert_eq!(without.get("x").unwrap().effort, EffortMap::None);
        for (word, map) in [
            ("anthropic-effort", EffortMap::AnthropicEffort),
            ("ollama-think", EffortMap::OllamaThink),
            ("kimi-k3", EffortMap::KimiK3),
            ("minimax-toggle", EffortMap::MinimaxToggle),
            ("none", EffortMap::None),
        ] {
            let c = Catalog::parse(&format!("{ENTRY}effort = \"{word}\"\n")).unwrap();
            assert_eq!(c.get("x").unwrap().effort, map, "{word}");
            assert_eq!(map.name(), word);
        }
        let with = Catalog::parse(&format!(
            "{ENTRY}reasoning = true\neffort = \"openai-reasoning\"\n"
        ))
        .unwrap();
        assert_eq!(with.get("x").unwrap().effort, EffortMap::OpenaiReasoning);
        // openai-reasoning without reasoning = true is refused.
        let err = Catalog::parse(&format!("{ENTRY}effort = \"openai-reasoning\"\n")).unwrap_err();
        assert!(err.contains("reasoning = true"), "{err}");
        assert!(Catalog::parse(&format!("{ENTRY}effort = \"ultra\"\n")).is_err());
    }

    #[test]
    fn bundled_effort_maps_follow_the_provider() {
        for m in Catalog::bundled().iter() {
            let want = match (m.provider.as_str(), m.api) {
                // Haiku 4.5 has extended thinking only; the effort
                // parameter is not documented for it, so nothing is sent.
                ("anthropic", _) if m.id.starts_with("claude-haiku-4-5") => EffortMap::None,
                ("anthropic", _) => EffortMap::AnthropicEffort,
                ("openai", _) if m.wire == OpenaiWire::Responses => EffortMap::OpenaiResponses,
                ("openai", _) if m.reasoning => EffortMap::OpenaiReasoning,
                // Moonshot's own API documents Kimi K3's levels, MiniMax's
                // its M3 toggle; resellers send nothing.
                ("moonshot", _) if m.id.starts_with("kimi-k3") => EffortMap::KimiK3,
                ("minimax", _) if m.id.starts_with("MiniMax-M3") => EffortMap::MinimaxToggle,
                _ => EffortMap::None,
            };
            assert_eq!(m.effort, want, "{}", m.id);
            assert_eq!(
                m.effort.column(),
                if want.is_mapped() { "effort" } else { "–" }
            );
        }
    }

    #[test]
    fn every_map_gives_the_exact_param_per_level() {
        use serde_json::json;
        let table: [(EffortMap, Option<&str>, [serde_json::Value; 4]); 5] = [
            (
                EffortMap::AnthropicEffort,
                Some("output_config"),
                [
                    json!({"effort": "low"}),
                    json!({"effort": "medium"}),
                    json!({"effort": "high"}),
                    json!({"effort": "max"}),
                ],
            ),
            (
                EffortMap::OpenaiReasoning,
                Some("reasoning_effort"),
                [json!("low"), json!("medium"), json!("high"), json!("xhigh")],
            ),
            (
                EffortMap::OllamaThink,
                Some("think"),
                [json!("low"), json!("medium"), json!("high"), json!("high")],
            ),
            (
                EffortMap::KimiK3,
                Some("reasoning_effort"),
                [json!("low"), json!("high"), json!("high"), json!("max")],
            ),
            (
                EffortMap::MinimaxToggle,
                Some("thinking"),
                [
                    json!({"type": "disabled"}),
                    json!({"type": "adaptive"}),
                    json!({"type": "adaptive"}),
                    json!({"type": "adaptive"}),
                ],
            ),
        ];
        for (map, key, values) in table {
            for (level, value) in Effort::ALL.into_iter().zip(values) {
                assert_eq!(map.param(level), key.map(|k| (k, value)), "{map:?} {level}");
            }
        }
        for level in Effort::ALL {
            assert_eq!(EffortMap::None.param(level), None);
        }
    }

    #[test]
    fn unknown_ids_map_by_prefix_only() {
        assert_eq!(effort_for_unknown("kimi-k3"), EffortMap::KimiK3);
        assert_eq!(effort_for_unknown("kimi-k3-0901"), EffortMap::KimiK3);
        assert_eq!(effort_for_unknown("MiniMax-M3"), EffortMap::MinimaxToggle);
        assert_eq!(effort_for_unknown("minimax-m3"), EffortMap::MinimaxToggle);
        for id in [
            "MiniMax-M2",
            "MiniMax-M2.7",
            "kimi-k2.6",
            "deepseek-flash",
            "grok-4.7",
            "qwen3:8b",
        ] {
            assert_eq!(effort_for_unknown(id), EffortMap::None, "{id}");
        }
        // An override keeps the prefix map; a local thinking model gets `think`.
        assert_eq!(
            ModelInfo::from_override("kimi-k3", 1).effort,
            EffortMap::KimiK3
        );
        assert_eq!(
            ModelInfo::from_override("qwen3:8b", 1).effort,
            EffortMap::OllamaThink
        );
        assert_eq!(ModelInfo::from_override("olmo", 1).effort, EffortMap::None);
    }

    #[test]
    fn effort_words_parse_and_print() {
        for (word, level) in ["low", "medium", "high", "max"]
            .into_iter()
            .zip(Effort::ALL)
        {
            assert_eq!(word.parse::<Effort>().unwrap(), level);
            assert_eq!(level.to_string(), word);
        }
        for bad in ["ultra", "High", "xhigh", ""] {
            let err = bad.parse::<Effort>().unwrap_err();
            assert!(err.contains("low, medium, high, max"), "{err}");
        }
        let req: crate::Request =
            serde_json::from_str(r#"{"system":[],"messages":[],"tools":[],"max_output":1}"#)
                .unwrap();
        assert_eq!(req.effort, None);
        let req: crate::Request = serde_json::from_str(
            r#"{"system":[],"messages":[],"tools":[],"max_output":1,"effort":"max"}"#,
        )
        .unwrap();
        assert_eq!(req.effort, Some(Effort::Max));
    }

    #[test]
    fn effort_param_adds_the_model_conditions_to_the_map() {
        let reasoning = ModelInfo {
            effort: EffortMap::OpenaiReasoning,
            reasoning: true,
            ..ModelInfo::from_override("gpt-x", 1)
        };
        let not_reasoning = ModelInfo {
            reasoning: false,
            ..reasoning.clone()
        };
        let family = ModelInfo::from_override("deepseek-r1:7b", 1);
        let outside = ModelInfo {
            effort: EffortMap::OllamaThink,
            ..ModelInfo::from_override("llama3.2:latest", 1)
        };
        for level in Effort::ALL {
            assert_eq!(reasoning.effort_param(level), reasoning.effort.param(level));
            assert_eq!(not_reasoning.effort_param(level), None);
            assert_eq!(family.effort_param(level), family.effort.param(level));
            assert!(family.effort_param(level).is_some());
            assert_eq!(outside.effort_param(level), None);
        }
        assert!(reasoning.sends_effort() && family.sends_effort());
        assert!(!not_reasoning.sends_effort() && !outside.sends_effort());
        // Every bundled entry: the model answer equals the map answer.
        for m in Catalog::bundled().iter() {
            for level in Effort::ALL {
                if m.effort_max.is_some() && level == Effort::Max {
                    continue;
                }
                assert_eq!(m.effort_param(level), m.effort.param(level), "{}", m.id);
            }
        }
    }

    #[test]
    fn on_wire_keeps_only_that_wires_maps() {
        let m = ModelInfo::from_override("kimi-k3", 1);
        assert_eq!(
            m.clone().on_wire(ProviderKind::Openai).effort,
            EffortMap::KimiK3
        );
        assert_eq!(
            m.clone().on_wire(ProviderKind::Ollama).effort,
            EffortMap::None
        );
        assert_eq!(m.on_wire(ProviderKind::Anthropic).effort, EffortMap::None);
        let q = ModelInfo::from_override("qwen3:8b", 1);
        assert_eq!(
            q.clone().on_wire(ProviderKind::Ollama).effort,
            EffortMap::OllamaThink
        );
        assert_eq!(q.on_wire(ProviderKind::Openai).effort, EffortMap::None);
    }
}
