use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::engine::EngineId;
use crate::error::{Error, Result};

/// govrun's local configuration.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub default_model: Option<String>,
    pub default_engine: Option<EngineId>,
    #[serde(default)]
    pub app: AppConfig,
    /// `[sensors]`: the user's override of the repository policy's
    /// `[sensors]` (each key set here wins).
    #[serde(default, skip_serializing_if = "SensorsConfig::is_empty")]
    pub sensors: SensorsConfig,
    /// `[ollama]`: local model settings.
    #[serde(default, skip_serializing_if = "OllamaSettings::is_unset")]
    pub ollama: OllamaSettings,
    /// `[bedrock]`: the Amazon Bedrock provider (`region`, `imds`).
    #[serde(default, skip_serializing_if = "BedrockSettings::is_unset")]
    pub bedrock: BedrockSettings,
    /// `[egress]`: hosts the user lets a provider key reach beyond the
    /// catalog's own host and loopback. Only this user config can widen
    /// that; a repository's policy file cannot.
    #[serde(default, skip_serializing_if = "UserEgress::is_unset")]
    pub egress: UserEgress,
    /// `[floor] acknowledged`: Ask-tier safety floor categories the user
    /// lets through to the normal gate in every repository. A
    /// repository's own list applies only once the user confirms it
    /// for that repository (`/egress confirm`).
    #[serde(default, skip_serializing_if = "UserFloor::is_unset")]
    pub floor: UserFloor,
    /// `[workspace]`: folders outside the workspace the agent may read.
    /// Only this user config can add them; a repository's policy cannot.
    #[serde(default, skip_serializing_if = "WorkspaceAccess::is_unset")]
    pub workspace: WorkspaceAccess,
    /// `[[hooks]]`: the user's hooks (see [`crate::ext`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hooks: Vec<crate::ext::HookDef>,
    /// `[mcp.<name>]`: the user's MCP servers.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub mcp: std::collections::BTreeMap<String, crate::ext::McpDef>,
    /// `[ui]`: screen settings (`mouse = false` leaves the mouse to the
    /// terminal).
    #[serde(default, skip_serializing_if = "UiSettings::is_unset")]
    pub ui: UiSettings,
    /// `[extensions] approved`: hashes of approved repository extensions.
    #[serde(default, skip_serializing_if = "crate::ext::Approvals::is_unset")]
    pub extensions: crate::ext::Approvals,
    /// `[search]`: which web search the `search` tool uses. Only this
    /// user config sets it; a repository's policy cannot.
    #[serde(default, skip_serializing_if = "SearchConfig::is_unset")]
    pub search: SearchConfig,
    /// `[web]`: whether `fetch` asks before a new site. Only this user
    /// config sets it; a repository's policy cannot.
    #[serde(default, skip_serializing_if = "WebConfig::is_unset")]
    pub web: WebConfig,
    /// `[checkpoints]`: the largest file the edit and write tools keep a
    /// pre-image of (and so change). A repository policy may only lower it.
    #[serde(default, skip_serializing_if = "CheckpointsConfig::is_unset")]
    pub checkpoints: CheckpointsConfig,
    /// `[budget]`: the spend limits (see [`crate::budget`]). A repository
    /// policy may tighten them, never loosen them.
    #[serde(default, skip_serializing_if = "BudgetConfig::is_unset")]
    pub budget: BudgetConfig,
    /// `[context]`: auto compaction (`auto_compact`, `soft_cap_pct`). Only
    /// this user config sets it; a repository's policy has its own
    /// `[model] soft_cap_pct`.
    #[serde(default, skip_serializing_if = "ContextConfig::is_unset")]
    pub context: ContextConfig,
    /// `[limits]`: waiting out a provider's usage limit (see
    /// [`crate::limits`]).
    #[serde(default, skip_serializing_if = "crate::limits::LimitsConfig::is_unset")]
    pub limits: crate::limits::LimitsConfig,
    /// `[remote]`: answering asks from another device (see
    /// [`crate::remote`]). Only this user config sets it; a repository's
    /// policy cannot.
    #[serde(default, skip_serializing_if = "crate::remote::RemoteConfig::is_unset")]
    pub remote: crate::remote::RemoteConfig,
    /// `[models."<id>"]`: the user's corrections to a catalog model's
    /// prices (`/model cost update`) and its endpoint. Only this user
    /// config sets them; a repository's policy can set neither a price nor
    /// a base URL.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub models: std::collections::BTreeMap<String, ModelOverride>,
    /// `[images]`: attachments and image reads (`enabled`, `per_turn`,
    /// `per_session`). Only this user config sets it.
    #[serde(default, skip_serializing_if = "ImagesConfig::is_unset")]
    pub images: ImagesConfig,
    /// `[learning]`: the proactive rating line (`rating = "off"`, `every =
    /// N`). Only this user config sets it; a repository's policy has no
    /// learning keys.
    #[serde(default, skip_serializing_if = "LearningConfig::is_unset")]
    pub learning: LearningConfig,
    /// `[notify]`: the bell and the desktop notification when a turn ends
    /// or an approval waits (`bell`, `desktop`, `after_seconds`). Only
    /// this user config sets it.
    #[serde(default, skip_serializing_if = "NotifyConfig::is_unset")]
    pub notify: NotifyConfig,
    /// `[gate] auto_approve`: auto-approve in every repository whose
    /// policy does not set it (`govrun config auto on|off`); unset is on.
    #[serde(default, skip_serializing_if = "GateConfig::is_unset")]
    pub gate: GateConfig,
    /// `[voice]`: speech to text in the harness (`enabled`, `mode`,
    /// `auto_submit`). Only this user config sets it.
    #[serde(default, skip_serializing_if = "VoiceConfig::is_unset")]
    pub voice: VoiceConfig,
    /// `[prices]`: where `govrun prices check` reads the published price
    /// file (`url`) and whether it may check on its own (`refresh`). Only
    /// this user config sets it; a repository's policy cannot.
    #[serde(default, skip_serializing_if = "PricesConfig::is_unset")]
    pub prices: PricesConfig,
}

/// `[prices] refresh`: `off` (the default: prices are read only when the
/// user runs the command) or `weekly`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PriceRefresh {
    #[default]
    Off,
    /// Parsed, not acted on yet: nothing checks on its own in this build.
    Weekly,
}

/// `[prices]` in the user config.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct PricesConfig {
    /// Replaces the built-in address of the price file (https only; the
    /// command checks it before any request).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub refresh: PriceRefresh,
}

impl PricesConfig {
    fn is_unset(&self) -> bool {
        *self == PricesConfig::default()
    }
}

/// The user's `[prices]` from the config text; the defaults when it is
/// unset or does not read. Only the `[prices]` table is read.
pub fn prices_from(text: &str) -> PricesConfig {
    #[derive(Deserialize, Default)]
    struct Only {
        #[serde(default)]
        prices: PricesConfig,
    }
    let Some(p) = text
        .parse::<toml::Table>()
        .ok()
        .and_then(|t| t.get("prices").cloned())
    else {
        return PricesConfig::default();
    };
    let mut only = toml::Table::new();
    only.insert("prices".to_string(), p);
    toml::Value::Table(only)
        .try_into::<Only>()
        .map(|o| o.prices)
        .unwrap_or_default()
}

/// `[voice]` in the user config (unset: off, hold mode, never sent on its
/// own).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct VoiceConfig {
    /// `/voice` turned it on.
    pub enabled: bool,
    /// `"hold"` (the default: hold Space to talk) or `"tap"` (Space
    /// starts, Space again stops and sends).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// Hold mode: send what was said on its own when it has three words
    /// or more, instead of waiting for Enter.
    pub auto_submit: bool,
}

impl VoiceConfig {
    fn is_unset(&self) -> bool {
        *self == VoiceConfig::default()
    }

    /// Tap mode (`mode = "tap"`); anything else is hold.
    pub fn tap(&self) -> bool {
        self.mode
            .as_deref()
            .is_some_and(|m| m.trim().eq_ignore_ascii_case("tap"))
    }
}

/// The user's `[voice]` from the config text; the defaults (off) when it
/// is unset or does not read. Only the `[voice]` table is read.
pub fn voice_from(text: &str) -> VoiceConfig {
    #[derive(Deserialize, Default)]
    struct Only {
        #[serde(default)]
        voice: VoiceConfig,
    }
    let Ok(table) = text.parse::<toml::Table>() else {
        return VoiceConfig::default();
    };
    let Some(v) = table.get("voice") else {
        return VoiceConfig::default();
    };
    let mut only = toml::Table::new();
    only.insert("voice".to_string(), v.clone());
    toml::from_str::<Only>(&only.to_string())
        .map(|o| o.voice)
        .unwrap_or_default()
}

/// `[gate]` in the user config.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct GateConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_approve: Option<bool>,
}

impl GateConfig {
    fn is_unset(&self) -> bool {
        self.auto_approve.is_none()
    }
}

