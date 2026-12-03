//! govrun-provider: one trait for every model provider, exact usage and cost
//! accounting, and the bundled model catalog.
//!
//! Implementations: the Anthropic Messages API, OpenAI Chat Completions (and
//! any OpenAI-compatible endpoint), Ollama, and Amazon Bedrock's Converse API
//! (cargo feature `bedrock`), all behind the same [`Provider`] trait.

pub mod access;
pub mod anthropic;
#[cfg(feature = "bedrock")]
pub mod bedrock;
pub mod catalog;
pub mod decision;
pub mod images;
pub mod ollama;
pub mod openai;
pub mod pin;
pub mod prices;
pub mod responses;
mod transport;
pub mod types;

pub use access::Access;
pub use anthropic::{AnthropicConfig, AnthropicProvider, RetryPolicy};
#[cfg(feature = "bedrock")]
pub use bedrock::{BedrockConfig, BedrockProvider};
pub use catalog::{
    AUTH_AWS, BedrockFamily, Catalog, Cost, DecisionApi, DecisionInfo, EffortMap, ModelInfo,
    OpenaiWire, PER_UNIT, ProviderEntry, ProviderKind, SMOKE_PENDING, TOOL_USE_UNTESTED, Vendor,
    bedrock_base_id, effort_for_unknown, is_bedrock_id, provider, providers, select, vendor,
    vendors,
};
pub use decision::{
    Answer, AnswerKind, DECISION_DEADLINE, DecisionModel, DecisionRequest, DecisionResponse,
    JevClient, OpenaiDecisionsClient, Question, QuestionKind, State, decision_client,
};
pub use ollama::{OllamaConfig, OllamaProvider, ShowInfo};
pub use openai::{OpenAiConfig, OpenAiProvider};
pub use pin::{
    UserEgressAllow, bedrock_control_host, bedrock_credential_hosts, bedrock_host,
    bedrock_request_allowed, check_bedrock_control_endpoint, check_bedrock_endpoint,
    check_catalog_host, check_decision_host, check_provider_host, url_host, valid_region,
};
pub use transport::{CALL_DEADLINE, CALL_DEADLINE_MAX, call_deadline, valid_tool_id};
pub use types::{
    Block, Effort, Image, ImageMedia, KEY_CHECK_DEADLINE, KeyCheck, Message, NullSink,
    ProviderError, Request, Response, Role, StopReason, StreamEvent, StreamSink, SystemBlock,
    ToolSpec, Usage, VecSink,
};

/// A model provider. One instance serves one model.
#[async_trait::async_trait]
pub trait Provider: Send + Sync {
    /// The catalog entry (or config override) for the served model.
    fn model(&self) -> &ModelInfo;

    /// Run one request, streaming events into `sink`, and return the
    /// assembled response with exact usage.
    async fn complete(
        &self,
        req: &Request,
        sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError>;

    /// What the audit adds to the provider's name for this provider's
    /// calls, when one name does not say where they went (Bedrock: the
    /// region and the credential source, never a key id). `None` for
    /// providers with one fixed endpoint and one key.
    fn audit_route(&self) -> Option<String> {
        None
    }

    /// True when [`Provider::check_key`] sends a request: a provider with
    /// a key and a free model list to ask. Cheap, no network.
    fn checks_key(&self) -> bool {
        false
    }

    /// Asks the vendor whether it takes the key, with a free request (a
    /// model list, never a generation, no tokens) to the same endpoint,
    /// pin and TLS as the provider's calls, within
    /// [`KEY_CHECK_DEADLINE`]. [`KeyCheck::Skipped`] by default.
    async fn check_key(&self) -> KeyCheck {
        KeyCheck::Skipped
    }
}
