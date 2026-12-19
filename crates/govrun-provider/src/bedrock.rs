//! Amazon Bedrock provider (cargo feature `bedrock`): Anthropic Claude models
//! through the Converse Stream API, signed with AWS credentials.
//!
//! The AWS SDK signs each request (SigV4), resolves credentials and frames
//! the binary event stream. GovRun keeps its own retry, timeouts and egress
//! pin on top: the SDK's retry is off, every request the SDK sends (the
//! model call and any credential handshake) passes [`crate::pin`] first, and
//! no error text leaves this module before the AWS scrub
//! ([`crate::transport`]).
//!
//! The request and stream mapping are plain functions over the SDK's types
//! ([`converse_parts`], [`ConverseAssembler`], [`classify`]), tested without
//! a socket.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aws_sdk_bedrockruntime as br;
use aws_sdk_bedrockruntime::config::{
    BehaviorVersion, Credentials, HttpClient, ProvideCredentials, Region,
    SharedCredentialsProvider, SharedHttpClient, StalledStreamProtectionConfig,
};
use aws_sdk_bedrockruntime::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_bedrockruntime::types as bt;
use aws_smithy_runtime_api::client::http::{
    HttpConnector, HttpConnectorFuture, HttpConnectorSettings, SharedHttpConnector,
};
use aws_smithy_runtime_api::client::orchestrator::HttpRequest;
use aws_smithy_runtime_api::client::result::ConnectorError;
use aws_smithy_runtime_api::client::runtime_components::RuntimeComponents;
use aws_smithy_types::retry::RetryConfig;
use aws_smithy_types::timeout::TimeoutConfig;
use aws_smithy_types::{Document, Number};
use serde_json::{Map, Value};

use crate::Provider;
use crate::anthropic::{RetryPolicy, last_cached, message_breakpoint, system_breakpoints};
use crate::catalog::{ModelInfo, ProviderKind};
use crate::pin::UserEgressAllow;
use crate::transport;
use crate::types::{
    Block, ProviderError, Request, Response, Role, StopReason, StreamEvent, StreamSink, Usage,
};

/// Time allowed to open a connection, as for every other family.
pub const CONNECT_TIMEOUT: Duration = crate::anthropic::CONNECT_TIMEOUT;
/// Longest silence allowed while waiting for the response or the next
/// stream event.
pub const READ_TIMEOUT: Duration = crate::anthropic::READ_TIMEOUT;

/// The environment variable that points the runtime endpoint elsewhere (a
/// VPC endpoint, the eval fake): the AWS SDK's own name for it, read here
/// and pinned, never left to the SDK.
pub const ENDPOINT_ENV: &str = "AWS_ENDPOINT_URL_BEDROCK_RUNTIME";

// ------------------------------------------------------------------ config

/// Where and how the Bedrock provider connects. Holds no credential: the
/// AWS chain supplies one per request.
#[derive(Debug, Clone)]
pub struct BedrockConfig {
    /// The resolved AWS region (`us-east-1`).
    pub region: String,
    /// The runtime endpoint, already pinned: the region's computed host,
    /// loopback, or a host in the user config's `[egress].allow`. Private,
    /// so nothing can change it after the pin checked it.
    endpoint_url: String,
    /// The AWS profile the chain reads (`AWS_PROFILE`, else `default`).
    pub profile: String,
    /// Whether the EC2 instance metadata service may supply credentials
    /// (`[bedrock] imds = true`).
    pub imds: bool,
    /// The profile's (or its sso-session's) `sso_region` when it is a
    /// region name: the SSO handshake's hosts are pinned there.
    sso_region: Option<String>,
    allow: UserEgressAllow,
}

/// The `sso_region` of the selected profile, or of the `sso-session` it
/// names, when it is a region name ([`crate::pin::valid_region`]).
pub fn sso_region_of(set: &aws_config::profile::ProfileSet) -> Option<String> {
    let profile = set.get_profile(set.selected_profile())?;
    let region = profile.get("sso_region").or_else(|| {
        profile
            .get("sso_session")
            .and_then(|name| set.sso_session(name))
            .and_then(|session| session.get("sso_region"))
    })?;
    let region = region.trim();
    crate::pin::valid_region(region).then(|| region.to_string())
}

/// The region by the design's order: `AWS_REGION` (or the AWS CLI's
/// `AWS_DEFAULT_REGION`), else the profile's `region`, else
/// `[bedrock] region` from the user config. Blank values are skipped.
pub fn pick_region(
    env: &dyn Fn(&str) -> Option<String>,
    profile_region: Option<String>,
    configured: Option<&str>,
) -> Option<String> {
    let set = |v: Option<String>| v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    set(env("AWS_REGION"))
        .or_else(|| set(env("AWS_DEFAULT_REGION")))
        .or_else(|| set(profile_region))
        .or_else(|| set(configured.map(str::to_string)))
}

impl BedrockConfig {
    /// A config for `region` at its computed endpoint
    /// (`https://bedrock-runtime.<region>.amazonaws.com`), or at
    /// `endpoint_override` when given (pinned with `allow`).
    pub fn new(
        region: &str,
        endpoint_override: Option<String>,
        profile: Option<String>,
        imds: bool,
        allow: UserEgressAllow,
    ) -> Result<Self, ProviderError> {
        let Some(host) = crate::pin::bedrock_host(region) else {
            return Err(ProviderError::BadRequest(format!(
                "AWS region `{}` is not a region name: set AWS_REGION (for example us-east-1)",
                crate::pin::shown_url(region)
            )));
        };
        let endpoint_url = endpoint_override
            .map(|u| u.trim().trim_end_matches('/').to_string())
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| format!("https://{host}"));
        crate::pin::check_bedrock_endpoint(&endpoint_url, region, &allow)?;
        Ok(Self {
            region: region.to_string(),
            endpoint_url,
            profile: profile
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
                .unwrap_or_else(|| "default".to_string()),
            imds,
            sso_region: None,
            allow,
        })
    }

    /// This config with the profile's `sso_region` pinned for the SSO
    /// handshake; a value that is not a region name is dropped, so the
    /// handshake to it fails closed.
    pub fn with_sso_region(mut self, sso_region: Option<String>) -> Self {
        self.sso_region = sso_region
            .map(|r| r.trim().to_string())
            .filter(|r| crate::pin::valid_region(r));
        self
    }

    /// The SSO region pinned besides the Bedrock region, if any.
    pub fn sso_region(&self) -> Option<&str> {
        self.sso_region.as_deref()
    }

    /// Resolve the region (env, then the AWS profile's `region`, then
    /// `settings.region`) and the endpoint (`AWS_ENDPOINT_URL_BEDROCK_RUNTIME`
    /// or the computed host), pinned with `allow`. Reads the profile files
    /// through the AWS SDK only; GovRun never opens `~/.aws` itself.
    pub async fn resolve(
        env: &(dyn Fn(&str) -> Option<String> + Sync),
        settings: &govrun_core::BedrockSettings,
        allow: UserEgressAllow,
    ) -> Result<Self, ProviderError> {
        let early = pick_region(env, None, None);
        let profile_region = if early.is_none() {
            use aws_config::meta::region::ProvideRegion;
            aws_config::profile::ProfileFileRegionProvider::new()
                .region()
                .await
                .map(|r| r.as_ref().to_string())
        } else {
            None
        };
        let region = pick_region(env, profile_region, settings.region.as_deref()).ok_or_else(|| {
            ProviderError::BadRequest(
                "no AWS region: set AWS_REGION, a region in your AWS profile, or [bedrock] region in your user config"
                    .to_string(),
            )
        })?;
        // The SSO region comes from the same profile files, read by the
        // SDK's parser; unreadable files leave only the Bedrock region.
        let profiles = aws_config::profile::load(
            &aws_types::os_shim_internal::Fs::real(),
            &aws_types::os_shim_internal::Env::real(),
            &aws_runtime::env_config::file::EnvConfigFiles::default(),
            None,
        )
        .await
        .ok();
        Ok(Self::new(
            &region,
            env(ENDPOINT_ENV),
            env("AWS_PROFILE"),
            settings.imds,
            allow,
        )?
        .with_sso_region(profiles.as_ref().and_then(sso_region_of)))
    }

    /// The runtime endpoint the pin checked.
    pub fn endpoint_url(&self) -> &str {
        &self.endpoint_url
    }

    /// The runtime host the pin checked (`bedrock-runtime.us-east-1.amazonaws.com`).
    pub fn host(&self) -> String {
        crate::pin::url_host(&self.endpoint_url).unwrap_or_default()
    }
}