/// The user's `[gate] auto_approve` from the config text; `None` when it
/// is unset or the text does not read. Only that key is read.
pub fn auto_approve_from(text: &str) -> Option<bool> {
    text.parse::<toml::Table>()
        .ok()?
        .get("gate")?
        .get("auto_approve")?
        .as_bool()
}

/// [`auto_approve_from`] for the user's config file.
pub fn user_auto_approve() -> Option<bool> {
    let text = Config::path().and_then(|p| std::fs::read_to_string(p).ok())?;
    auto_approve_from(&text)
}

/// The default `[notify] after_seconds`: a shorter turn ends silently.
pub const NOTIFY_AFTER_SECONDS: u32 = 10;

/// `[notify]` in the user config (unset keys: the bell and the desktop
/// notification on, after 10 seconds).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct NotifyConfig {
    /// The terminal bell.
    pub bell: bool,
    /// The desktop notification (macOS and Linux).
    pub desktop: bool,
    /// A turn shorter than this many seconds is silent; 0 rings every turn.
    pub after_seconds: u32,
}

impl Default for NotifyConfig {
    fn default() -> Self {
        NotifyConfig {
            bell: true,
            desktop: true,
            after_seconds: NOTIFY_AFTER_SECONDS,
        }
    }
}

impl NotifyConfig {
    fn is_unset(&self) -> bool {
        *self == NotifyConfig::default()
    }
}

/// The user's `[notify]` from the config text; the defaults when it is
/// unset or does not read. Only the `[notify]` table is read: another
/// table's error is not this one's.
pub fn notify_from(text: &str) -> NotifyConfig {
    #[derive(Deserialize, Default)]
    struct Only {
        #[serde(default)]
        notify: NotifyConfig,
    }
    let Ok(table) = text.parse::<toml::Table>() else {
        return NotifyConfig::default();
    };
    let Some(n) = table.get("notify") else {
        return NotifyConfig::default();
    };
    let mut only = toml::Table::new();
    only.insert("notify".to_string(), n.clone());
    toml::from_str::<Only>(&only.to_string())
        .map(|o| o.notify)
        .unwrap_or_default()
}

/// `[learning]` in the user config, as written.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct LearningConfig {
    /// `"off"` hides the proactive rating line (`/rate` still works);
    /// `"on"` (or unset) shows it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rating: Option<String>,
    /// Completed tasks between two proactive lines, 1..100 (default 10).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub every: Option<u32>,
}

impl LearningConfig {
    fn is_unset(&self) -> bool {
        self.rating.is_none() && self.every.is_none()
    }
}

/// The default `[learning] every`.
pub const LEARNING_EVERY: u32 = 10;

/// The proactive rating line's settings, resolved: shown or not, and the
/// spacing in completed tasks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LearningSettings {
    pub line: bool,
    pub every: u32,
}

impl Default for LearningSettings {
    fn default() -> Self {
        LearningSettings {
            line: true,
            every: LEARNING_EVERY,
        }
    }
}

/// The user's `[learning]` from the config text (unset: the line on,
/// every 10); an error names a bad key or value.
pub fn user_learning_from(config_text: &str) -> std::result::Result<LearningSettings, String> {
    #[derive(Deserialize, Default)]
    struct Only {
        #[serde(default)]
        learning: LearningConfig,
    }
    // Only the `[learning]` table is read: another table's error is not
    // this one's.
    let table: toml::Table = config_text
        .parse()
        .map_err(|e: toml::de::Error| format!("[learning]: {}", e.message()))?;
    let Some(l) = table.get("learning") else {
        return Ok(LearningSettings::default());
    };
    let mut only = toml::Table::new();
    only.insert("learning".to_string(), l.clone());
    let c = toml::from_str::<Only>(&only.to_string())
        .map(|o| o.learning)
        .map_err(|e| format!("[learning]: {}", e.message()))?;
    let line = match c.rating.as_deref().map(str::trim) {
        None | Some("on") => true,
        Some("off") => false,
        Some(other) => return Err(format!("[learning] rating = \"{other}\": give on or off")),
    };
    let every = match c.every {
        None => LEARNING_EVERY,
        Some(n) if (1..=100).contains(&n) => n,
        Some(n) => return Err(format!("[learning] every = {n}: give 1 to 100")),
    };
    Ok(LearningSettings { line, every })
}

/// `[images]` in the user config, as written (unset keys take the
/// defaults: on, 5 per turn, 20 per session).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ImagesConfig {
    /// False turns off attachments and image reads.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// The most images held in the conversation at once: a new one makes
    /// the oldest give way to a one-line placeholder.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub per_turn: Option<u32>,
    /// The most images sent in one session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub per_session: Option<u32>,
}

impl ImagesConfig {
    fn is_unset(&self) -> bool {
        self.enabled.is_none() && self.per_turn.is_none() && self.per_session.is_none()
    }
}

/// The user's `[images]` from the config text (unset: the defaults); an
/// error names a bad key or value.
pub fn user_images_from(config_text: &str) -> std::result::Result<ImagesConfig, String> {
    #[derive(Deserialize, Default)]
    struct Only {
        #[serde(default)]
        images: ImagesConfig,
    }
    toml::from_str::<Only>(config_text)
        .map(|o| o.images)
        .map_err(|e| format!("[images]: {}", e.message()))
}

/// [`user_images_from`] for this user's config file.
pub fn user_images() -> std::result::Result<ImagesConfig, String> {
    let text = Config::path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    user_images_from(&text)
}

/// `[models."<id>"]` in the user config. Prices are USD per million
/// tokens; a `base_url` must be https unless its host is loopback (the
/// provider pin checks it before any key is sent).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ModelOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_per_mtok: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_per_mtok: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_per_mtok: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write_per_mtok: Option<f64>,
    /// `config` for a price the user set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
    /// The day the price was set, YYYY-MM-DD.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_date: Option<String>,
    /// The endpoint for an OpenAI-compatible model (a local proxy, a test
    /// fake on loopback).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
}

/// True when `url`'s authority (between `://` and the first `/`, `?` or
/// `#`) carries `user[:password]@`.
fn url_has_userinfo(url: &str) -> bool {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    rest[..end].contains('@')
}

impl ModelOverride {
    /// True when it sets any price.
    pub fn has_prices(&self) -> bool {
        self.input_per_mtok.is_some()
            || self.output_per_mtok.is_some()
            || self.cache_read_per_mtok.is_some()
            || self.cache_write_per_mtok.is_some()
    }
}

/// `[budget]` in the user config, in dollars (read for use by
/// [`crate::budget::Limits::from_toml`]).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct BudgetConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub month_usd: Option<f64>,
}

impl BudgetConfig {
    fn is_unset(&self) -> bool {
        self.session_usd.is_none() && self.month_usd.is_none()
    }
}

/// `[context]` in the user config: whether compaction starts by itself
/// (`auto_compact`, default on) and where (`soft_cap_pct`, 10 to 95).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ContextConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_compact: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub soft_cap_pct: Option<u8>,
}

impl ContextConfig {
    fn is_unset(&self) -> bool {
        self.auto_compact.is_none() && self.soft_cap_pct.is_none()
    }
}

/// The `[context]` settings in the config text; an error names a bad key
/// or value.
pub fn context_settings_from(config_text: &str) -> std::result::Result<ContextConfig, String> {
    let c = Config::from_toml_str(config_text)
        .map_err(|e| e.to_string())?
        .context;
    if let Some(p) = c.soft_cap_pct
        && !(10..=95).contains(&p)
    {
        return Err(format!("[context] soft_cap_pct {p} is not within 10 to 95"));
    }
    Ok(c)
}

/// [`context_settings_from`] for this user's config file (none: the
/// defaults).
pub fn user_context() -> std::result::Result<ContextConfig, String> {
    let text = Config::path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    context_settings_from(&text)
}

/// The user's `[budget]` limits from the config text; an error names a
/// bad key or amount.
pub fn user_budget_from(config_text: &str) -> std::result::Result<crate::budget::Limits, String> {
    crate::budget::Limits::from_toml(config_text)
}

/// [`user_budget_from`] for this user's config file (none: no limits).
pub fn user_budget() -> std::result::Result<crate::budget::Limits, String> {
    let text = Config::path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    user_budget_from(&text)
}

/// The user's `[limits]` settings for this user's config file (none: the
/// defaults).
pub fn user_limit_wait() -> std::result::Result<crate::limits::LimitWait, String> {
    let text = Config::path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    crate::limits::LimitWait::from_toml(&text)
}

/// The user's `[limits] call_deadline_s` for this user's config file
/// (unset: `None`).
pub fn user_call_deadline() -> std::result::Result<Option<std::time::Duration>, String> {
    let text = Config::path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    crate::limits::call_deadline_from_toml(&text)
}

/// The user's `[limits] idle_minutes` (unset: 15 minutes; `None` is
/// never) for this user's config file.
pub fn user_idle_limit() -> std::result::Result<Option<std::time::Duration>, String> {
    let text = Config::path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    crate::limits::idle_limit_from_toml(&text)
}

/// The user's `[remote]` settings for this user's config file (`None`:
/// no `[remote]` or no `url`); an error names a bad key or value.
pub fn user_remote() -> std::result::Result<Option<crate::remote::RemoteSettings>, String> {
    let text = Config::path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    crate::remote::from_toml(&text)
}

/// `[search]` in the user config, as written (see [`search_settings_from`]
/// for what it resolves to).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SearchConfig {
    /// `auto` (or unset), `brave`, `tavily`, `searxng`, `keyless` or `off`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// searxng only: the instance's base URL.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// The environment variable that holds the key (brave, tavily).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_env: Option<String>,
}

impl SearchConfig {
    fn is_unset(&self) -> bool {
        self.provider.is_none() && self.url.is_none() && self.key_env.is_none()
    }
}

/// `[web]` in the user config.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct WebConfig {
    /// `allow` (the default) or `ask`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fetch: Option<String>,
}

impl WebConfig {
    fn is_unset(&self) -> bool {
        self.fetch.is_none()
    }
}

/// `[checkpoints]` in the user config.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct CheckpointsConfig {
    /// The largest file, in MiB, whose pre-image is kept (default 64).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_file_mib: Option<u64>,
}

impl CheckpointsConfig {
    fn is_unset(&self) -> bool {
        self.max_file_mib.is_none()
    }
}

/// The default `[checkpoints] max_file_mib`.
pub const CHECKPOINT_FILE_MIB: u64 = 64;

/// The largest `[checkpoints] max_file_mib` taken (4 GiB).
pub const CHECKPOINT_FILE_MIB_MAX: u64 = 4096;

/// The per-file checkpoint cap in MiB: the user's `[checkpoints]
/// max_file_mib` (default 64, from 1 to 4096), lowered by the repository
/// policy's own `max_file_mib`, never raised by it. A value that is not a
/// whole number of at least 1 is ignored.
pub fn checkpoint_file_mib_from(user_text: &str, policy_text: &str) -> u64 {
    let read = |text: &str| {
        text.parse::<toml::Table>()
            .ok()?
            .get("checkpoints")?
            .get("max_file_mib")?
            .as_integer()
            .filter(|n| *n >= 1)
            .map(|n| (n as u64).min(CHECKPOINT_FILE_MIB_MAX))
    };
    let user = read(user_text).unwrap_or(CHECKPOINT_FILE_MIB);
    read(policy_text).map_or(user, |p| user.min(p))
}

/// [`checkpoint_file_mib_from`] for this user's config and the policy file
/// of `workspace` (`.govrun/policy.toml`).
pub fn checkpoint_file_mib(workspace: &std::path::Path) -> u64 {
    let policy =
        std::fs::read_to_string(workspace.join(".govrun").join("policy.toml")).unwrap_or_default();
    checkpoint_file_mib_from(&user_config_text(), &policy)
}

/// Whether `fetch` reaches a public site without asking.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WebFetch {
    /// Public sites are fetched without an ask (`[web] fetch = "allow"`).
    Allow,
    /// A site not on `[egress] allow` asks the user once per session
    /// (the default).
    #[default]
    Ask,
    /// A site not on `[egress] allow` is refused without an ask.
    Deny,
}

/// `[web] fetch` in `config_text`: unset or `ask` asks once per new
/// host, `allow` allows, `deny` refuses. Any other word asks (a typo
/// never opens more than it says), and so does a config that does not
/// parse (it fails closed).
pub fn web_fetch_from(config_text: &str) -> WebFetch {
    let Ok(table) = config_text.parse::<toml::Table>() else {
        return WebFetch::Ask;
    };
    let word = table
        .get("web")
        .and_then(|w| w.get("fetch")?.as_str().map(str::to_string));
    match word.as_deref().map(str::trim) {
        Some("allow") => WebFetch::Allow,
        Some("deny") => WebFetch::Deny,
        None | Some(_) => WebFetch::Ask,
    }
}

/// [`web_fetch_from`] for the user's own config file.
pub fn web_fetch() -> WebFetch {
    web_fetch_from(&user_config_text())
}

/// The web search providers the `search` tool speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchProvider {
    Brave,
    Tavily,
    Searxng,
    /// No key: DuckDuckGo's instant answers and Wikipedia's search.
    Keyless,
}

impl SearchProvider {
    pub fn name(self) -> &'static str {
        match self {
            SearchProvider::Brave => "brave",
            SearchProvider::Tavily => "tavily",
            SearchProvider::Searxng => "searxng",
            SearchProvider::Keyless => "keyless",
        }
    }

    /// The variable that holds the key when `key_env` names none.
    pub fn default_key_env(self) -> Option<&'static str> {
        match self {
            SearchProvider::Brave => Some("BRAVE_API_KEY"),
            SearchProvider::Tavily => Some("TAVILY_API_KEY"),
            SearchProvider::Searxng | SearchProvider::Keyless => None,
        }
    }
}

/// What `govrun launch`, the `n` key and `/launcher` print while
/// `[launcher] enabled` is off (the default); nothing else happens.
pub const LAUNCHER_OFF_LINE: &str = "launcher is off · govrun config launcher on turns it on";

/// What a keyless search says first, in its result, on the welcome and
/// in `govrun doctor`: what it covers and how to get more.
pub const KEYLESS_SEARCH_LINE: &str = "keyless search: instant answers and Wikipedia only · export BRAVE_API_KEY or TAVILY_API_KEY for web results, or /mcp add a search server";

/// What `[search]` resolved to for a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchSettings {
    pub provider: SearchProvider,
    /// searxng only: the base URL, checked by [`search_settings_from`].
    pub url: Option<String>,
    /// `key_env` as configured.
    pub key_env: Option<String>,
}

impl SearchSettings {
    /// The variable the key is read from at call time; `None` for a
    /// provider that needs no key.
    pub fn key_var(&self) -> Option<String> {
        let default = self.provider.default_key_env()?;
        Some(self.key_env.clone().unwrap_or_else(|| default.to_string()))
    }
}

/// `[search]` in `config_text`, resolved: `Ok(None)` when the provider is
/// `off`. Unset or `auto` picks brave when `BRAVE_API_KEY` is set, else
/// tavily when `TAVILY_API_KEY` is set, else keyless (`env_set` says
/// whether a variable is set and not empty). A bad entry is an error the
/// caller shows; the session then has no search.
pub fn search_settings_from(
    config_text: &str,
    env_set: &dyn Fn(&str) -> bool,
) -> std::result::Result<Option<SearchSettings>, String> {
    let table = config_text.parse::<toml::Table>().unwrap_or_default();
    let section = table.get("search");
    let field = |k: &str| -> std::result::Result<Option<String>, String> {
        match section.and_then(|s| s.get(k)) {
            None => Ok(None),
            Some(v) => v
                .as_str()
                .map(|s| Some(s.trim().to_string()))
                .ok_or_else(|| format!("[search] {k} must be a string")),
        }
    };
    let provider = field("provider")?;
    let url = field("url")?;
    let key_env = field("key_env")?;
    if let Some(k) = &key_env {
        let ok = !k.is_empty()
            && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            && !k.starts_with(|c: char| c.is_ascii_digit());
        if !ok {
            return Err(format!("[search] key_env `{k}` is not a variable name"));
        }
    }
    let provider = match provider.as_deref().unwrap_or("auto") {
        "off" => return Ok(None),
        "auto" | "" => {
            if env_set("BRAVE_API_KEY") {
                SearchProvider::Brave
            } else if env_set("TAVILY_API_KEY") {
                SearchProvider::Tavily
            } else {
                SearchProvider::Keyless
            }
        }
        "brave" => SearchProvider::Brave,
        "tavily" => SearchProvider::Tavily,
        "searxng" => SearchProvider::Searxng,
        "keyless" => SearchProvider::Keyless,
        other => {
            return Err(format!(
                "[search] provider `{other}` is not one of auto, brave, tavily, searxng, keyless, off"
            ));
        }
    };
    let url = match provider {
        SearchProvider::Searxng => {
            let Some(u) = url else {
                return Err("[search] provider searxng needs url".to_string());
            };
            searxng_url_check(&u)?;
            Some(u.trim_end_matches('/').to_string())
        }
        _ => None,
    };
    Ok(Some(SearchSettings {
        provider,
        url,
        key_env,
    }))
}