// ------------------------------------------------------------------ egress

/// Wraps the SDK's HTTP client: every request, the model call and every
/// credential handshake alike, is checked with
/// [`crate::pin::bedrock_request_allowed`] and refused unsent when its host
/// is not one the pin allows.
#[derive(Clone)]
struct PinnedClient {
    inner: SharedHttpClient,
    gate: Arc<EgressGate>,
}

#[derive(Debug)]
struct EgressGate {
    region: String,
    sso_region: Option<String>,
    imds: bool,
    allow: UserEgressAllow,
    /// The endpoint's host (an allowed override such as a VPC endpoint is
    /// already in `allow`; loopback needs no entry).
    endpoint_host: String,
}

impl EgressGate {
    fn allows(&self, host: &str) -> bool {
        host.eq_ignore_ascii_case(&self.endpoint_host)
            || crate::pin::bedrock_request_allowed(
                host,
                &self.region,
                self.sso_region.as_deref(),
                self.imds,
                &self.allow,
            )
    }
}

impl fmt::Debug for PinnedClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PinnedClient")
            .field("gate", &self.gate)
            .finish()
    }
}

impl HttpClient for PinnedClient {
    fn http_connector(
        &self,
        settings: &HttpConnectorSettings,
        components: &RuntimeComponents,
    ) -> SharedHttpConnector {
        SharedHttpConnector::new(PinnedConnector {
            inner: self.inner.http_connector(settings, components),
            gate: self.gate.clone(),
        })
    }
}

#[derive(Debug)]
struct PinnedConnector {
    inner: SharedHttpConnector,
    gate: Arc<EgressGate>,
}

/// The host of a request URI, lower-cased, without brackets.
fn request_host(uri: &str) -> Option<String> {
    crate::pin::url_host(uri).map(|h| h.trim_start_matches('[').trim_end_matches(']').to_string())
}

impl HttpConnector for PinnedConnector {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        match request_host(request.uri()) {
            Some(h) if self.gate.allows(&h) => self.inner.call(request),
            h => {
                let host = h.unwrap_or_else(|| "(none)".to_string());
                HttpConnectorFuture::ready(Err(ConnectorError::user(
                    format!(
                        "egress pin: {host} is not the Bedrock or AWS credential host for region {} and not in [egress].allow",
                        self.gate.region
                    )
                    .into(),
                )))
            }
        }
    }
}

// ------------------------------------------------------------- credentials

/// The audit's credential source for credentials the chain produced:
/// `env`, `sso`, `role`, `web-identity`, `process`, `imds`,
/// `profile:<name>`, or `aws` when the chain does not say.
pub fn credential_source(c: &Credentials, profile: &str) -> String {
    use aws_credential_types::credential_feature::AwsCredentialFeature as F;
    let features: &[F] = c
        .get_property::<Vec<F>>()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let has = |want: &[F]| features.iter().any(|f| want.contains(f));
    if has(&[F::CredentialsSso, F::CredentialsProfileSso]) {
        "sso".to_string()
    } else if has(&[
        F::CredentialsStsAssumeRoleWebId,
        F::CredentialsEnvVarsStsWebIdToken,
        F::CredentialsProfileStsWebIdToken,
    ]) {
        "web-identity".to_string()
    } else if has(&[
        F::CredentialsStsAssumeRole,
        F::CredentialsStsAssumeRoleSaml,
        F::CredentialsProfileSourceProfile,
    ]) {
        "role".to_string()
    } else if has(&[F::CredentialsProcess, F::CredentialsProfileProcess]) {
        "process".to_string()
    } else if has(&[F::CredentialsImds]) {
        "imds".to_string()
    } else if has(&[F::CredentialsEnvVars]) {
        "env".to_string()
    } else if has(&[F::CredentialsProfile]) {
        format!("profile:{profile}")
    } else {
        "aws".to_string()
    }
}

/// Passes the chain's credentials through and notes where they came from,
/// for the audit. Never keeps or prints a key.
#[derive(Debug, Clone)]
struct SourceNoting {
    inner: SharedCredentialsProvider,
    profile: String,
    source: Arc<Mutex<Option<String>>>,
}

impl ProvideCredentials for SourceNoting {
    fn provide_credentials<'a>(
        &'a self,
    ) -> aws_credential_types::provider::future::ProvideCredentials<'a>
    where
        Self: 'a,
    {
        aws_credential_types::provider::future::ProvideCredentials::new(async move {
            let c = self.inner.provide_credentials().await?;
            if let Ok(mut s) = self.source.lock() {
                *s = Some(credential_source(&c, &self.profile));
            }
            Ok(c)
        })
    }
}

/// The credential chain: environment, the AWS profile (SSO, assumed role,
/// `credential_process`), web identity, and the instance metadata service
/// only when `imds` is on. The ECS container endpoint is not in it.
fn aws_chain(http: SharedHttpClient, region: &str, imds: bool) -> SharedCredentialsProvider {
    use aws_config::meta::credentials::CredentialsProviderChain;
    use aws_config::provider_config::ProviderConfig;
    let pc = ProviderConfig::default()
        .with_http_client(http)
        .with_region(Some(Region::new(region.to_string())));
    let mut chain = CredentialsProviderChain::first_try(
        "env",
        aws_config::environment::credentials::EnvironmentVariableCredentialsProvider::new(),
    )
    .or_else(
        "profile",
        aws_config::profile::ProfileFileCredentialsProvider::builder()
            .configure(&pc)
            .build(),
    )
    .or_else(
        "web-identity",
        aws_config::web_identity_token::WebIdentityTokenCredentialsProvider::builder()
            .configure(&pc)
            .build(),
    );
    if imds {
        chain = chain.or_else(
            "imds",
            aws_config::imds::credentials::ImdsCredentialsProvider::builder()
                .configure(&pc)
                .build(),
        );
    }
    SharedCredentialsProvider::new(chain)
}

/// The HTTPS client: rustls on ring, the same crypto reqwest uses here.
fn https_client() -> SharedHttpClient {
    use aws_smithy_http_client::tls;
    aws_smithy_http_client::Builder::new()
        .tls_provider(tls::Provider::Rustls(
            tls::rustls_provider::CryptoMode::Ring,
        ))
        .build_https()
}

// ----------------------------------------------------------------- request

/// The parts of one Converse Stream request.
#[derive(Debug, Clone, PartialEq)]
pub struct ConverseParts {
    pub system: Vec<bt::SystemContentBlock>,
    pub messages: Vec<bt::Message>,
    pub tool_config: Option<bt::ToolConfiguration>,
    pub inference: bt::InferenceConfiguration,
    /// `additionalModelRequestFields`: the effort setting, when the model
    /// maps it ([`crate::EffortMap::BedrockAnthropic`]).
    pub additional: Option<Document>,
}