/// The host of an `http(s)://host[:port][/path]` URL, lower-cased and
/// without brackets; `None` when it has no host or carries a user name.
pub fn url_host(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let host = if let Some(v6) = authority.strip_prefix('[') {
        v6.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// A destination on this machine, as screens label it `local`:
/// `localhost`, `127.0.0.0/8` and `::1` (bracketed or not, any case).
pub fn is_local_host(host: &str) -> bool {
    let h = host.trim();
    let h = h
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(h);
    is_loopback_host(&h.to_ascii_lowercase())
}

/// True for `localhost`, `127.0.0.0/8` and `::1`.
pub fn is_loopback_host(host: &str) -> bool {
    host == "localhost"
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// A searxng base URL: https, or http to a loopback host; no user name.
fn searxng_url_check(url: &str) -> std::result::Result<(), String> {
    let Some(host) = url_host(url) else {
        return Err(format!(
            "[search] url `{url}` is not an http(s) URL with a host"
        ));
    };
    if url.starts_with("http://") && !is_loopback_host(&host) {
        return Err(format!(
            "[search] url `{url}` must use https (plain http only to this machine)"
        ));
    }
    Ok(())
}

/// [`search_settings_from`] for the user's own config file and this
/// process's environment.
pub fn search_settings() -> std::result::Result<Option<SearchSettings>, String> {
    search_settings_from(&user_config_text(), &|k| {
        std::env::var_os(k).is_some_and(|v| !v.is_empty())
    })
}

/// `govrun doctor`'s search line: `search: off`, `search: keyless
/// (duckduckgo, wikipedia)`, `search: brave (key set)`, `search: brave
/// (key missing: BRAVE_API_KEY)`, `search: searxng (<host>)`. Never the
/// key itself.
pub fn search_doctor_line(
    settings: &std::result::Result<Option<SearchSettings>, String>,
    env_set: &dyn Fn(&str) -> bool,
) -> String {
    match settings {
        Err(e) => format!("search: off ({e})"),
        Ok(None) => "search: off".to_string(),
        Ok(Some(s)) => match s.provider {
            SearchProvider::Keyless => "search: keyless (duckduckgo, wikipedia)".to_string(),
            SearchProvider::Searxng => format!(
                "search: searxng ({})",
                s.url.as_deref().and_then(url_host).unwrap_or_default()
            ),
            p => {
                let var = s.key_var().unwrap_or_default();
                if env_set(&var) {
                    format!("search: {} (key set)", p.name())
                } else {
                    format!("search: {} (key missing: {var})", p.name())
                }
            }
        },
    }
}

/// `[egress] allow` in `config_text` (the user config): hosts the user
/// lets fetch reach without asking. Read tolerantly; a config that does
/// not parse gives an empty list (fails closed). A repository's policy
/// never adds to it.
pub fn user_egress_allow_from(config_text: &str) -> Vec<String> {
    config_text
        .parse::<toml::Table>()
        .ok()
        .and_then(|t| {
            let list = t.get("egress")?.get("allow")?.as_array()?.clone();
            Some(
                list.iter()
                    .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                    .filter(|s| !s.is_empty() && !broad_wildcard(s))
                    .collect(),
            )
        })
        .unwrap_or_default()
}

/// [`user_egress_allow_from`] for the user's own config file.
pub fn user_egress_allow() -> Vec<String> {
    user_egress_allow_from(&user_config_text())
}

/// The user config's `[limits] jobs` (see
/// [`crate::limits::jobs_from_toml`]).
pub fn user_jobs_limit() -> usize {
    crate::limits::jobs_from_toml(&user_config_text())
}

/// `[floor] acknowledged` in `config_text` (the user config), as names.
/// Read tolerantly; a config that does not parse gives an empty list.
pub fn user_floor_acknowledged_from(config_text: &str) -> Vec<String> {
    string_list(config_text, "floor", "acknowledged")
}

/// The key a repository's confirmed proposals are saved under: the
/// workspace's full path and a digest of `proposals` (the proposed
/// lists in a fixed order), so a changed list needs a new confirm.
pub fn repo_confirm_key(workspace: &std::path::Path, proposals: &str) -> String {
    use sha2::{Digest, Sha256};
    let ws = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_path_buf());
    let digest = Sha256::digest(proposals.as_bytes());
    let hex: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    format!("{}#{hex}", ws.display())
}

/// Whether `key` (see [`repo_confirm_key`]) is in the user config's
/// `[egress] confirmed`.
pub fn repo_confirmed_from(config_text: &str, key: &str) -> bool {
    string_list(config_text, "egress", "confirmed")
        .iter()
        .any(|k| k == key)
}

/// Whether `key` (see [`repo_confirm_key`]) is in the user config's
/// `[model] confirmed`: the repository's `[model]` choice of provider or
/// model, confirmed once for that repository (`/model confirm`).
pub fn repo_model_confirmed_from(config_text: &str, key: &str) -> bool {
    string_list(config_text, "model", "confirmed")
        .iter()
        .any(|k| k == key)
}

/// `[section] key` as a list of strings; empty when absent or broken.
fn string_list(config_text: &str, section: &str, key: &str) -> Vec<String> {
    config_text
        .parse::<toml::Table>()
        .ok()
        .and_then(|t| {
            let list = t.get(section)?.get(key)?.as_array()?.clone();
            Some(
                list.iter()
                    .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                    .filter(|s| !s.is_empty())
                    .collect(),
            )
        })
        .unwrap_or_default()
}

/// The user's config file as text; empty when there is none.
pub fn user_config_text() -> String {
    Config::path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default()
}

/// `[workspace]` in the user config.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct WorkspaceAccess {
    /// `read`: folders the agent may read and list besides the workspace
    /// (`~/` is the home folder). Writes stay inside the workspace.
    pub read: Vec<String>,
}

impl WorkspaceAccess {
    fn is_unset(&self) -> bool {
        self.read.is_empty()
    }
}

/// The folders `[workspace] read` in `config_text` names, as absolute
/// paths: `~/` expanded against `home`, relative entries dropped, and the
/// file system root and the home folder itself refused (too broad: they
/// hold keys and other tools' state). Other sections of the file are
/// ignored, so a section this crate does not know cannot hide the list.
pub fn readable_roots_from(config_text: &str, home: Option<&std::path::Path>) -> Vec<PathBuf> {
    let Ok(table) = config_text.parse::<toml::Table>() else {
        return Vec::new();
    };
    let Some(list) = table
        .get("workspace")
        .and_then(|w| w.get("read"))
        .and_then(|r| r.as_array())
    else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = Vec::new();
    for entry in list.iter().filter_map(|v| v.as_str()) {
        let path = match entry.strip_prefix("~/") {
            Some(rest) => match home {
                Some(h) => h.join(rest),
                None => continue,
            },
            None => PathBuf::from(entry),
        };
        let too_broad = path.parent().is_none() || home.is_some_and(|h| h == path);
        if path.is_absolute() && !too_broad && !out.contains(&path) {
            out.push(path);
        }
    }
    out
}

/// [`readable_roots_from`] for the user's own config file; empty when
/// there is none.
pub fn readable_roots() -> Vec<PathBuf> {
    let Some(text) = Config::path().and_then(|p| std::fs::read_to_string(p).ok()) else {
        return Vec::new();
    };
    let home = crate::paths::user_home();
    readable_roots_from(&text, home.as_deref())
}

/// `[ollama]` in the user config.
/// `[ui]` in the user config.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct UiSettings {
    /// `false`: never capture the mouse, so the terminal's own text
    /// selection works.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mouse: Option<bool>,
    /// `"dark"` (the default), `"light"` or `"auto"` (the terminal's
    /// `COLORFGBG` when it is set, else dark).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    /// Retired: the agents strip's creatures. Accepted and ignored so an
    /// old config still loads; the doctor says so ([`CREATURES_RETIRED`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub creatures: Option<String>,
    /// How tool calls show in the transcript: `"rows"` (every call as its
    /// own live row) or `"quiet"` (one muted summary line per run of
    /// calls). Unset, the transcript is quiet while the governance drawer
    /// is on screen and rows without it. Only this user config sets it; a
    /// repository's policy cannot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcript: Option<String>,
    /// The governance drawer at session start: `"open"` (the default,
    /// where the screen is wide enough) or `"closed"`. `g` writes it when
    /// it shows or hides the drawer. Only this user config sets it; a
    /// repository's policy cannot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub governance: Option<String>,
}

impl UiSettings {
    fn is_unset(&self) -> bool {
        self.mouse.is_none()
            && self.theme.is_none()
            && self.creatures.is_none()
            && self.transcript.is_none()
            && self.governance.is_none()
    }
}

/// `[ui] theme`: which palette the screens draw with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeChoice {
    #[default]
    Dark,
    Light,
    /// The terminal's background as `COLORFGBG` reports it, else dark.
    Auto,
}

impl ThemeChoice {
    /// `dark`, `light` or `auto` (any case, trimmed); `None` for anything
    /// else.
    pub fn parse(s: &str) -> Option<ThemeChoice> {
        match s.trim().to_ascii_lowercase().as_str() {
            "dark" => Some(ThemeChoice::Dark),
            "light" => Some(ThemeChoice::Light),
            "auto" => Some(ThemeChoice::Auto),
            _ => None,
        }
    }

    /// True for the light palette, given the `COLORFGBG` value: its last
    /// field is the background's system colour, and 7 or 15 (white) reads
    /// as a light terminal; missing or unreadable reads as dark.
    pub fn is_light(self, colorfgbg: Option<&str>) -> bool {
        match self {
            ThemeChoice::Dark => false,
            ThemeChoice::Light => true,
            ThemeChoice::Auto => colorfgbg
                .and_then(|v| v.rsplit(';').next())
                .and_then(|bg| bg.trim().parse::<u8>().ok())
                .is_some_and(|bg| bg == 7 || bg == 15),
        }
    }
}