/// A JSON value as the SDK's document type.
pub fn to_document(v: &Value) -> Document {
    match v {
        Value::Null => Document::Null,
        Value::Bool(b) => Document::Bool(*b),
        Value::Number(n) => Document::Number(if let Some(u) = n.as_u64() {
            Number::PosInt(u)
        } else if let Some(i) = n.as_i64() {
            Number::NegInt(i)
        } else {
            Number::Float(n.as_f64().unwrap_or(0.0))
        }),
        Value::String(s) => Document::String(s.clone()),
        Value::Array(a) => Document::Array(a.iter().map(to_document).collect()),
        Value::Object(o) => Document::Object(
            o.iter()
                .map(|(k, v)| (k.clone(), to_document(v)))
                .collect::<HashMap<_, _>>(),
        ),
    }
}

fn built<T>(
    r: Result<T, aws_smithy_types::error::operation::BuildError>,
) -> Result<T, ProviderError> {
    r.map_err(|e| ProviderError::BadRequest(format!("bad Bedrock request: {e}")))
}

fn cache_point() -> Result<bt::CachePointBlock, ProviderError> {
    built(
        bt::CachePointBlock::builder()
            .r#type(bt::CachePointType::Default)
            .build(),
    )
}

/// Text stands in for an empty block: Converse refuses blank text.
const EMPTY_TEXT: &str = "(empty)";

fn non_blank(t: &str) -> String {
    if t.trim().is_empty() {
        EMPTY_TEXT.to_string()
    } else {
        t.to_string()
    }
}

/// The refusal for a request whose history holds tool blocks but which
/// sends no tools: Converse refuses tool blocks without a tool
/// configuration, and turning tool output into user text would let it
/// speak as the user.
pub const TOOL_HISTORY_WITHOUT_TOOLS: &str = "this request carries tool calls in its history but no tool definitions; Bedrock needs the tools sent with it";

fn content_block(b: &Block) -> Result<Option<bt::ContentBlock>, ProviderError> {
    Ok(Some(match b {
        // Converse refuses blank text: a blank block is dropped.
        Block::Text(t) if t.trim().is_empty() => return Ok(None),
        Block::Text(t) => bt::ContentBlock::Text(t.clone()),
        Block::ToolUse { id, name, input } => bt::ContentBlock::ToolUse(built(
            bt::ToolUseBlock::builder()
                .tool_use_id(id)
                .name(name)
                .input(to_document(input))
                .build(),
        )?),
        Block::ToolResult {
            tool_use_id,
            content,
            is_error,
        } => bt::ContentBlock::ToolResult(built(
            bt::ToolResultBlock::builder()
                .tool_use_id(tool_use_id)
                .content(bt::ToolResultContentBlock::Text(non_blank(content)))
                .status(if *is_error {
                    bt::ToolResultStatus::Error
                } else {
                    bt::ToolResultStatus::Success
                })
                .build(),
        )?),
        Block::Image(img) => bt::ContentBlock::Image(image_block(img)?),
    }))
}

/// An image as a Converse `image` block: its `format` and raw bytes (the
/// SDK base64-encodes them on the wire).
pub fn image_block(img: &crate::Image) -> Result<bt::ImageBlock, ProviderError> {
    let format = match img.media {
        crate::ImageMedia::Png => bt::ImageFormat::Png,
        crate::ImageMedia::Jpeg => bt::ImageFormat::Jpeg,
        crate::ImageMedia::Gif => bt::ImageFormat::Gif,
        crate::ImageMedia::Webp => bt::ImageFormat::Webp,
    };
    built(
        bt::ImageBlock::builder()
            .format(format)
            .source(bt::ImageSource::Bytes(aws_smithy_types::Blob::new(
                img.data.as_slice().to_vec(),
            )))
            .build(),
    )
}

/// Build the Converse Stream request for `model` from the provider-neutral
/// request: system blocks, messages (text, `toolUse`, `toolResult` with
/// `status: error` for a failed call), tool specs with their JSON schema
/// under `inputSchema.json`, `maxTokens`, and the effort setting through
/// `additionalModelRequestFields`. Cache points go where the Anthropic
/// provider puts its breakpoints (last cached tool, end of L0, end of L1,
/// the final message's breakpoint), at most four, and only for the Claude
/// family ([`crate::BedrockFamily::Claude`]); GPT and Nova requests carry
/// none (GPT on Converse caches implicitly, Nova's caching is not used).
/// A request with tool blocks in its history and no tools is refused
/// ([`TOOL_HISTORY_WITHOUT_TOOLS`]).
pub fn converse_parts(model: &ModelInfo, req: &Request) -> Result<ConverseParts, ProviderError> {
    let claude = model.bedrock_family() == Some(crate::catalog::BedrockFamily::Claude);
    let caching =
        claude && (req.system.iter().any(|s| s.cache) || req.tools.iter().any(|t| t.cache));
    if req.tools.is_empty()
        && req
            .messages
            .iter()
            .flat_map(|m| m.blocks.iter())
            .any(|b| !matches!(b, Block::Text(_)))
    {
        return Err(ProviderError::BadRequest(
            TOOL_HISTORY_WITHOUT_TOOLS.to_string(),
        ));
    }

    let marks = if claude {
        system_breakpoints(&req.system)
    } else {
        Vec::new()
    };
    let mut system = Vec::new();
    for (i, s) in req.system.iter().enumerate() {
        if !s.text.trim().is_empty() {
            system.push(bt::SystemContentBlock::Text(s.text.clone()));
        }
        if marks.contains(&i) && !system.is_empty() {
            system.push(bt::SystemContentBlock::CachePoint(cache_point()?));
        }
    }

    let tool_config = if req.tools.is_empty() {
        None
    } else {
        let boundary = last_cached(&req.tools, |t| t.cache).filter(|_| claude);
        let mut tools = Vec::new();
        for (i, t) in req.tools.iter().enumerate() {
            tools.push(bt::Tool::ToolSpec(built(
                bt::ToolSpecification::builder()
                    .name(&t.name)
                    .description(non_blank(&t.description))
                    .input_schema(bt::ToolInputSchema::Json(to_document(&t.input_schema)))
                    .build(),
            )?));
            if Some(i) == boundary {
                tools.push(bt::Tool::CachePoint(cache_point()?));
            }
        }
        Some(built(
            bt::ToolConfiguration::builder()
                .set_tools(Some(tools))
                .build(),
        )?)
    };

    let mark = message_breakpoint(&req.messages).filter(|_| caching);
    let mut messages = Vec::new();
    for (mi, m) in req.messages.iter().enumerate() {
        let mut content = Vec::new();
        for (bi, b) in m.blocks.iter().enumerate() {
            if let Some(c) = content_block(b)? {
                content.push(c);
            }
            if mark == Some((mi, bi)) && !content.is_empty() {
                content.push(bt::ContentBlock::CachePoint(cache_point()?));
            }
        }
        if content.is_empty() {
            content.push(bt::ContentBlock::Text(EMPTY_TEXT.to_string()));
        }
        messages.push(built(
            bt::Message::builder()
                .role(match m.role {
                    Role::User => bt::ConversationRole::User,
                    Role::Assistant => bt::ConversationRole::Assistant,
                })
                .set_content(Some(content))
                .build(),
        )?);
    }

    let max = model.clamp_output(req.max_output).min(i32::MAX as u32) as i32;
    let inference = bt::InferenceConfiguration::builder()
        .max_tokens(max)
        .build();
    let additional = req
        .effort
        .and_then(|level| model.effort_param(level))
        .map(|(k, v)| {
            let mut o = Map::new();
            o.insert(k.to_string(), v);
            to_document(&Value::Object(o))
        });
    Ok(ConverseParts {
        system,
        messages,
        tool_config,
        inference,
        additional,
    })
}