/// `[ui] theme` from the user config's text, read tolerantly: dark when
/// the key is missing, the text does not parse or the word is unknown.
pub fn theme_choice_from(config_text: &str) -> ThemeChoice {
    config_text
        .parse::<toml::Table>()
        .ok()
        .and_then(|t| {
            t.get("ui")?
                .get("theme")?
                .as_str()
                .and_then(ThemeChoice::parse)
        })
        .unwrap_or_default()
}

/// True when this process draws the light palette: `[ui] theme` in the
/// user's config file, with `auto` reading `COLORFGBG`.
pub fn light_theme() -> bool {
    let text = Config::path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    theme_choice_from(&text).is_light(std::env::var("COLORFGBG").ok().as_deref())
}

/// The doctor's warning while `[ui] creatures` is set.
pub const CREATURES_RETIRED: &str =
    "[ui] creatures is ignored: creatures are retired; children show as Guardians";

/// [`CREATURES_RETIRED`] when the config text sets `[ui] creatures` (any
/// value); `None` otherwise or when the text does not parse.
pub fn creatures_warning_from(config_text: &str) -> Option<&'static str> {
    let t = config_text.parse::<toml::Table>().ok()?;
    t.get("ui")
        .and_then(|u| u.get("creatures"))
        .map(|_| CREATURES_RETIRED)
}

/// [`creatures_warning_from`] for the user's config file.
pub fn creatures_warning() -> Option<&'static str> {
    let text = Config::path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    creatures_warning_from(&text)
}

/// `[ui] transcript` from the config text: `Ok(true)` for `"rows"` (the
/// default: a missing key or text that does not parse), `Ok(false)` for
/// `"quiet"`; `Err` with the line to show for any other value, which
/// draws rows.
pub fn transcript_rows_from(config_text: &str) -> std::result::Result<bool, String> {
    let Ok(t) = config_text.parse::<toml::Table>() else {
        return Ok(true);
    };
    let Some(v) = t.get("ui").and_then(|u| u.get("transcript")) else {
        return Ok(true);
    };
    match v.as_str().map(|s| s.trim().to_ascii_lowercase()) {
        Some(w) if w == "rows" => Ok(true),
        Some(w) if w == "quiet" => Ok(false),
        _ => {
            let shown: String = v.to_string().chars().take(40).collect();
            Err(format!(
                "[ui] transcript {shown} is not one of quiet, rows; drawing rows"
            ))
        }
    }
}

/// `[ui] transcript` as a choice: `Ok(Some(true))` for `"rows"`,
/// `Ok(Some(false))` for `"quiet"`, `Ok(None)` when the user has not set
/// it (or the text does not parse), `Err` with the line to show for any
/// other value.
pub fn transcript_choice_from(config_text: &str) -> std::result::Result<Option<bool>, String> {
    let Ok(t) = config_text.parse::<toml::Table>() else {
        return Ok(None);
    };
    if t.get("ui").and_then(|u| u.get("transcript")).is_none() {
        return Ok(None);
    }
    transcript_rows_from(config_text).map(Some)
}

/// [`transcript_choice_from`] for the config file at `path` (the user's
/// own when `None`).
pub fn transcript_choice(
    path: Option<&std::path::Path>,
) -> std::result::Result<Option<bool>, String> {
    transcript_choice_from(&config_text_at(path))
}

/// The text of the config file at `path`, else the user's own; empty when
/// unreadable.
fn config_text_at(path: Option<&std::path::Path>) -> String {
    path.map(std::path::Path::to_path_buf)
        .or_else(Config::path)
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default()
}

/// [`transcript_rows_from`] for the user's config file.
pub fn transcript_setting() -> std::result::Result<bool, String> {
    let text = Config::path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    transcript_rows_from(&text)
}

/// `[ui] governance` from the config text: `Ok(true)` for `"open"`, a
/// missing key or text that does not parse, `Ok(false)` for `"closed"`;
/// `Err` with the line to show for any other value, which opens it.
pub fn governance_open_from(config_text: &str) -> std::result::Result<bool, String> {
    let Ok(t) = config_text.parse::<toml::Table>() else {
        return Ok(true);
    };
    let Some(v) = t.get("ui").and_then(|u| u.get("governance")) else {
        return Ok(true);
    };
    match v.as_str().map(|s| s.trim().to_ascii_lowercase()) {
        Some(w) if w == "open" => Ok(true),
        Some(w) if w == "closed" => Ok(false),
        _ => {
            let shown: String = v.to_string().chars().take(40).collect();
            Err(format!(
                "[ui] governance {shown} is not one of open, closed; opening it"
            ))
        }
    }
}

/// The word `g` writes to `[ui] governance`.
pub fn governance_word(open: bool) -> &'static str {
    if open { "open" } else { "closed" }
}

/// [`governance_open_from`] for the user's config file at `path` (the
/// user's own when `None`).
pub fn governance_setting(path: Option<&std::path::Path>) -> std::result::Result<bool, String> {
    let text = path
        .map(std::path::Path::to_path_buf)
        .or_else(Config::path)
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    governance_open_from(&text)
}

/// The variable that sets the governance drawer for one run: `closed` or
/// `open`. A host that shows governance itself (a desktop window) sets
/// `closed`; the user's saved choice is neither read nor changed.
pub const DRAWER_VAR: &str = "GOVRUN_DRAWER";

/// What [`DRAWER_VAR`]'s `value` asks for: `Some(false)` for `closed`,
/// `Some(true)` for `open`, `None` for anything else (the config decides).
pub fn drawer_override(value: Option<&str>) -> Option<bool> {
    match value?.trim().to_ascii_lowercase().as_str() {
        "closed" => Some(false),
        "open" => Some(true),
        _ => None,
    }
}

/// The variable that releases the mouse for one run.
pub const NO_MOUSE_VAR: &str = "GOVRUN_NO_MOUSE";

/// True when the screens must not capture the mouse: `GOVRUN_NO_MOUSE`
/// set to `1`, `true` or `on`, or `[ui] mouse = false` in the config
/// text (read tolerantly).
pub fn mouse_released_from(env: Option<&str>, config_text: &str) -> bool {
    if env.is_some_and(|v| matches!(v.trim(), "1" | "true" | "on")) {
        return true;
    }
    config_text
        .parse::<toml::Table>()
        .ok()
        .and_then(|t| t.get("ui")?.get("mouse")?.as_bool())
        .is_some_and(|on| !on)
}

/// [`mouse_released_from`] for this process: its environment and the
/// user's config file.
pub fn mouse_released() -> bool {
    mouse_released_at(None)
}

/// [`mouse_released`] reading the config file at `path` (the user's own
/// when `None`).
pub fn mouse_released_at(path: Option<&std::path::Path>) -> bool {
    let text = config_text_at(path);
    mouse_released_from(std::env::var(NO_MOUSE_VAR).ok().as_deref(), &text)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct OllamaSettings {
    /// `num_ctx`: the window sent to Ollama. Unset keeps the provider's
    /// small default, so a 16 GB machine does not swap.
    pub num_ctx: Option<u32>,
}

impl OllamaSettings {
    fn is_unset(&self) -> bool {
        self.num_ctx.is_none()
    }
}

/// `[bedrock]` in the user config. Neither key is a secret: credentials
/// come from the standard AWS chain, never from this file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct BedrockSettings {
    /// The region used when neither `AWS_REGION` nor the AWS profile
    /// names one.
    pub region: Option<String>,
    /// Allow the EC2 instance metadata service (`169.254.169.254`) as a
    /// credential and region source. Off by default: on a desktop nothing
    /// should answer there.
    pub imds: bool,
}

impl BedrockSettings {
    fn is_unset(&self) -> bool {
        self.region.is_none() && !self.imds
    }
}

/// `[egress]` in the user config.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct UserEgress {
    /// `allow`: exact host names or `*.suffix`.
    pub allow: Vec<String>,
    /// `confirmed`: the repositories whose proposed `[egress] allow` and
    /// `[floor] acknowledged` the user confirmed (`/egress confirm`), as
    /// `<workspace>#<digest of what was proposed>`. A repository that
    /// changes its proposals needs a new confirm.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub confirmed: Vec<String>,
}

impl UserEgress {
    fn is_unset(&self) -> bool {
        self.allow.is_empty() && self.confirmed.is_empty()
    }
}

/// `[floor]` in the user config.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct UserFloor {
    /// `acknowledged`: Ask-tier category names (checked by the gate).
    pub acknowledged: Vec<String>,
}

impl UserFloor {
    fn is_unset(&self) -> bool {
        self.acknowledged.is_empty()
    }
}