// ------------------------------------------------------------------ stream

#[derive(Debug)]
enum Partial {
    Text(String),
    Tool {
        id: String,
        name: String,
        json: String,
    },
    /// Blocks the harness does not surface (reasoning, citations).
    Other,
}

/// The harness's stop reason for a Converse `stopReason`: the shared words
/// map as on the Messages API; `guardrail_intervened` and
/// `content_filtered` are a refusal; anything else is kept verbatim.
pub fn stop_reason(s: &str) -> StopReason {
    match s {
        "guardrail_intervened" | "content_filtered" => StopReason::Refusal,
        other => StopReason::from_api(other),
    }
}

fn count(n: i32) -> u32 {
    u32::try_from(n).unwrap_or(0)
}

/// Converse usage as the harness counts it: `input` is the uncached input;
/// cache reads and writes when the response reports them.
pub fn usage_of(u: &bt::TokenUsage) -> Usage {
    Usage {
        input: count(u.input_tokens),
        output: count(u.output_tokens),
        cache_read: u.cache_read_input_tokens.map_or(0, count),
        cache_write: u.cache_write_input_tokens.map_or(0, count),
    }
}

/// Turns Converse Stream events into `StreamEvent`s and a `Response`.
/// Converse sends `messageStop` before `metadata`, so `Done` goes out with
/// the usage in `metadata`, or at the end of the stream when none came.
#[derive(Debug, Default)]
pub struct ConverseAssembler {
    open: BTreeMap<i32, Partial>,
    done: BTreeMap<i32, Block>,
    stop: Option<StopReason>,
    stopped: bool,
    usage: Option<Usage>,
    ids: HashSet<String>,
    text_bytes: usize,
    args_bytes: usize,
}

impl ConverseAssembler {
    /// Process one stream event.
    pub fn handle(
        &mut self,
        ev: bt::ConverseStreamOutput,
        sink: &mut dyn StreamSink,
    ) -> Result<(), ProviderError> {
        use bt::ConverseStreamOutput as E;
        match ev {
            E::ContentBlockStart(e) => {
                let idx = e.content_block_index;
                if self.open.contains_key(&idx) || self.done.contains_key(&idx) {
                    return Err(transport::bad_stream("block started twice"));
                }
                let partial = match e.start {
                    Some(bt::ContentBlockStart::ToolUse(t)) => {
                        // A missing, malformed or repeated id gets one of
                        // ours, so every call pairs with its own result.
                        let id = Some(t.tool_use_id.as_str())
                            .filter(|i| transport::valid_tool_id(i) && !self.ids.contains(*i))
                            .map_or_else(transport::fallback_id, str::to_string);
                        self.ids.insert(id.clone());
                        sink.event(StreamEvent::ToolUseStart {
                            id: id.clone(),
                            name: t.name.clone(),
                        });
                        Partial::Tool {
                            id,
                            name: t.name,
                            json: String::new(),
                        }
                    }
                    _ => Partial::Other,
                };
                self.open.insert(idx, partial);
            }
            E::ContentBlockDelta(e) => {
                let idx = e.content_block_index;
                match e.delta {
                    Some(bt::ContentBlockDelta::Text(s)) => {
                        // Text blocks have no start event: the first delta
                        // opens one.
                        if self.done.contains_key(&idx) {
                            return Err(transport::bad_stream("delta for a finished block"));
                        }
                        let entry = self
                            .open
                            .entry(idx)
                            .or_insert_with(|| Partial::Text(String::new()));
                        if let Partial::Text(t) = entry {
                            self.text_bytes = self.text_bytes.saturating_add(s.len());
                            if self.text_bytes > transport::MAX_TEXT_BYTES {
                                return Err(transport::text_over());
                            }
                            t.push_str(&s);
                            sink.event(StreamEvent::TextDelta(s));
                        }
                    }
                    Some(bt::ContentBlockDelta::ToolUse(d)) => match self.open.get_mut(&idx) {
                        Some(Partial::Tool { id, json, .. }) => {
                            self.args_bytes = self.args_bytes.saturating_add(d.input.len());
                            if self.args_bytes > transport::MAX_TOOL_ARGS_BYTES {
                                return Err(transport::args_over());
                            }
                            json.push_str(&d.input);
                            sink.event(StreamEvent::ToolUseInputDelta {
                                id: id.clone(),
                                partial_json: d.input,
                            });
                        }
                        _ => {
                            return Err(transport::bad_stream(
                                "tool input for a block that was not started",
                            ));
                        }
                    },
                    // Reasoning, citations and future delta kinds.
                    _ => {
                        self.open.entry(idx).or_insert(Partial::Other);
                    }
                }
            }
            E::ContentBlockStop(e) => {
                let idx = e.content_block_index;
                let partial = self.open.remove(&idx).ok_or_else(|| {
                    transport::bad_stream("stop for a block that was not started")
                })?;
                let block = match partial {
                    Partial::Text(t) => Some(Block::Text(t)),
                    Partial::Tool { id, name, json } => {
                        let input = if json.trim().is_empty() {
                            Value::Object(Map::new())
                        } else {
                            // Kept as text for the turn loop's one strict
                            // repair; never run as is.
                            serde_json::from_str(&json).unwrap_or(Value::String(json))
                        };
                        Some(Block::ToolUse { id, name, input })
                    }
                    Partial::Other => None,
                };
                if let Some(b) = block {
                    self.done.insert(idx, b);
                    sink.event(StreamEvent::BlockDone);
                }
            }
            E::MessageStop(e) => {
                self.stop = Some(stop_reason(e.stop_reason.as_str()));
                self.stopped = true;
            }
            E::Metadata(e) => {
                if let Some(u) = e.usage.as_ref() {
                    let usage = usage_of(u);
                    self.usage = Some(usage);
                    sink.event(StreamEvent::Done(usage));
                }
            }
            // messageStart and future event kinds.
            _ => {}
        }
        Ok(())
    }

    /// The assembled response; an error when the stream ended before
    /// `messageStop`. A stream with no usage report is `usage_reported =
    /// false` (zero means unknown, not free).
    pub fn finish(self, sink: &mut dyn StreamSink, model: &str) -> Result<Response, ProviderError> {
        if !self.stopped {
            return Err(transport::bad_stream("stream ended before messageStop"));
        }
        if self.usage.is_none() {
            sink.event(StreamEvent::Done(Usage::default()));
        }
        Ok(Response {
            usage_reported: self.usage.is_some(),
            blocks: self.done.into_values().collect(),
            stop: self.stop.unwrap_or(StopReason::EndTurn),
            usage: self.usage.unwrap_or_default(),
            model: model.to_string(),
        })
    }
}

// ------------------------------------------------------------------ errors

/// AWS's own message, cleaned for a line a person reads: one line, ARNs
/// and account ids masked, key material scrubbed, 200 characters at most.
/// `None` when AWS said nothing. AWS gives different reasons under one
/// code (the model is not enabled, or it is not available for this
/// account), so the line carries this text.
fn aws_text(message: Option<&str>) -> Option<String> {
    let m = message.map(str::trim).filter(|m| !m.is_empty())?;
    let plain = m.split_whitespace().collect::<Vec<_>>().join(" ");
    let masked = mask_account_ids(
        &plain
            .split(' ')
            .map(|w| {
                let core = w.trim_matches(|c: char| !c.is_ascii_alphanumeric());
                if core.starts_with("arn:") {
                    w.replace(core, "[arn]")
                } else {
                    w.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join(" "),
    );
    let ProviderError::BadRequest(clean) =
        transport::scrub_aws_error(ProviderError::BadRequest(masked), &[])
    else {
        return None;
    };
    let clean: String = clean.chars().take(200).collect();
    let clean = clean.trim().to_string();
    (!clean.is_empty()).then_some(clean)
}

/// Every run of exactly 12 digits (an AWS account id), whatever sits
/// beside it, as `[account]`.
fn mask_account_ids(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_ascii_digit() {
            let start = i;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            if i - start == 12 {
                out.push_str("[account]");
            } else {
                out.extend(&chars[start..i]);
            }
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

/// The harness error for a Bedrock error code (`AccessDeniedException`),
/// its message, and the HTTP status when there was one. Throttling is the
/// retryable class 429 is elsewhere; an unavailable or not-ready model is
/// the class 529 is. Access denied says plainly what to do, naming the
/// model and region, because the agreement can read AVAILABLE while the
/// account is still not allowed to call the model.
pub fn classify(
    code: Option<&str>,
    message: Option<&str>,
    status: Option<u16>,
    model: &str,
    region: &str,
) -> ProviderError {
    let said = message
        .map(|m| m.chars().take(500).collect::<String>())
        .filter(|m| !m.trim().is_empty());
    let aws_said = aws_text(message)
        .map(|m| format!(" (AWS said: {m})"))
        .unwrap_or_default();
    let unknown_model = || {
        ProviderError::BadRequest(format!(
            "Bedrock does not know model `{model}` in {region}: check the id with `aws bedrock list-foundation-models --by-provider anthropic --region {region}` and `aws bedrock list-inference-profiles --region {region}`{aws_said}"
        ))
    };
    match code.unwrap_or("") {
        "ThrottlingException" | "TooManyRequestsException" => {
            ProviderError::RateLimited { retry_after: None }
        }
        "ServiceUnavailableException" | "ModelNotReadyException" => ProviderError::Overloaded,
        "InternalServerException" | "ModelStreamErrorException" | "ModelTimeoutException" => {
            ProviderError::Transport(format!(
                "Bedrock {}{aws_said}",
                code.unwrap_or("server error")
            ))
        }
        // AWS's reason goes first: the transcript keeps the front of a long
        // error, and the reason tells "not enabled" from "not available
        // for this account".
        "AccessDeniedException" => ProviderError::BadRequest(match aws_text(message) {
            Some(why) => format!(
                "AWS denied access to model `{model}` in {region}: {why} · enable access to this model in the Bedrock console (Model access) in {region}, or check that your IAM identity may call bedrock:InvokeModelWithResponseStream"
            ),
            None => format!(
                "AWS denied access to model `{model}` in {region}: enable access to this model for your account in the Bedrock console (Model access) in {region}, and check that your IAM identity may call bedrock:InvokeModelWithResponseStream"
            ),
        }),
        "UnrecognizedClientException"
        | "InvalidSignatureException"
        | "ExpiredTokenException"
        | "ExpiredToken"
        | "IncompleteSignature"
        | "MissingAuthenticationToken"
        | "InvalidClientTokenId" => ProviderError::BadRequest(format!(
            "AWS refused the credentials ({}): refresh them (for example `aws sso login`) and start again",
            code.unwrap_or_default()
        )),
        "ResourceNotFoundException" => unknown_model(),
        "ValidationException"
            if said
                .as_deref()
                .is_some_and(|m| m.to_ascii_lowercase().contains("model identifier")) =>
        {
            unknown_model()
        }
        "ValidationException" | "ServiceQuotaExceededException" => {
            ProviderError::BadRequest(said.unwrap_or_else(|| code.unwrap_or_default().to_string()))
        }
        _ => match status {
            Some(429) => ProviderError::RateLimited { retry_after: None },
            Some(403) => classify(Some("AccessDeniedException"), message, None, model, region),
            Some(s) if s >= 500 => ProviderError::Transport(format!("Bedrock HTTP {s}{aws_said}")),
            Some(s) => ProviderError::BadRequest(format!(
                "Bedrock HTTP {s}: {}",
                said.unwrap_or_else(|| code.unwrap_or("error").to_string())
            )),
            None => {
                ProviderError::Transport(format!("Bedrock {}{aws_said}", code.unwrap_or("error")))
            }
        },
    }
}

/// The harness error for an SDK error: a service error by its code; a
/// timeout or a dropped connection is a retryable transport error; a
/// request that could not be built or signed (no credentials, a refused
/// host) is not retried.
fn sdk_error<E, R>(
    e: &SdkError<E, R>,
    variant: fn(&E) -> Option<&'static str>,
    model: &str,
    region: &str,
) -> ProviderError
where
    E: ProvideErrorMetadata + std::error::Error + 'static,
    R: fmt::Debug + 'static,
{
    let text = || aws_smithy_types::error::display::DisplayErrorContext(e).to_string();
    match e {
        SdkError::ServiceError(ctx) => {
            let err = ctx.err();
            // An in-stream exception carries no code in its metadata: the
            // variant names it.
            let code = err.code().or_else(|| variant(err));
            classify(code, err.message(), status_of(ctx.raw()), model, region)
        }
        SdkError::TimeoutError(_) => {
            ProviderError::Transport(format!("no answer from Bedrock in time: {}", text()))
        }
        SdkError::DispatchFailure(d) if d.is_io() || d.is_timeout() => {
            ProviderError::Transport(format!("could not reach Bedrock: {}", text()))
        }
        SdkError::ResponseError(_) => {
            ProviderError::Transport(format!("bad response from Bedrock: {}", text()))
        }
        _ => ProviderError::BadRequest(format!("Bedrock request not sent: {}", text())),
    }
}

/// The code of a Converse Stream call error, by its variant.
fn call_code(e: &br::operation::converse_stream::ConverseStreamError) -> Option<&'static str> {
    use br::operation::converse_stream::ConverseStreamError as C;
    Some(match e {
        C::AccessDeniedException(_) => "AccessDeniedException",
        C::ThrottlingException(_) => "ThrottlingException",
        C::ServiceUnavailableException(_) => "ServiceUnavailableException",
        C::ModelNotReadyException(_) => "ModelNotReadyException",
        C::InternalServerException(_) => "InternalServerException",
        C::ModelStreamErrorException(_) => "ModelStreamErrorException",
        C::ModelTimeoutException(_) => "ModelTimeoutException",
        C::ModelErrorException(_) => "ModelErrorException",
        C::ValidationException(_) => "ValidationException",
        C::ResourceNotFoundException(_) => "ResourceNotFoundException",
        _ => return None,
    })
}

/// The code of an exception inside the stream, by its variant.
fn stream_code(e: &bt::error::ConverseStreamOutputError) -> Option<&'static str> {
    use bt::error::ConverseStreamOutputError as S;
    Some(match e {
        S::ThrottlingException(_) => "ThrottlingException",
        S::ServiceUnavailableException(_) => "ServiceUnavailableException",
        S::InternalServerException(_) => "InternalServerException",
        S::ModelStreamErrorException(_) => "ModelStreamErrorException",
        S::ValidationException(_) => "ValidationException",
        _ => return None,
    })
}

/// The HTTP status of a raw response, when the raw type is one.
fn status_of<R: 'static>(raw: &R) -> Option<u16> {
    let any: &dyn std::any::Any = raw as &dyn std::any::Any;
    any.downcast_ref::<aws_smithy_runtime_api::http::Response>()
        .map(|r| r.status().as_u16())
}

// ---------------------------------------------------------------- provider

/// The Bedrock provider for one model.
#[derive(Debug, Clone)]
pub struct BedrockProvider {
    client: br::Client,
    cfg: BedrockConfig,
    model: ModelInfo,
    retry: RetryPolicy,
    read_timeout: Duration,
    deadline: Option<Duration>,
    source: Arc<Mutex<Option<String>>>,
}

impl BedrockProvider {
    /// The provider over the AWS credential chain and GovRun's HTTPS
    /// client, every request pinned.
    pub fn new(cfg: BedrockConfig, model: ModelInfo) -> Result<Self, ProviderError> {
        let http = https_client();
        let pinned = SharedHttpClient::new(PinnedClient {
            inner: http,
            gate: Arc::new(gate(&cfg)),
        });
        let creds = aws_chain(pinned.clone(), &cfg.region, cfg.imds);
        Self::build(cfg, model, pinned, creds)
    }

    /// The provider with its HTTP client and credentials given (tests,
    /// replay). The pin still wraps `http`.
    pub fn with_parts(
        cfg: BedrockConfig,
        model: ModelInfo,
        http: SharedHttpClient,
        credentials: SharedCredentialsProvider,
    ) -> Result<Self, ProviderError> {
        let pinned = SharedHttpClient::new(PinnedClient {
            inner: http,
            gate: Arc::new(gate(&cfg)),
        });
        Self::build(cfg, model, pinned, credentials)
    }

    fn build(
        cfg: BedrockConfig,
        model: ModelInfo,
        http: SharedHttpClient,
        credentials: SharedCredentialsProvider,
    ) -> Result<Self, ProviderError> {
        if model.api != ProviderKind::Bedrock {
            return Err(ProviderError::BadRequest(format!(
                "model `{}` is not served by Bedrock",
                model.id
            )));
        }
        let source = Arc::new(Mutex::new(None));
        let noting = SharedCredentialsProvider::new(SourceNoting {
            inner: credentials,
            profile: cfg.profile.clone(),
            source: source.clone(),
        });
        let conf = br::Config::builder()
            .behavior_version(BehaviorVersion::latest())
            .region(Region::new(cfg.region.clone()))
            .endpoint_url(cfg.endpoint_url.clone())
            .credentials_provider(noting)
            .http_client(http)
            // GovRun retries (and never once output has started).
            .retry_config(RetryConfig::disabled())
            .timeout_config(timeouts(READ_TIMEOUT))
            // The per-event read timeout below covers a stalled stream.
            .stalled_stream_protection(StalledStreamProtectionConfig::disabled())
            .build();
        Ok(Self {
            client: br::Client::from_conf(conf),
            cfg,
            model: model.on_wire(ProviderKind::Bedrock),
            retry: RetryPolicy::default(),
            read_timeout: READ_TIMEOUT,
            deadline: None,
            source,
        })
    }

    pub fn with_retry(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    /// Override the read timeout (the response and each stream event):
    /// GovRun's own and the SDK's, so neither outlasts the other.
    pub fn with_read_timeout(mut self, t: Duration) -> Self {
        self.read_timeout = t;
        let conf = self
            .client
            .config()
            .to_builder()
            .timeout_config(timeouts(t))
            .build();
        self.client = br::Client::from_conf(conf);
        self
    }

    /// The read timeout the SDK client was built with.
    pub fn sdk_read_timeout(&self) -> Option<Duration> {
        self.client
            .config()
            .timeout_config()
            .and_then(|t| t.read_timeout())
    }

    /// Override the whole call's ceiling ([`crate::call_deadline`]).
    pub fn with_deadline(mut self, d: Duration) -> Self {
        self.deadline = Some(d);
        self
    }

    /// The connection settings in use.
    pub fn config(&self) -> &BedrockConfig {
        &self.cfg
    }

    /// Where the last credentials came from (`env`, `sso`, `role`,
    /// `profile:<name>`, ...), once a call has resolved them.
    pub fn credential_source(&self) -> Option<String> {
        self.source.lock().ok().and_then(|s| s.clone())
    }

    /// The error with every credential the environment holds, and every
    /// AWS credential pattern, removed.
    fn scrub(&self, e: ProviderError) -> ProviderError {
        let secret = std::env::var("AWS_SECRET_ACCESS_KEY").unwrap_or_default();
        let token = std::env::var("AWS_SESSION_TOKEN").unwrap_or_default();
        transport::scrub_aws_error(e, &[secret.as_str(), token.as_str()])
    }

    async fn attempt(
        &self,
        parts: &ConverseParts,
        sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        let (model, region) = (self.model.id.as_str(), self.cfg.region.as_str());
        let send = self
            .client
            .converse_stream()
            .model_id(model)
            .set_system((!parts.system.is_empty()).then(|| parts.system.clone()))
            .set_messages(Some(parts.messages.clone()))
            .set_tool_config(parts.tool_config.clone())
            .inference_config(parts.inference.clone())
            .set_additional_model_request_fields(parts.additional.clone())
            .send();
        let out = tokio::time::timeout(self.read_timeout, send)
            .await
            .map_err(|_| transport::timed_out(self.read_timeout))?
            .map_err(|e| sdk_error(&e, call_code, model, region))?;
        let mut stream = out.stream;
        let mut asm = ConverseAssembler::default();
        let streamed: Result<(), ProviderError> = async {
            loop {
                match tokio::time::timeout(self.read_timeout, stream.recv()).await {
                    Err(_) => return Err(transport::timed_out(self.read_timeout)),
                    Ok(Err(e)) => return Err(sdk_error(&e, stream_code, model, region)),
                    Ok(Ok(None)) => return Ok(()),
                    Ok(Ok(Some(ev))) => asm.handle(ev, sink)?,
                }
            }
        }
        .await;
        // The stream opened (the invocation is counted) and then failed.
        if let Err(e) = streamed {
            sink.attempt_failed();
            return Err(e);
        }
        asm.finish(sink, model)
    }
}

/// The SDK's timeouts: GovRun's connect timeout and `read`.
fn timeouts(read: Duration) -> TimeoutConfig {
    TimeoutConfig::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(read)
        .build()
}

fn gate(cfg: &BedrockConfig) -> EgressGate {
    EgressGate {
        region: cfg.region.clone(),
        sso_region: cfg.sso_region.clone(),
        imds: cfg.imds,
        allow: cfg.allow.clone(),
        endpoint_host: cfg.host(),
    }
}

#[async_trait::async_trait]
impl Provider for BedrockProvider {
    fn model(&self) -> &ModelInfo {
        &self.model
    }

    async fn complete(
        &self,
        req: &Request,
        sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        let limit = transport::call_deadline(self.deadline.or(req.deadline), req.max_output);
        transport::within_deadline(limit, async move {
            let parts = converse_parts(&self.model, req)?;
            let mut attempt = 0;
            loop {
                let mut counted = transport::Counting {
                    inner: &mut *sink,
                    n: 0,
                };
                let result = self
                    .attempt(&parts, &mut counted)
                    .await
                    .map_err(|e| self.scrub(e));
                // A retry after events reached the sink would replay them.
                let emitted = counted.n > 0;
                match result {
                    Ok(r) => return Ok(r),
                    Err(e)
                        if transport::retryable(&e)
                            && !emitted
                            && attempt < self.retry.max_retries =>
                    {
                        let wait = transport::backoff(&self.retry, attempt, None);
                        // Throttling's wait is said on the state line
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

    fn audit_route(&self) -> Option<String> {
        Some(format!(
            "region {}, credentials {}",
            self.cfg.region,
            self.credential_source()
                .unwrap_or_else(|| "not resolved yet".to_string())
        ))
    }
}

// ----------------------------------------------------------- control plane

/// Signed GET calls to the Bedrock control plane (`bedrock.<region>.
/// amazonaws.com`): the availability check at pick time and the account's
/// model list for `govrun models --live`. Read-only. Its host is pinned for
/// these calls only ([`crate::pin::check_bedrock_control_endpoint`]); the
/// model call's gate never allows it, and the credential handshake still
/// goes through the runtime's pinned client. Redirects are not followed.
#[derive(Debug, Clone)]
pub struct ControlPlane {
    region: String,
    endpoint_url: String,
    credentials: SharedCredentialsProvider,
    http: reqwest::Client,
}

/// A model id as one URI path segment (`:` is `%3A`), as the AWS SDKs send it.
fn path_segment(id: &str) -> String {
    id.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

impl ControlPlane {
    /// The control plane for `cfg`'s region at its computed host, or at
    /// `endpoint_override` (`AWS_ENDPOINT_URL_BEDROCK`) when the pin allows
    /// it, with `cfg`'s credential chain.
    pub fn new(
        cfg: &BedrockConfig,
        endpoint_override: Option<String>,
    ) -> Result<Self, ProviderError> {
        let pinned = SharedHttpClient::new(PinnedClient {
            inner: https_client(),
            gate: Arc::new(gate(cfg)),
        });
        let creds = aws_chain(pinned, &cfg.region, cfg.imds);
        Self::with_credentials(cfg, endpoint_override, creds)
    }

    /// [`ControlPlane::new`] with the credentials given (tests).
    pub fn with_credentials(
        cfg: &BedrockConfig,
        endpoint_override: Option<String>,
        credentials: SharedCredentialsProvider,
    ) -> Result<Self, ProviderError> {
        let Some(host) = crate::pin::bedrock_control_host(&cfg.region) else {
            return Err(ProviderError::BadRequest(format!(
                "AWS region `{}` is not a region name",
                crate::pin::shown_url(&cfg.region)
            )));
        };
        let endpoint_url = endpoint_override
            .map(|u| u.trim().trim_end_matches('/').to_string())
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| format!("https://{host}"));
        crate::pin::check_bedrock_control_endpoint(&endpoint_url, &cfg.region, &cfg.allow)?;
        let http = crate::pin::proxy_rule(reqwest::Client::builder(), &endpoint_url)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(crate::access::ACCESS_CHECK_TIMEOUT)
            .timeout(LIST_TIMEOUT)
            .build()
            .map_err(|e| ProviderError::BadRequest(format!("control-plane client: {e}")))?;
        Ok(Self {
            region: cfg.region.clone(),
            endpoint_url,
            credentials,
            http,
        })
    }

    /// The endpoint the pin checked.
    pub fn endpoint_url(&self) -> &str {
        &self.endpoint_url
    }

    /// The region every call is signed for.
    pub fn region(&self) -> &str {
        &self.region
    }

    /// One signed GET of `path` (with its query): the status, the
    /// `x-amzn-ErrorType` header and the body (at most 1 MiB).
    async fn get(&self, path: &str) -> Result<(u16, String, String), ProviderError> {
        use aws_sigv4::http_request::{SignableBody, SignableRequest, SigningSettings, sign};
        let creds = self
            .credentials
            .provide_credentials()
            .await
            .map_err(|e| control_error(format!("AWS credentials: {e}")))?;
        let identity: aws_smithy_runtime_api::client::identity::Identity = creds.into();
        let url = format!("{}{path}", self.endpoint_url);
        let failed = |e: &dyn std::fmt::Display| {
            ProviderError::BadRequest(format!("control-plane request not signed: {e}"))
        };
        let v4 = aws_sigv4::sign::v4::SigningParams::builder()
            .identity(&identity)
            .region(&self.region)
            .name("bedrock")
            .time(std::time::SystemTime::now())
            .settings(SigningSettings::default())
            .build()
            .map_err(|e| failed(&e))?
            .into();
        let signable = SignableRequest::new(
            "GET",
            url.as_str(),
            std::iter::empty(),
            SignableBody::Bytes(&[]),
        )
        .map_err(|e| failed(&e))?;
        let (instructions, _) = sign(signable, &v4).map_err(|e| failed(&e))?.into_parts();
        let mut req = self.http.get(&url);
        for (k, v) in instructions.headers() {
            if !k.eq_ignore_ascii_case("host") {
                req = req.header(k, v);
            }
        }
        let resp = req
            .send()
            .await
            .map_err(|e| control_error(format!("Bedrock control plane: {e}")))?;
        let status = resp.status().as_u16();
        let error_type = resp
            .headers()
            .get("x-amzn-errortype")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let body = resp
            .text()
            .await
            .map_err(|e| control_error(format!("Bedrock control plane: {e}")))?;
        let body = body.chars().take(1 << 20).collect();
        Ok((status, error_type, body))
    }

    /// `GetFoundationModelAvailability` for `id`'s base model (a profile id
    /// asks for the model it routes to), within
    /// [`crate::access::ACCESS_CHECK_TIMEOUT`], credentials included.
    pub async fn availability(&self, id: &str) -> crate::access::Access {
        use crate::access::{ACCESS_CHECK_TIMEOUT, Access, access_of};
        let base = crate::catalog::bedrock_base_id(id);
        let path = format!("/foundation-model-availability/{}", path_segment(base));
        match tokio::time::timeout(ACCESS_CHECK_TIMEOUT, self.get(&path)).await {
            Ok(Ok((status, error_type, body))) => {
                access_of(status, &error_type, &body, id, &self.region)
            }
            Ok(Err(e)) => Access::Unknown(e.to_string()),
            Err(_) => Access::Unknown("the access check took longer than 2 s".to_string()),
        }
    }

    /// `ListFoundationModels` for text output: the answer as JSON.
    pub async fn foundation_models(&self) -> Result<Value, ProviderError> {
        let (status, error_type, body) =
            self.get("/foundation-models?byOutputModality=TEXT").await?;
        if status != 200 {
            // The status and AWS's error code only: the body can name the
            // caller (an assumed-role session name is often an email).
            return Err(control_error(format!(
                "ListFoundationModels answered {status}{}",
                error_code(&error_type)
                    .map(|c| format!(" ({c})"))
                    .unwrap_or_default()
            )));
        }
        serde_json::from_str(&body)
            .map_err(|e| ProviderError::BadRequest(format!("ListFoundationModels: {e}")))
    }

    /// The account's models GovRun runs ([`crate::access::live_candidates`]),
    /// each with its availability (checked four at a time).
    pub async fn live(&self) -> Result<Vec<crate::access::LiveModel>, ProviderError> {
        use futures_util::StreamExt;
        let answer = self.foundation_models().await?;
        let found = crate::access::live_candidates(&answer);
        let checked: Vec<crate::access::LiveModel> = futures_util::stream::iter(found)
            .map(|(vendor, id)| async move {
                let access = self.availability(&id).await;
                crate::access::LiveModel { id, vendor, access }
            })
            .buffered(4)
            .collect()
            .await;
        Ok(checked)
    }
}

/// The error code of an `x-amzn-ErrorType` header (`AccessDeniedException`),
/// without the URL AWS may add after a colon; `None` when it is not a plain
/// word.
fn error_code(header: &str) -> Option<String> {
    let code = header.split(':').next().unwrap_or("").trim();
    (!code.is_empty() && code.len() <= 64 && code.bytes().all(|b| b.is_ascii_alphanumeric()))
        .then(|| code.to_string())
}

/// A control-plane failure as an error, with every credential the
/// environment holds, every AWS credential pattern and account ids removed.
fn control_error(m: String) -> ProviderError {
    let secret = std::env::var("AWS_SECRET_ACCESS_KEY").unwrap_or_default();
    let token = std::env::var("AWS_SESSION_TOKEN").unwrap_or_default();
    transport::scrub_aws_error(
        ProviderError::BadRequest(mask_account_ids(&m)),
        &[secret.as_str(), token.as_str()],
    )
}

/// The cap on a whole control-plane list call.
const LIST_TIMEOUT: Duration = Duration::from_secs(10);

/// An offline HTTP client for tests and replays: answers each request with
/// the next recorded response and keeps what was sent. No socket. It is in
/// the feature build only so integration tests (and the eval tooling) can
/// reach it; it is not part of the provider's API and nothing in GovRun
/// constructs it outside tests.
#[doc(hidden)]
pub mod replay {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use aws_smithy_runtime_api::client::http::{
        HttpClient, HttpConnector, HttpConnectorFuture, HttpConnectorSettings, SharedHttpConnector,
    };
    use aws_smithy_runtime_api::client::orchestrator::{HttpRequest, HttpResponse};
    use aws_smithy_runtime_api::client::result::ConnectorError;
    use aws_smithy_runtime_api::client::runtime_components::RuntimeComponents;

    /// One request as it left the SDK.
    #[derive(Debug, Clone)]
    pub struct Sent {
        pub uri: String,
        pub headers: Vec<(String, String)>,
        pub body: Vec<u8>,
    }

    impl Sent {
        /// The first header named `name` (any case).
        pub fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        }
    }

    #[derive(Debug, Default)]
    struct State {
        answers: Mutex<VecDeque<HttpResponse>>,
        sent: Mutex<Vec<Sent>>,
    }

    /// The replay client. Clones share their answers and their record.
    #[derive(Debug, Clone, Default)]
    pub struct Replay(Arc<State>);

    impl Replay {
        /// A client that answers with `answers`, in order.
        pub fn new(answers: Vec<HttpResponse>) -> Self {
            let r = Self::default();
            if let Ok(mut a) = r.0.answers.lock() {
                a.extend(answers);
            }
            r
        }

        /// Every request sent so far.
        pub fn sent(&self) -> Vec<Sent> {
            self.0.sent.lock().map(|s| s.clone()).unwrap_or_default()
        }
    }

    impl HttpConnector for Replay {
        fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
            let sent = Sent {
                uri: request.uri().to_string(),
                headers: request
                    .headers()
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
                body: request.body().bytes().unwrap_or_default().to_vec(),
            };
            if let Ok(mut s) = self.0.sent.lock() {
                s.push(sent);
            }
            let next = self.0.answers.lock().ok().and_then(|mut a| a.pop_front());
            HttpConnectorFuture::ready(
                next.ok_or_else(|| ConnectorError::other("replay: no answer left".into(), None)),
            )
        }
    }

    impl HttpClient for Replay {
        fn http_connector(
            &self,
            _settings: &HttpConnectorSettings,
            _components: &RuntimeComponents,
        ) -> SharedHttpConnector {
            SharedHttpConnector::new(self.clone())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::replay::Replay;
    use super::*;
    use aws_smithy_types::body::SdkBody;

    /// The metadata service address, built so no command line carries it.
    fn metadata_host() -> String {
        [169, 254, 169, 254].map(|n: u8| n.to_string()).join(".")
    }

    fn request_to(uri: &str) -> HttpRequest {
        let mut r = HttpRequest::new(SdkBody::empty());
        r.set_uri(uri).unwrap();
        r
    }

    fn ok() -> aws_smithy_runtime_api::client::orchestrator::HttpResponse {
        aws_smithy_runtime_api::client::orchestrator::HttpResponse::new(
            aws_smithy_runtime_api::http::StatusCode::try_from(200).unwrap(),
            SdkBody::empty(),
        )
    }

    /// The control-plane host joins the pinned hosts for the availability
    /// check only: the model call's gate (and the credential handshake's)
    /// refuses it, the control plane's own pin takes it, and the control
    /// plane's pin refuses the runtime host and any other.
    #[tokio::test]
    async fn the_control_plane_host_is_pinned_only_for_the_availability_call() {
        let control = "bedrock.us-east-1.amazonaws.com";
        let cfg =
            BedrockConfig::new("us-east-1", None, None, false, UserEgressAllow::none()).unwrap();
        // The model call: its gate never lets the control host through.
        assert!(!gate(&cfg).allows(control));
        assert!(!crate::pin::bedrock_request_allowed(
            control,
            "us-east-1",
            None,
            false,
            &UserEgressAllow::none()
        ));
        let replay = Replay::new(vec![ok()]);
        let conn = PinnedConnector {
            inner: SharedHttpConnector::new(replay.clone()),
            gate: Arc::new(gate(&cfg)),
        };
        let e = conn
            .call(request_to(&format!(
                "https://{control}/foundation-model-availability/x"
            )))
            .await
            .unwrap_err();
        assert!(format!("{e:?}").contains("egress pin"), "{e:?}");
        assert!(replay.sent().is_empty());
        // The availability check: its computed host, pinned.
        let creds =
            SharedCredentialsProvider::new(Credentials::new("AKIDTEST", "s", None, None, "t"));
        let cp = ControlPlane::with_credentials(&cfg, None, creds.clone()).unwrap();
        assert_eq!(cp.endpoint_url(), format!("https://{control}"));
        // Its pin: the runtime host, another region's, plain http and an
        // outside host are refused before any request.
        for refused in [
            "https://bedrock-runtime.us-east-1.amazonaws.com",
            "https://bedrock.us-west-2.amazonaws.com",
            "http://bedrock.us-east-1.amazonaws.com",
            "https://evil.example",
        ] {
            assert!(
                ControlPlane::with_credentials(&cfg, Some(refused.into()), creds.clone()).is_err(),
                "{refused}"
            );
        }
        // Loopback (the evals' fake) and a host the user allowed pass.
        assert!(
            ControlPlane::with_credentials(&cfg, Some("http://127.0.0.1:9".into()), creds.clone())
                .is_ok()
        );
        let allowed = BedrockConfig::new(
            "us-east-1",
            None,
            None,
            false,
            UserEgressAllow::from_config(
                &govrun_core::Config::from_toml_str("[egress]\nallow = [\"vpce.example\"]\n")
                    .unwrap(),
            ),
        )
        .unwrap();
        assert!(
            ControlPlane::with_credentials(&allowed, Some("https://vpce.example".into()), creds)
                .is_ok()
        );
        assert_eq!(
            path_segment("amazon.nova-pro-v1:0"),
            "amazon.nova-pro-v1%3A0"
        );
    }

    /// The pin at request time: the credential handshake for the region
    /// passes, a request anywhere else is refused before the inner client
    /// sees it, and the instance metadata service only when it is on.
    #[tokio::test]
    async fn every_request_the_sdk_sends_is_checked_before_it_leaves() {
        let replay = Replay::new(vec![ok(), ok()]);
        let cfg =
            BedrockConfig::new("us-east-1", None, None, false, UserEgressAllow::none()).unwrap();
        let conn = PinnedConnector {
            inner: SharedHttpConnector::new(replay.clone()),
            gate: Arc::new(gate(&cfg)),
        };
        let metadata = format!("http://{}/token", metadata_host());
        for refused in [
            "https://sts.us-west-2.amazonaws.com/",
            "https://evil.example/model/x/converse-stream",
            metadata.as_str(),
            "https://bedrock-runtime.us-west-2.amazonaws.com/",
        ] {
            let e = conn.call(request_to(refused)).await.unwrap_err();
            assert!(format!("{e:?}").contains("egress pin"), "{refused}: {e:?}");
        }
        assert_eq!(replay.sent().len(), 0, "nothing left the machine");
        conn.call(request_to("https://sts.us-east-1.amazonaws.com/"))
            .await
            .unwrap();
        conn.call(request_to(
            "https://bedrock-runtime.us-east-1.amazonaws.com/model/x/converse-stream",
        ))
        .await
        .unwrap();
        assert_eq!(replay.sent().len(), 2);

        let on =
            BedrockConfig::new("us-east-1", None, None, true, UserEgressAllow::none()).unwrap();
        assert!(gate(&on).allows(&metadata_host()));
        assert!(!gate(&cfg).allows(&metadata_host()));
    }
}