/// Multi-label public suffixes and shared-hosting domains a `*.` entry
/// may not cover whole: anyone can register a name under them.
const PUBLIC_SUFFIXES: &[&str] = &[
    "co.uk",
    "org.uk",
    "ac.uk",
    "gov.uk",
    "me.uk",
    "ltd.uk",
    "plc.uk",
    "net.uk",
    "com.au",
    "net.au",
    "org.au",
    "edu.au",
    "gov.au",
    "co.nz",
    "org.nz",
    "net.nz",
    "co.jp",
    "ne.jp",
    "or.jp",
    "ac.jp",
    "co.kr",
    "or.kr",
    "co.in",
    "net.in",
    "org.in",
    "firm.in",
    "gen.in",
    "ind.in",
    "com.br",
    "net.br",
    "org.br",
    "com.cn",
    "net.cn",
    "org.cn",
    "com.hk",
    "com.tw",
    "com.sg",
    "com.my",
    "com.mx",
    "com.ar",
    "com.co",
    "com.tr",
    "com.ua",
    "com.pl",
    "co.za",
    "co.il",
    "co.id",
    "co.th",
    "com.vn",
    "com.ph",
    "com.pk",
    "com.ng",
    "com.eg",
    "com.sa",
    "eu.org",
    "github.io",
    "githubusercontent.com",
    "gitlab.io",
    "herokuapp.com",
    "vercel.app",
    "netlify.app",
    "pages.dev",
    "workers.dev",
    "appspot.com",
    "web.app",
    "firebaseapp.com",
    "blogspot.com",
    "azurewebsites.net",
    "cloudfront.net",
    "amazonaws.com",
    "s3.amazonaws.com",
    "ngrok.io",
    "ngrok-free.app",
    "ngrok.app",
    "trycloudflare.com",
    "glitch.me",
    "repl.co",
    "onrender.com",
    "fly.dev",
    "deno.dev",
    "surge.sh",
    "readthedocs.io",
    "duckdns.org",
    "no-ip.org",
];

/// Whether an `[egress] allow` entry opens too much to be accepted: `*`,
/// a wildcard over one label (`*.com`, `*.io`) or over a public suffix
/// (`*.co.uk`, `*.github.io`). Rejected in the user's list and in a
/// repository's.
pub fn broad_wildcard(entry: &str) -> bool {
    let e = entry.trim().trim_end_matches('.').to_ascii_lowercase();
    if e == "*" {
        return true;
    }
    match e.strip_prefix("*.") {
        Some(rest) => !rest.contains('.') || PUBLIC_SUFFIXES.contains(&rest),
        None => false,
    }
}

/// The error a rejected `[egress] allow` entry gives, naming it.
pub fn broad_wildcard_error(entry: &str) -> String {
    format!(
        "[egress] allow `{}` covers a whole public domain suffix; name the hosts instead",
        entry.trim()
    )
}

/// `[sensors]` in the user config: the same keys as the repository
/// policy's `[sensors]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SensorsConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget_secs: Option<u64>,
}

impl SensorsConfig {
    pub fn is_empty(&self) -> bool {
        self.enabled.is_none() && self.budget_secs.is_none()
    }
}

/// Configuration for reaching the SecureVector app.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct AppConfig {
    pub host: String,
    pub port: Option<u16>,
}

impl Default for AppConfig {
    fn default() -> Self {
        AppConfig {
            host: "127.0.0.1".to_string(),
            port: None,
        }
    }
}

impl Config {
    /// The path govrun reads its config from: `<config_dir>/govrun/config.toml`
    /// (see [`crate::paths`]; `GOVRUN_HOME` overrides the folder).
    pub fn path() -> Option<PathBuf> {
        crate::paths::config_dir().map(|d| d.join("config.toml"))
    }

    /// Loads config from disk if present, falling back to defaults.
    /// Never errors on a missing config file.
    pub fn load() -> Result<Config> {
        let Some(path) = Config::path() else {
            return Ok(Config::default());
        };
        let raw = match std::fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Config::default());
            }
            Err(err) => return Err(Error::Io(err)),
        };
        Config::parse(&raw).map_err(|e| Error::Config(format!("{}: {e}", path.display())))
    }

    /// Writes this config to [`Config::path`], creating the directory. An
    /// existing file is never overwritten; a new one is written atomically
    /// and owner-only on Unix.
    pub fn save(&self) -> Result<()> {
        let path = Config::path()
            .ok_or_else(|| Error::Config("could not determine config directory".to_string()))?;
        let raw = toml::to_string(self).map_err(|e| Error::Config(e.to_string()))?;
        crate::fsutil::create_atomic(&path, &raw)?;
        Ok(())
    }

    pub fn from_toml_str(raw: &str) -> Result<Config> {
        Config::parse(raw).map_err(Error::Config)
    }

    /// The one parser every loader goes through. The binary's own
    /// sections, `[model]` (`key_env`), `[decision]` and `[launcher]`, are read by the
    /// binary and skipped here, so a config holding them still loads with
    /// its `[egress]`, `[sensors]` and `[ollama]` intact.
    fn parse(raw: &str) -> std::result::Result<Config, String> {
        let cfg = Config::parse_tables(raw)?;
        if let Some(a) = cfg.egress.allow.iter().find(|a| broad_wildcard(a)) {
            return Err(broad_wildcard_error(a));
        }
        // `[remote]` is checked whole here: a floor origin or a plain
        // `http://` server fails the config, not just the feature.
        cfg.remote.settings()?;
        for (id, o) in &cfg.models {
            if o.base_url.as_deref().is_some_and(url_has_userinfo) {
                return Err(format!(
                    "[models.\"{id}\"] base_url must not carry a user name or password; the key is read from the model's key variable"
                ));
            }
        }
        Ok(cfg)
    }

    fn parse_tables(raw: &str) -> std::result::Result<Config, String> {
        let mut table = raw.parse::<toml::Table>().map_err(|e| e.to_string())?;
        let own = [
            Self::MODEL_SECTION,
            Self::LAUNCHER_SECTION,
            Self::DECISION_SECTION,
        ];
        // `[mcp] inline_files` is a switch beside the servers, read by
        // [`crate::ext::UserExtensions`].
        let switch = table
            .get_mut("mcp")
            .and_then(toml::Value::as_table_mut)
            .and_then(|m| m.remove("inline_files"))
            .is_some();
        if !switch && !own.iter().any(|k| table.contains_key(*k)) {
            // Nothing to skip: parse the text itself, so an error keeps
            // its line and column.
            return toml::from_str(raw).map_err(|e| e.to_string());
        }
        for k in own {
            table.remove(k);
        }
        toml::Value::Table(table)
            .try_into()
            .map_err(|e: toml::de::Error| e.to_string())
    }

    /// `[model]`: the provider key variable (`key_env`), read by the binary.
    pub const MODEL_SECTION: &'static str = "model";
    /// `[launcher]`: the launcher settings, read by the binary.
    pub const LAUNCHER_SECTION: &'static str = "launcher";
    /// `[decision]`: the decision model beside the LLM (`model`, and the
    /// user's `key_env`), read by the binary.
    pub const DECISION_SECTION: &'static str = "decision";
}

#[cfg(test)]
mod tests {

    #[test]
    fn voice_section_parses_and_defaults_off() {
        let c = Config::from_toml_str("[voice]\nenabled = true\nmode = \"tap\"\n").unwrap();
        assert!(c.voice.enabled && c.voice.tap() && !c.voice.auto_submit);
        let d = super::voice_from("");
        assert!(!d.enabled && !d.tap());
        assert!(super::voice_from("[voice]\nenabled = true\n").enabled);
        // Another table's error is not this one's.
        assert!(super::voice_from("[voice]\nenabled = true\n[ui]\nmouse = 3\n").enabled);
        assert!(Config::from_toml_str("[voice]\nloud = true\n").is_err());
    }

    #[test]
    fn prices_section_parses_and_defaults_off() {
        let d = Config::from_toml_str("").unwrap();
        assert_eq!(d.prices.refresh, super::PriceRefresh::Off);
        assert!(d.prices.url.is_none());
        let c = Config::from_toml_str(
            "[prices]\nurl = \"https://prices.example/p.json\"\nrefresh = \"weekly\"\n",
        )
        .unwrap();
        assert_eq!(
            c.prices.url.as_deref(),
            Some("https://prices.example/p.json")
        );
        assert_eq!(c.prices.refresh, super::PriceRefresh::Weekly);
        assert!(Config::from_toml_str("[prices]\nrefresh = \"daily\"\n").is_err());
        assert!(Config::from_toml_str("[prices]\nhost = \"x\"\n").is_err());
        // Read on its own: another table's error is not this one's.
        let p = super::prices_from("[prices]\nurl = \"https://a.example/x\"\n[ui]\nmouse = 3\n");
        assert_eq!(p.url.as_deref(), Some("https://a.example/x"));
        assert_eq!(
            super::prices_from("not toml ["),
            super::PricesConfig::default()
        );
    }

    #[test]
    fn bedrock_section_parses_and_rejects_unknown_keys() {
        let c = Config::from_toml_str("[bedrock]\nregion = \"eu-west-1\"\nimds = true\n").unwrap();
        assert_eq!(c.bedrock.region.as_deref(), Some("eu-west-1"));
        assert!(c.bedrock.imds);
        let d = Config::from_toml_str("").unwrap();
        assert_eq!(d.bedrock, super::BedrockSettings::default());
        assert!(!d.bedrock.imds, "IMDS is off unless the user turns it on");
        assert!(Config::from_toml_str("[bedrock]\naccess_key = \"x\"\n").is_err());
    }
    use super::*;

    #[test]
    fn remote_section_parses_and_a_floor_origin_fails_the_config() {
        let ok = Config::from_toml_str(
            "[remote]\nenabled = true\nurl = \"https://ntfy.sh/govrun-x\"\ntoken_env = \"NTFY_TOKEN\"\n",
        )
        .unwrap();
        assert_eq!(ok.remote.enabled, Some(true));
        let e =
            Config::from_toml_str("[remote]\nurl = \"https://ntfy.sh/t\"\ninclude = [\"floor\"]\n")
                .unwrap_err()
                .to_string();
        assert!(e.contains("floor"), "{e}");
        let e = Config::from_toml_str("[remote]\nurl = \"http://ntfy.sh/t\"\n")
            .unwrap_err()
            .to_string();
        assert!(e.contains("https://"), "{e}");
    }

    #[test]
    fn a_model_base_url_with_credentials_fails_the_config() {
        let e =
            Config::from_toml_str("[models.\"m\"]\nbase_url = \"https://u:secret@h.example/v1\"\n")
                .unwrap_err()
                .to_string();
        assert!(
            e.contains("models.\"m\"") && e.contains("user name or password"),
            "{e}"
        );
        assert!(!e.contains("secret"), "{e}");
        Config::from_toml_str("[models.\"m\"]\nbase_url = \"https://h.example/v1?a=b@c\"\n")
            .unwrap();
    }

    #[test]
    fn web_fetch_and_egress_readers_fail_closed_on_a_broken_config() {
        let broken = "[web]\nfetch = \"allow\"\n[egress]\nallow = [\"a.example\"]\n[budget\n";
        assert_eq!(web_fetch_from(broken), WebFetch::Ask);
        assert!(user_egress_allow_from(broken).is_empty());
        // A missing or empty file still means the defaults.
        assert_eq!(web_fetch_from(""), WebFetch::Ask);
        assert_eq!(
            user_egress_allow_from("[egress]\nallow = [\"a.example\"]\n"),
            ["a.example"]
        );
    }

    #[test]
    #[cfg(unix)] // Unix absolute paths
    fn readable_roots_expand_home_and_refuse_broad_or_relative_entries() {
        let home = std::path::Path::new("/Users/someone");
        let text = "[model]\nkey_env = \"K\"\n[workspace]\nread = [\"~/code\", \"/srv/data\", \"rel/dir\", \"/\", \"~/\", \"/Users/someone\", \"~/code\"]\n";
        assert_eq!(
            readable_roots_from(text, Some(home)),
            vec![
                PathBuf::from("/Users/someone/code"),
                PathBuf::from("/srv/data")
            ]
        );
        assert!(readable_roots_from("", Some(home)).is_empty());
        assert!(readable_roots_from("[workspace]\nread = \"x\"\n", Some(home)).is_empty());
    }

    #[test]
    fn sensors_parse_and_stay_out_of_a_saved_config_when_unset() {
        let c = Config::from_toml_str("[sensors]\nenabled = false\nbudget_secs = 30\n").unwrap();
        assert_eq!(c.sensors.enabled, Some(false));
        assert_eq!(c.sensors.budget_secs, Some(30));
        assert!(Config::from_toml_str("[sensors]\nbudget = 1\n").is_err());
        let raw = toml::to_string(&Config::default()).unwrap();
        assert!(!raw.contains("sensors"), "{raw}");
    }

    #[test]
    fn ui_creatures_are_accepted_with_a_warning() {
        // Retired: any value loads and the doctor warns.
        assert_eq!(creatures_warning_from(""), None);
        assert_eq!(creatures_warning_from("[ui\ncreatures"), None);
        for v in ["\"glyph\"", "\"emoji\"", "\"crabs\""] {
            let text = format!("[ui]\ncreatures = {v}\n");
            assert_eq!(creatures_warning_from(&text), Some(CREATURES_RETIRED));
            assert!(Config::from_toml_str(&text).is_ok(), "{text}");
        }
        assert_eq!(governance_open_from(""), Ok(true));
        assert_eq!(drawer_override(Some(" Closed ")), Some(false));
        assert_eq!(drawer_override(Some("open")), Some(true));
        assert_eq!(drawer_override(Some("half")), None);
        assert_eq!(drawer_override(None), None);
        assert_eq!(
            governance_open_from("[ui]\ngovernance = \"closed\"\n"),
            Ok(false)
        );
        assert_eq!(
            governance_open_from("[ui]\ngovernance = \" Open \"\n"),
            Ok(true)
        );
        assert!(governance_open_from("[ui]\ngovernance = \"half\"\n").is_err());
        assert_eq!(transcript_rows_from(""), Ok(true));
        assert_eq!(
            transcript_rows_from("[ui]\ntranscript = \"rows\"\n"),
            Ok(true)
        );
        assert_eq!(
            transcript_rows_from("[ui]\ntranscript = \" Quiet \"\n"),
            Ok(false)
        );
        assert!(transcript_rows_from("[ui]\ntranscript = \"loud\"\n").is_err());
        // The choice tells "not set" from a set value.
        assert_eq!(transcript_choice_from(""), Ok(None));
        assert_eq!(transcript_choice_from("[ui]\nmouse = \"off\"\n"), Ok(None));
        assert_eq!(
            transcript_choice_from("[ui]\ntranscript = \"rows\"\n"),
            Ok(Some(true))
        );
        assert_eq!(
            transcript_choice_from("[ui]\ntranscript = \" Quiet \"\n"),
            Ok(Some(false))
        );
        assert!(transcript_choice_from("[ui]\ntranscript = \"loud\"\n").is_err());
        let t = Config::from_toml_str("[ui]\ntranscript = \"rows\"\n").unwrap();
        assert_eq!(t.ui.transcript.as_deref(), Some("rows"));
        let c = Config::from_toml_str("[ui]\ncreatures = \"emoji\"\n").unwrap();
        assert_eq!(c.ui.creatures.as_deref(), Some("emoji"));
    }

    #[test]
    fn ui_theme_parses_dark_light_and_auto() {
        assert_eq!(theme_choice_from(""), ThemeChoice::Dark, "default dark");
        assert_eq!(
            theme_choice_from("[ui]\ntheme = \"light\"\n"),
            ThemeChoice::Light
        );
        assert_eq!(
            theme_choice_from("[ui]\ntheme = \" Auto \"\n"),
            ThemeChoice::Auto
        );
        assert_eq!(
            theme_choice_from("[ui]\ntheme = \"dark\"\n"),
            ThemeChoice::Dark
        );
        // Unknown words and bad text fall back to dark.
        assert_eq!(
            theme_choice_from("[ui]\ntheme = \"sepia\"\n"),
            ThemeChoice::Dark
        );
        assert_eq!(theme_choice_from("[ui\ntheme"), ThemeChoice::Dark);
        assert_eq!(theme_choice_from("[ui]\ntheme = 3\n"), ThemeChoice::Dark);
        // `auto` with and without `COLORFGBG`.
        let auto = ThemeChoice::Auto;
        assert!(!auto.is_light(None), "no COLORFGBG: dark");
        assert!(auto.is_light(Some("0;15")));
        assert!(auto.is_light(Some("0;default;7")));
        assert!(!auto.is_light(Some("15;0")));
        assert!(!auto.is_light(Some("garbage")));
        assert!(ThemeChoice::Light.is_light(None));
        assert!(!ThemeChoice::Dark.is_light(Some("0;15")));
        // The key is accepted by the strict config reader too.
        for word in ["dark", "light", "auto"] {
            let c = Config::from_toml_str(&format!("[ui]\ntheme = \"{word}\"\n")).unwrap();
            assert_eq!(c.ui.theme.as_deref(), Some(word));
        }
    }

    #[test]
    fn the_mouse_is_released_by_the_variable_or_the_config() {
        assert!(!mouse_released_from(None, ""));
        assert!(mouse_released_from(Some("1"), ""));
        assert!(!mouse_released_from(Some("0"), ""));
        assert!(mouse_released_from(None, "[ui]\nmouse = false\n"));
        // `[ui] theme` sits beside `mouse`.
        assert_eq!(
            Config::from_toml_str("[ui]\ntheme = \"light\"\n")
                .unwrap()
                .ui
                .theme
                .as_deref(),
            Some("light")
        );
        assert!(!mouse_released_from(None, "[ui]\nmouse = true\n"));
        assert!(
            Config::from_toml_str("[ui]\nmouse = false\n")
                .unwrap()
                .ui
                .mouse
                == Some(false)
        );
    }

    #[test]
    fn defaults_are_sane() {
        let cfg = Config::default();
        assert_eq!(cfg.default_model, None);
        assert_eq!(cfg.default_engine, None);
        assert_eq!(cfg.app.host, "127.0.0.1");
        assert_eq!(cfg.app.port, None);
    }

    #[test]
    fn the_mcp_inline_files_switch_leaves_the_config_loading() {
        let c = Config::from_toml_str(
            "[mcp]\ninline_files = false\n[mcp.files]\ncommand = [\"srv\"]\n",
        )
        .expect("loads");
        assert!(c.mcp.contains_key("files"));
        assert!(!c.mcp.contains_key("inline_files"));
    }

    #[test]
    fn app_config_default_is_loopback() {
        let app = AppConfig::default();
        assert_eq!(app.host, "127.0.0.1");
        assert_eq!(app.port, None);
    }

    #[test]
    fn parses_small_toml() {
        let raw = r#"
            default_model = "claude"
            default_engine = "claude-code"

            [app]
            host = "127.0.0.1"
            port = 8787
        "#;
        let cfg = Config::from_toml_str(raw).expect("parse");
        assert_eq!(cfg.default_model.as_deref(), Some("claude"));
        assert_eq!(cfg.default_engine, Some(EngineId::ClaudeCode));
        assert_eq!(cfg.app.host, "127.0.0.1");
        assert_eq!(cfg.app.port, Some(8787));
    }

    #[test]
    fn notify_defaults_are_on_and_unknown_keys_are_rejected() {
        let d = notify_from("");
        assert!(d.bell && d.desktop);
        assert_eq!(d.after_seconds, NOTIFY_AFTER_SECONDS);
        assert_eq!(notify_from("[other]\nx = 1\n"), d);
        let set = notify_from("[notify]\nbell = false\nafter_seconds = 0\n");
        assert!(!set.bell && set.desktop);
        assert_eq!(set.after_seconds, 0);
        // A typo'd key is refused by the full config and falls back to the
        // defaults in the reader.
        let raw = "[notify]\nbel = false\n";
        assert!(Config::from_toml_str(raw).is_err());
        assert_eq!(notify_from(raw), d);
        // An unset section is not written back.
        let out = toml::to_string(&Config::default()).unwrap();
        assert!(!out.contains("[notify]"), "{out}");
    }

    #[test]
    fn unknown_top_level_field_is_rejected() {
        let raw = r#"
            default_model = "claude"
            defualt_engine = "claude-code"
        "#;
        let err = Config::from_toml_str(raw).expect_err("typo'd key should be rejected");
        assert!(matches!(err, Error::Config(_)));
    }

    #[test]
    fn app_section_with_only_port_defaults_host() {
        let raw = r#"
            [app]
            port = 8741
        "#;
        let cfg = Config::from_toml_str(raw).expect("parse");
        assert_eq!(cfg.app.host, "127.0.0.1");
        assert_eq!(cfg.app.port, Some(8741));
    }

    #[test]
    fn ollama_num_ctx_and_egress_allow_parse() {
        let raw = r#"
            [ollama]
            num_ctx = 16384

            [egress]
            allow = ["llm.corp.example", "*.proxy.example"]
        "#;
        let cfg = Config::from_toml_str(raw).expect("parse");
        assert_eq!(cfg.ollama.num_ctx, Some(16_384));
        assert_eq!(cfg.egress.allow, ["llm.corp.example", "*.proxy.example"]);
        let none = Config::from_toml_str("").expect("parse");
        assert_eq!(none.ollama.num_ctx, None);
        assert!(none.egress.allow.is_empty());
        assert!(Config::from_toml_str("[ollama]\nnum_cxt = 1\n").is_err());
        // Unset sections are not written back.
        let saved = toml::to_string(&none).unwrap();
        assert!(
            !saved.contains("ollama") && !saved.contains("egress"),
            "{saved}"
        );
    }

    #[test]
    fn search_resolves_auto_explicit_off_and_bad_entries() {
        let none = |_: &str| false;
        let brave_key = |k: &str| k == "BRAVE_API_KEY";
        let tavily_key = |k: &str| k == "TAVILY_API_KEY";
        let p = |text: &str, env: &dyn Fn(&str) -> bool| {
            search_settings_from(text, env).map(|s| s.map(|s| s.provider))
        };
        // Unset or auto: brave with its key, tavily with its key, else keyless.
        assert_eq!(p("", &none), Ok(Some(SearchProvider::Keyless)));
        assert_eq!(p("", &brave_key), Ok(Some(SearchProvider::Brave)));
        assert_eq!(p("", &tavily_key), Ok(Some(SearchProvider::Tavily)));
        assert_eq!(
            p("[search]\nprovider = \"auto\"\n", &brave_key),
            Ok(Some(SearchProvider::Brave))
        );
        // An explicit choice wins over the environment.
        assert_eq!(
            p("[search]\nprovider = \"keyless\"\n", &brave_key),
            Ok(Some(SearchProvider::Keyless))
        );
        assert_eq!(p("[search]\nprovider = \"off\"\n", &brave_key), Ok(None));
        let s = search_settings_from(
            "[search]\nprovider = \"brave\"\nkey_env = \"MY_BRAVE\"\n",
            &none,
        )
        .unwrap()
        .unwrap();
        assert_eq!(s.key_var().as_deref(), Some("MY_BRAVE"));
        // searxng: https, or http only to this machine.
        let s = search_settings_from(
            "[search]\nprovider = \"searxng\"\nurl = \"https://searx.example/\"\n",
            &none,
        )
        .unwrap()
        .unwrap();
        assert_eq!(s.url.as_deref(), Some("https://searx.example"));
        assert_eq!(s.key_var(), None);
        assert!(
            search_settings_from(
                "[search]\nprovider = \"searxng\"\nurl = \"http://127.0.0.1:8888\"\n",
                &none
            )
            .is_ok()
        );
        for bad in [
            "[search]\nprovider = \"searxng\"\n",
            "[search]\nprovider = \"searxng\"\nurl = \"http://searx.example\"\n",
            "[search]\nprovider = \"searxng\"\nurl = \"https://u:p@searx.example\"\n",
            "[search]\nprovider = \"bing\"\n",
            "[search]\nprovider = \"brave\"\nkey_env = \"A-B\"\n",
        ] {
            assert!(search_settings_from(bad, &none).is_err(), "{bad}");
        }
        // The config struct accepts both sections (deny_unknown_fields).
        let cfg = Config::from_toml_str("[search]\nprovider = \"off\"\n[web]\nfetch = \"ask\"\n")
            .unwrap();
        assert_eq!(cfg.search.provider.as_deref(), Some("off"));
        assert_eq!(cfg.web.fetch.as_deref(), Some("ask"));
    }

    #[test]
    fn web_fetch_defaults_to_ask_and_a_typo_asks() {
        assert_eq!(web_fetch_from(""), WebFetch::Ask);
        assert_eq!(web_fetch_from("[web]\nfetch = \"deny\"\n"), WebFetch::Deny);
        assert_eq!(
            web_fetch_from("[web]\nfetch = \"allow\"\n"),
            WebFetch::Allow
        );
        assert_eq!(web_fetch_from("[web]\nfetch = \"ask\"\n"), WebFetch::Ask);
        assert_eq!(web_fetch_from("[web]\nfetch = \"alow\"\n"), WebFetch::Ask);
    }

    #[test]
    fn checkpoint_max_file_mib_defaults_and_a_policy_only_lowers_it() {
        assert_eq!(checkpoint_file_mib_from("", ""), 64);
        let user = "[checkpoints]\nmax_file_mib = 200\n";
        assert_eq!(checkpoint_file_mib_from(user, ""), 200);
        assert_eq!(
            checkpoint_file_mib_from(user, "[checkpoints]\nmax_file_mib = 16\n"),
            16
        );
        assert_eq!(
            checkpoint_file_mib_from("", "[checkpoints]\nmax_file_mib = 500\n"),
            64,
            "a repository never raises it"
        );
        assert_eq!(
            checkpoint_file_mib_from("[checkpoints]\nmax_file_mib = 0\n", ""),
            64
        );
        assert!(Config::from_toml_str(user).is_ok(), "the key is known");
    }

    #[test]
    fn the_search_doctor_line_has_each_state_and_never_the_key() {
        let set = |k: &str| k == "BRAVE_API_KEY";
        let unset = |_: &str| false;
        let line = |text: &str, env: &dyn Fn(&str) -> bool| {
            search_doctor_line(&search_settings_from(text, env), env)
        };
        assert_eq!(line("", &unset), "search: keyless (duckduckgo, wikipedia)");
        assert_eq!(line("", &set), "search: brave (key set)");
        assert_eq!(
            line("[search]\nprovider = \"brave\"\n", &unset),
            "search: brave (key missing: BRAVE_API_KEY)"
        );
        assert_eq!(line("[search]\nprovider = \"off\"\n", &set), "search: off");
        assert!(line("[search]\nprovider = \"x\"\n", &set).starts_with("search: off ("));
        assert_eq!(
            line(
                "[search]\nprovider = \"searxng\"\nurl = \"https://searx.example\"\n",
                &unset
            ),
            "search: searxng (searx.example)"
        );
    }

    #[test]
    fn unknown_app_field_is_rejected() {
        let raw = r#"
            [app]
            host = "127.0.0.1"
            prot = 8787
        "#;
        let err = Config::from_toml_str(raw).expect_err("typo'd key should be rejected");
        assert!(matches!(err, Error::Config(_)));
    }
}
