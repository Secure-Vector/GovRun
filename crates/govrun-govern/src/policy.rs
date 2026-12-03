//! The local policy file, `.govrun/policy.toml`: the enforce switch, the
//! verdict tiers, the egress allow list, limit overrides and the detection
//! flags.

use std::path::{Path, PathBuf};
use std::time::Duration;

use globset::{Glob, GlobBuilder, GlobSet, GlobSetBuilder};
use govrun_core::{Severity, VerdictKind};
use govrun_tools::{Intent, Limits, ShapeClass, ToolKind};
use serde::Deserialize;

/// Where the policy lives inside a workspace.
pub const POLICY_PATH: &str = ".govrun/policy.toml";

/// The built-in verdict rules as a `[tiers]` table: the default file
/// carries it commented out, and `p` writes it when the file has none.
pub const DEFAULT_TIERS: &str = r#"[tiers]
rules = [
  { match = { tool = "bash", shape = ["Privilege", "NetworkExec", "PipedExec", "HistoryRewrite"] }, verdict = "deny", reason = "destructive shell" },
  { match = { tool = "bash", shape = ["Delete", "ForceDelete", "WriteOutsideWorkspace", "ForcePush", "Amend", "Discard", "GitConfig", "Publish"] }, verdict = "ask" },
  { match = { tool = ["edit", "write", "patch"], path = ["Cargo.lock", ".github/**", "**/*.pem"] }, verdict = "ask" },
  { match = { tool = "fetch" }, verdict = "allow" },
]
"#;

/// The shapes `s` can allow for a session under a built-in rule's ask.
/// Every other shape the built-in rules ask for asks every time.
pub const GRANTABLE_SHAPES: &[ShapeClass] = &[
    ShapeClass::ForcePush,
    ShapeClass::Amend,
    ShapeClass::Delete,
    ShapeClass::ForceDelete,
    ShapeClass::WriteOutsideWorkspace,
];

/// The default file after its first line (see [`Policy::default_text`]).
const DEFAULT_TEXT: &str = r#"#
# The native harness observes by default: every tool call is checked and
# recorded as "would allow", "would block" or "would ask", and still runs.
# Set `enforce = true` (or run `govrun --enforce`) to make deny stop a call
# and ask pause it until you answer.
enforce = false

# Verdict tiers, evaluated top to bottom; the first matching rule decides.
# A call no rule matches is allowed. Match fields (all given ones must
# match): tool (name or list), path (globs relative to the workspace, any
# target matching counts), shape (bash command classes, any listed one
# present), host (exact, or "*.suffix").
# Bash calls carry no file paths, so path rules do not see the files a
# shell command writes; the shape rules cover shell commands.
# Paths outside the workspace match as absolute paths with one leading
# slash, for example `path = "/etc/**"`.
# Leaving out `[tiers]` keeps the built-in rules below; uncomment them to
# make them this repository's own rules. `rules = []` opts out.
# [tiers]
# rules = [
#   { match = { tool = "bash", shape = ["Privilege", "NetworkExec", "PipedExec", "HistoryRewrite"] }, verdict = "deny", reason = "destructive shell" },
#   { match = { tool = "bash", shape = ["Delete", "ForceDelete", "WriteOutsideWorkspace", "ForcePush", "Amend", "Discard", "GitConfig", "Publish"] }, verdict = "ask" },
#   { match = { tool = ["edit", "write", "patch"], path = ["Cargo.lock", ".github/**", "**/*.pem"] }, verdict = "ask" },
#   { match = { tool = "fetch" }, verdict = "allow" },
# ]

# Hosts this repository's shell commands may send data to without an ask:
# exact names or "*.suffix". Any other host asks. The fetch tool follows
# your own user config ([web] and [egress]), not this list.
[egress]
allow = []

# Optional overrides of the tool limits, by name:
# read_max_bytes, outline_threshold_lines, read_window_lines,
# grep_max_matches, glob_max_entries, grep_timeout_s, bash_timeout_s,
# bash_output_cap, fetch_max_bytes, fetch_timeout_s; call_deadline_s (the
# ceiling on one model call) only lowers the user's.
[limits]
# bash_timeout_s = 120

# Detection flags. They are recorded, never block. Each takes true/false,
# a severity ("low", "medium", "high", "critical"), or a table.
[flags]
secret_in_output = "high"
large_change = { lines = 400, files = 20, severity = "medium" }
destructive_shape_observed = true
egress_new_host = "low"
write_outside_git = "low"

# The native harness's model settings: `window` overrides the context
# window in tokens, `soft_cap_pct` is where compaction starts (default 60),
# `demote_at_pct` is where read results start turning into one-line stubs
# (default 40), `demote_large_tokens` is the size of a result that turns
# into a stub at any context use (default 8000),
# `effort` is the reasoning effort: "low", "medium", "high" or "max"
# (unset: the provider's default).
[model]
# window = 200000
# soft_cap_pct = 60
# demote_at_pct = 40
# demote_large_tokens = 8000
# effort = "high"
"#;

/// Why a policy could not be loaded.
#[derive(Debug, thiserror::Error)]
pub enum PolicyError {
    #[error("cannot read {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("policy.toml: {0}")]
    Parse(String),
    #[error("policy.toml: unknown key `{0}`")]
    UnknownKey(String),
    #[error("policy.toml: {key}: bad glob `{glob}`: {reason}")]
    BadGlob {
        key: String,
        glob: String,
        reason: String,
    },
    #[error("policy.toml: {key}: {reason}")]
    BadValue { key: String, reason: String },
}

/// One value or a list of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OneOrMany<T> {
    One(T),
    Many(Vec<T>),
}

impl<T> OneOrMany<T> {
    pub fn as_slice(&self) -> &[T] {
        match self {
            OneOrMany::One(v) => std::slice::from_ref(v),
            OneOrMany::Many(v) => v,
        }
    }
}

/// What a rule matches. Every field given must match; an empty match
/// matches every call.
#[derive(Debug, Clone, Default)]
pub struct Match {
    pub tool: Option<OneOrMany<String>>,
    pub path: Option<OneOrMany<String>>,
    pub shape: Option<OneOrMany<ShapeClass>>,
    pub host: Option<OneOrMany<String>>,
    /// MCP calls only: the server name.
    pub server: Option<OneOrMany<String>>,
    /// MCP calls only: the server's tool name (`*` globs).
    pub mcp_tool: Option<OneOrMany<String>>,
    globs: Option<GlobSet>,
}

impl PartialEq for Match {
    fn eq(&self, other: &Self) -> bool {
        self.tool == other.tool
            && self.path == other.path
            && self.shape == other.shape
            && self.host == other.host
            && self.server == other.server
            && self.mcp_tool == other.mcp_tool
    }
}

impl Match {
    /// A match built in code, with its path globs compiled.
    pub fn compiled(
        tool: Option<OneOrMany<String>>,
        path: Option<OneOrMany<String>>,
        shape: Option<OneOrMany<ShapeClass>>,
        host: Option<OneOrMany<String>>,
    ) -> Result<Match, PolicyError> {
        let mut m = Match {
            tool,
            path,
            shape,
            host,
            server: None,
            mcp_tool: None,
            globs: None,
        };
        m.compile()?;
        Ok(m)
    }

    /// Compiles the `path` globs. Must run after `path` is set or changed;
    /// [`Match::compiled`], [`Rule::new`] and [`Policy::parse`] do it.
    pub fn compile(&mut self) -> Result<(), PolicyError> {
        self.compile_at("match.path")
    }

    fn compile_at(&mut self, key: &str) -> Result<(), PolicyError> {
        let Some(paths) = &self.path else {
            self.globs = None;
            return Ok(());
        };
        let mut set = GlobSetBuilder::new();
        for p in paths.as_slice() {
            // On Windows a rule may name a drive the way Windows writes it
            // (`C:\x\**`, `C:/x/**`): read as the `/C:/x/**` a path outside
            // the workspace is matched as.
            let drive = if cfg!(windows) {
                drive_pattern(p)
            } else {
                None
            };
            let p = drive.as_ref().unwrap_or(p);
            set.add(glob(key, p)?);
            // Where names fold (macOS, Windows), the folded pattern too, so
            // `ſecrets/x` meets a `secrets/**` rule ([`fold_path`]).
            if FOLD_PATHS {
                set.add(glob(key, &govrun_floor::fold_name(p))?);
            }
        }
        let built = set.build().map_err(|e| PolicyError::BadGlob {
            key: key.to_string(),
            glob: paths.as_slice().join(", "),
            reason: e.to_string(),
        })?;
        self.globs = Some(built);
        Ok(())
    }

    /// True when every given field matches `intent`. `rel_paths` are the
    /// intent's targets relative to the workspace, `/`-separated.
    pub fn matches(&self, intent: &Intent, rel_paths: &[String]) -> bool {
        if let Some(tools) = &self.tool {
            let name = intent.kind.name();
            // A job's start is a bash command: a bash rule judges it too.
            let shell = (intent.kind == ToolKind::Job && intent.shape.is_some())
                || intent.kind == ToolKind::Test;
            // A patch is edits and writes: an edit or write rule judges it.
            let patch = intent.kind == ToolKind::Patch;
            if !tools.as_slice().iter().any(|t| {
                let t = t.trim();
                t.eq_ignore_ascii_case(name)
                    || (shell && t.eq_ignore_ascii_case(ToolKind::Bash.name()))
                    || (patch
                        && (t.eq_ignore_ascii_case(ToolKind::Edit.name())
                            || t.eq_ignore_ascii_case(ToolKind::Write.name())))
            }) {
                return false;
            }
        }
        if self.path.is_some() {
            match &self.globs {
                Some(globs) => {
                    if !rel_paths
                        .iter()
                        .any(|p| globs.is_match(p) || (FOLD_PATHS && globs.is_match(fold_path(p))))
                    {
                        return false;
                    }
                }
                // A path rule whose globs were never compiled is a bug in
                // the code that built it. Debug builds stop here; release
                // builds treat it as matching every path, so a deny rule
                // fails closed instead of silently matching nothing.
                None => debug_assert!(
                    false,
                    "Match with `path` used before compile(); build it with Match::compiled or Rule::new"
                ),
            }
        }
        if let Some(shapes) = &self.shape {
            let Some(shape) = &intent.shape else {
                return false;
            };
            if !shapes.as_slice().iter().any(|c| shape.classes.contains(c)) {
                return false;
            }
        }
        if let Some(hosts) = &self.host {
            let Some(host) = &intent.network else {
                return false;
            };
            if !hosts.as_slice().iter().any(|h| host_matches(h, host)) {
                return false;
            }
        }
        if self.server.is_some() || self.mcp_tool.is_some() {
            let Some((server, tool)) = intent.mcp_target() else {
                return false;
            };
            if let Some(servers) = &self.server
                && !servers.as_slice().iter().any(|s| s.trim() == server)
            {
                return false;
            }
            if let Some(tools) = &self.mcp_tool
                && !tools
                    .as_slice()
                    .iter()
                    .any(|t| govrun_core::ext::glob_match(t.trim(), tool))
            {
                return false;
            }
        }
        true
    }
}

/// Path rules compare names as the file system does: folded on macOS and
/// Windows (case, Unicode case folding, decomposition). On Linux a folded
/// spelling names another file, so it is never folded there (an allow rule
/// must not reach a different file).
const FOLD_PATHS: bool = cfg!(any(windows, target_os = "macos"));

/// `p` as the floor folds names ([`govrun_floor::fold_name`]).
fn fold_path(p: &str) -> String {
    govrun_floor::fold_name(p)
}

/// A path pattern that starts with a drive (`C:\x\**`, `C:/x`,
/// `\\?\C:\x`) as the form path rules match a path outside the workspace
/// in: `/C:/x/**`, every `\` written `/`. `None` for any other pattern.
pub fn drive_pattern(p: &str) -> Option<String> {
    let t = p.trim();
    let t = t.strip_prefix(r"\\?\").unwrap_or(t);
    let b = t.as_bytes();
    if !(b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/'))
    {
        return None;
    }
    Some(format!("/{}", t.replace('\\', "/")))
}

fn glob(key: &str, pattern: &str) -> Result<Glob, PolicyError> {
    GlobBuilder::new(pattern)
        .literal_separator(true)
        .case_insensitive(cfg!(any(windows, target_os = "macos")))
        .build()
        .map_err(|e| PolicyError::BadGlob {
            key: key.to_string(),
            glob: pattern.to_string(),
            reason: e.to_string(),
        })
}

/// Exact host (case-insensitive), or `*.suffix` for any subdomain of it.
pub fn host_matches(pattern: &str, host: &str) -> bool {
    let pattern = pattern.trim().to_ascii_lowercase();
    let host = host.trim().to_ascii_lowercase();
    match pattern.strip_prefix("*.") {
        Some(suffix) => host.len() > suffix.len() && host.ends_with(&format!(".{suffix}")),
        None => pattern == host,
    }
}

/// One verdict tier.
#[derive(Debug, Clone, PartialEq)]
pub struct Rule {
    pub when: Match,
    pub verdict: VerdictKind,
    pub reason: Option<String>,
}

impl Rule {
    /// A rule built in code; compiles `when`'s path globs.
    pub fn new(
        mut when: Match,
        verdict: VerdictKind,
        reason: Option<String>,
    ) -> Result<Rule, PolicyError> {
        when.compile()?;
        Ok(Rule {
            when,
            verdict,
            reason,
        })
    }

    /// True when this rule is one of GovRun's built-in rules (the default
    /// policy's, or the same rule written in a repository's file), not a
    /// rule of the repository's own.
    pub fn is_builtin(&self) -> bool {
        builtin_rules().contains(self)
    }
}

/// Overrides of [`Limits`] fields; `None` keeps the base value.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LimitOverrides {
    pub read_max_bytes: Option<usize>,
    pub outline_threshold_lines: Option<usize>,
    pub read_window_lines: Option<usize>,
    pub grep_max_matches: Option<usize>,
    pub glob_max_entries: Option<usize>,
    pub grep_timeout_s: Option<u64>,
    pub bash_timeout_s: Option<u64>,
    pub bash_output_cap: Option<usize>,
    pub fetch_max_bytes: Option<usize>,
    pub fetch_timeout_s: Option<u64>,
    /// Jobs one session may run at once.
    pub jobs: Option<usize>,
    /// The ceiling on one model call; it only lowers the user's
    /// `[limits] call_deadline_s` (and the ceiling sized from a request).
    pub call_deadline_s: Option<u64>,
}

/// The `[model]` section: context window override and compaction point.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelSettings {
    /// The provider the repository proposes: read by the setup card,
    /// ignored by the gate.
    pub provider: Option<String>,
    /// The model the repository proposes: read by the setup card,
    /// ignored by the gate.
    pub model: Option<String>,
    pub window: Option<u32>,
    pub soft_cap_pct: Option<u8>,
    /// Context use (percent) from which consumed results become stubs.
    pub demote_at_pct: Option<u8>,
    /// A result this many tokens or more becomes a stub at any use.
    pub demote_large_tokens: Option<u32>,
    /// Reasoning effort (`low`, `medium`, `high`, `max`); unset leaves the
    /// provider's own default. How a level is sent depends on the model's
    /// effort map; a model that cannot map it is sent nothing.
    pub effort: Option<govrun_provider::Effort>,
}

/// Project instruction files read beside the brief when `[brief] also`
/// is absent.
pub const DEFAULT_INSTRUCTION_FILES: [&str; 3] = ["AGENTS.md", "CLAUDE.md", "GEMINI.md"];

/// The `[brief]` section: `also`, the project instruction files read
/// beside `.govrun/brief.md` (plain file names; `[]` turns them off).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BriefSettings {
    pub also: Option<Vec<String>>,
}

impl BriefSettings {
    /// The file names to read: `also`, else [`DEFAULT_INSTRUCTION_FILES`].
    pub fn instruction_files(&self) -> Vec<String> {
        match &self.also {
            Some(v) => v.clone(),
            None => DEFAULT_INSTRUCTION_FILES
                .iter()
                .map(|s| s.to_string())
                .collect(),
        }
    }
}

/// True when `name` may be read as a project instruction file: a `.md`
/// or `.txt` file (any case) that the safety floor does not treat as a
/// secret, and never a `credentials*` file, whatever its extension (it is
/// loaded into every request).
pub fn instruction_name_allowed(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let base = lower.rsplit(['/', '\\']).next().unwrap_or(&lower);
    (lower.ends_with(".md") || lower.ends_with(".txt"))
        && !govrun_floor::is_secret_file(name)
        && !base.starts_with("credentials")
}

/// `[brief] also` with every name checked: a name that is not a plain
/// file name fails the policy; a plain name that is not a `.md` or `.txt`
/// file, or that the floor treats as a secret, is dropped with a warning.
fn parse_brief(v: &toml::Value, warnings: &mut Vec<String>) -> Result<BriefSettings, PolicyError> {
    let mut b: BriefSettings = section("brief", v)?;
    for name in b.also.iter().flatten() {
        let plain = !name.is_empty()
            && name.len() <= 255
            && name != "."
            && name != ".."
            && !name.contains(['/', '\\'])
            && !name.chars().any(char::is_control);
        if !plain {
            return Err(bad(
                "brief.also",
                "expected plain file names such as \"AGENTS.md\"",
            ));
        }
    }
    if let Some(also) = b.also.as_mut() {
        also.retain(|name| {
            let ok = instruction_name_allowed(name);
            if !ok {
                warnings.push(format!(
                    "[brief] also: `{}` skipped; only .md or .txt files that are not secrets are read",
                    govrun_floor::sanitize(name)
                ));
            }
            ok
        });
    }
    Ok(b)
}

/// One detection flag's switch and severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlagSetting {
    pub enabled: bool,
    pub severity: Severity,
}

impl FlagSetting {
    pub const fn on(severity: Severity) -> FlagSetting {
        FlagSetting {
            enabled: true,
            severity,
        }
    }
}

/// The `large_change` flag: one edit over `lines`, or a task touching more
/// than `files` distinct files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LargeChange {
    pub enabled: bool,
    pub severity: Severity,
    pub lines: u32,
    pub files: u32,
}

/// The detection flags. They feed `Flag` events and never block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlagConfig {
    pub secret_in_output: FlagSetting,
    pub large_change: LargeChange,
    /// The severity is used when the local verdict was deny; other
    /// destructive runs are medium.
    pub destructive_shape_observed: FlagSetting,
    pub egress_new_host: FlagSetting,
    pub write_outside_git: FlagSetting,
}

impl Default for FlagConfig {
    fn default() -> Self {
        FlagConfig {
            secret_in_output: FlagSetting::on(Severity::High),
            large_change: LargeChange {
                enabled: true,
                severity: Severity::Medium,
                lines: 400,
                files: 20,
            },
            destructive_shape_observed: FlagSetting::on(Severity::High),
            egress_new_host: FlagSetting::on(Severity::Low),
            write_outside_git: FlagSetting::on(Severity::Low),
        }
    }
}

/// The parsed local policy.
#[derive(Debug, Clone, PartialEq)]
pub struct Policy {
    pub enforce: bool,
    pub rules: Vec<Rule>,
    /// The hosts the safety floor's `network-new-host` check lets through:
    /// the user's `[egress] allow`, plus the repository's once the user
    /// confirmed its proposals ([`Policy::repo_confirmed`]).
    pub egress_allow: Vec<String>,
    /// The repository file's own `[egress] allow`: a proposal until the
    /// user confirms it for this repository (`/egress confirm`).
    pub repo_egress_allow: Vec<String>,
    /// The user config's `[egress] allow`.
    pub user_egress_allow: Vec<String>,
    /// The repository file's own `[floor] acknowledged`: a proposal
    /// until the user confirms it for this repository.
    pub repo_floor_acknowledged: Vec<govrun_floor::Category>,
    /// The user config's `[floor] acknowledged`.
    pub user_floor_acknowledged: Vec<govrun_floor::Category>,
    /// Whether the user confirmed this repository's proposals (its
    /// `[egress] allow` and `[floor] acknowledged`, as they are now).
    pub repo_confirmed: bool,
    pub limits: LimitOverrides,
    pub flags: FlagConfig,
    /// The native harness's `[model]` settings.
    pub model: ModelSettings,
    /// Things worth telling the user that are not errors, such as
    /// "enforce with no rules".
    pub warnings: Vec<String>,
    /// The safety floor's Ask-tier categories let through to the normal
    /// gate: the user config's `[floor] acknowledged`, plus the
    /// repository's once confirmed. Recorded at task start.
    pub floor_acknowledged: Vec<govrun_floor::Category>,
    /// `[gate] auto_approve`: the gate answers ask verdicts (policy
    /// tiers, the app, hooks) `allow` itself. It never touches a deny, the
    /// safety floor, or observe mode. `None` when the file does not set
    /// it: the user's `[gate] auto_approve` decides, else it is on.
    /// `--manual` and `--auto` beat it for one run.
    pub auto_approve: Option<bool>,
    /// `[brief]`: the project instruction files read beside the brief.
    pub brief: BriefSettings,
    /// `[[hooks]]` the repository defines. Inert until the user approves
    /// them (see [`govrun_core::ext`]).
    pub repo_hooks: Vec<govrun_core::ext::HookDef>,
    /// `[mcp.<name>]` servers the repository defines. Inert until
    /// approved.
    pub repo_mcp: std::collections::BTreeMap<String, govrun_core::ext::McpDef>,
    /// `[budget]`: spend limits that tighten the user's (`session_usd`,
    /// `month_usd`); the user cannot raise them in a session.
    pub budget: govrun_core::budget::Limits,
    /// `[decision] delegate = false`: no decision model answers an ask in
    /// this repository (it may still annotate). A repository can only
    /// forbid delegation, never turn it on or widen it.
    pub decision_delegate_forbidden: bool,
    /// The repository file's own `[behaviour]` table: applied only where
    /// it is stricter than the user's setting.
    pub repo_behaviour: crate::behaviour::Table,
    /// The behaviour rules' settings in force: the user's `[behaviour]`
    /// over the defaults, plus the repository's stricter entries.
    pub behaviour: crate::behaviour::Settings,
}

const ENFORCE_NO_RULES: &str =
    "enforce with no rules: every call is allowed; remove `rules = []` to keep the defaults";

/// `[decision]` in a repository's policy: `model` (the decision model the
/// harness reads), `key_env` (ignored with a warning by the harness) and
/// `delegate = false`. Returns whether delegation is forbidden. Anything
/// that would turn delegation on or set its threshold or exclusions is
/// refused: those are the user's alone.
fn parse_decision(v: &toml::Value) -> Result<bool, PolicyError> {
    let t = v
        .as_table()
        .ok_or_else(|| bad("decision", "expected a table"))?;
    let mut forbidden = false;
    for (k, x) in t {
        match k.as_str() {
            "model" | "key_env" => {}
            "delegate" => match x.as_bool() {
                Some(false) => forbidden = true,
                _ => {
                    return Err(bad(
                        "decision.delegate",
                        "a repository can only set delegate = false; what a decision model may answer is set in your user config",
                    ));
                }
            },
            _ => {
                return Err(bad(
                    &format!("decision.{k}"),
                    "is read from your user config only, never a repository file; a repository may set only model and delegate = false",
                ));
            }
        }
    }
    Ok(forbidden)
}

/// `[gate]`: only `auto_approve`, true or false (`None` when absent).
fn parse_gate(v: &toml::Value) -> Result<Option<bool>, PolicyError> {
    let t = v
        .as_table()
        .ok_or_else(|| bad("gate", "expected a table"))?;
    let mut on = None;
    for (k, x) in t {
        if k != "auto_approve" {
            return Err(PolicyError::UnknownKey(format!("gate.{k}")));
        }
        on = Some(
            x.as_bool()
                .ok_or_else(|| bad("gate.auto_approve", "expected true or false"))?,
        );
    }
    Ok(on)
}

/// `[floor]`: only `acknowledged`, a list of Ask-tier category names. A
/// Block-tier name, `opaque-command` or an unknown name is an error:
/// `floor: "audit-tamper" cannot be acknowledged`.
fn parse_floor(v: &toml::Value) -> Result<Vec<govrun_floor::Category>, PolicyError> {
    let t = v
        .as_table()
        .ok_or_else(|| bad("floor", "expected a table"))?;
    let mut out = Vec::new();
    for (k, list) in t {
        if k != "acknowledged" {
            return Err(PolicyError::UnknownKey(format!("floor.{k}")));
        }
        let list = list
            .as_array()
            .ok_or_else(|| bad("floor.acknowledged", "expected a list of category names"))?;
        for item in list {
            let name = item
                .as_str()
                .ok_or_else(|| bad("floor.acknowledged", "expected a list of category names"))?;
            match govrun_floor::Category::from_name(name) {
                Some(c) if c.can_acknowledge() => {
                    if !out.contains(&c) {
                        out.push(c);
                    }
                }
                _ => {
                    return Err(PolicyError::Parse(format!(
                        "floor: \"{name}\" cannot be acknowledged"
                    )));
                }
            }
        }
    }
    Ok(out)
}

/// Deserializes one top-level section; unknown keys come back as
/// `<section>.<key>`.
fn section<T: serde::de::DeserializeOwned>(name: &str, v: &toml::Value) -> Result<T, PolicyError> {
    v.clone().try_into().map_err(|e: toml::de::Error| {
        let msg = e.message().to_string();
        match unknown_field(&msg) {
            Some(key) => PolicyError::UnknownKey(format!("{name}.{key}")),
            None => bad(name, &msg),
        }
    })
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct EgressFile {
    #[serde(default)]
    allow: Vec<String>,
}

fn rule(when: Match, verdict: VerdictKind, reason: Option<&str>) -> Rule {
    Rule::new(when, verdict, reason.map(str::to_string)).expect("built-in globs compile")
}

fn names(v: &[&str]) -> OneOrMany<String> {
    OneOrMany::Many(v.iter().map(|s| s.to_string()).collect())
}

/// The built-in verdict rules: the default policy's (and the default
/// file's) `[tiers]`.
fn default_rules() -> Vec<Rule> {
    use ShapeClass::*;
    vec![
        rule(
            Match {
                tool: Some(OneOrMany::One("bash".into())),
                shape: Some(OneOrMany::Many(vec![
                    Privilege,
                    NetworkExec,
                    PipedExec,
                    HistoryRewrite,
                ])),
                ..Match::default()
            },
            VerdictKind::Deny,
            Some("destructive shell"),
        ),
        rule(
            Match {
                tool: Some(OneOrMany::One("bash".into())),
                shape: Some(OneOrMany::Many(vec![
                    Delete,
                    ForceDelete,
                    WriteOutsideWorkspace,
                    ForcePush,
                    Amend,
                    Discard,
                    GitConfig,
                    Publish,
                ])),
                ..Match::default()
            },
            VerdictKind::Ask,
            None,
        ),
        rule(
            Match {
                tool: Some(names(&["edit", "write", "patch"])),
                path: Some(names(&["Cargo.lock", ".github/**", "**/*.pem"])),
                ..Match::default()
            },
            VerdictKind::Ask,
            None,
        ),
        rule(
            Match {
                tool: Some(OneOrMany::One("fetch".into())),
                ..Match::default()
            },
            VerdictKind::Allow,
            None,
        ),
    ]
}

/// The rules counted as built-in: today's, and the two shell rules an
/// earlier `govrun init` wrote into repository files.
fn builtin_rules() -> &'static [Rule] {
    static RULES: std::sync::OnceLock<Vec<Rule>> = std::sync::OnceLock::new();
    RULES.get_or_init(|| {
        let mut rules = default_rules();
        rules.extend(old_template_rules());
        rules
    })
}

/// The previous template's shell rules: a deny that held ForcePush and
/// HistoryRewrite, and an ask for deletes and writes outside.
fn old_template_rules() -> Vec<Rule> {
    use ShapeClass::*;
    vec![
        rule(
            Match {
                tool: Some(OneOrMany::One("bash".into())),
                shape: Some(OneOrMany::Many(vec![
                    ForcePush,
                    HistoryRewrite,
                    Privilege,
                    NetworkExec,
                    PipedExec,
                ])),
                ..Match::default()
            },
            VerdictKind::Deny,
            Some("destructive shell"),
        ),
        rule(
            Match {
                tool: Some(OneOrMany::One("bash".into())),
                shape: Some(OneOrMany::Many(vec![
                    Delete,
                    ForceDelete,
                    WriteOutsideWorkspace,
                ])),
                ..Match::default()
            },
            VerdictKind::Ask,
            None,
        ),
    ]
}

impl Policy {
    /// True when the rules include the previous template's deny for
    /// ForcePush and HistoryRewrite (`govrun doctor` says to remove it).
    pub fn has_old_builtin_deny(&self) -> bool {
        let old = &old_template_rules()[0];
        self.rules.iter().any(|r| r == old)
    }

    /// A repository deny that a built-in ask before it makes unreachable
    /// for some shape: (deny index, ask index, the shape), first found.
    pub fn unreachable_deny(&self) -> Option<(usize, usize, ShapeClass)> {
        for (d, deny) in self.rules.iter().enumerate() {
            if deny.verdict != VerdictKind::Deny || deny.is_builtin() {
                continue;
            }
            let Some(shapes) = &deny.when.shape else {
                continue;
            };
            for (a, ask) in self.rules[..d].iter().enumerate() {
                // Tools compared as sets: `"bash"` and `["bash"]` are one.
                let tools = |m: &Match| {
                    let mut t: Vec<String> = m
                        .tool
                        .as_ref()
                        .map(|t| {
                            t.as_slice()
                                .iter()
                                .map(|x| x.trim().to_ascii_lowercase())
                                .collect()
                        })
                        .unwrap_or_default();
                    t.sort();
                    t.dedup();
                    t
                };
                let same_tool = deny.when.tool.is_none() || tools(&deny.when) == tools(&ask.when);
                if ask.verdict != VerdictKind::Ask || !ask.is_builtin() || !same_tool {
                    continue;
                }
                let Some(asked) = &ask.when.shape else {
                    continue;
                };
                if let Some(c) = shapes
                    .as_slice()
                    .iter()
                    .find(|c| asked.as_slice().contains(c))
                {
                    return Some((d, a, *c));
                }
            }
        }
        None
    }
}

impl Default for Policy {
    /// The built-in policy used when `.govrun/policy.toml` is missing.
    fn default() -> Self {
        let rules = default_rules();
        Policy {
            enforce: false,
            rules,
            egress_allow: Vec::new(),
            repo_egress_allow: Vec::new(),
            user_egress_allow: Vec::new(),
            repo_floor_acknowledged: Vec::new(),
            user_floor_acknowledged: Vec::new(),
            repo_confirmed: false,
            limits: LimitOverrides::default(),
            flags: FlagConfig::default(),
            model: ModelSettings::default(),
            warnings: Vec::new(),
            floor_acknowledged: Vec::new(),
            auto_approve: None,
            brief: BriefSettings::default(),
            repo_hooks: Vec::new(),
            repo_mcp: Default::default(),
            budget: Default::default(),
            decision_delegate_forbidden: false,
            repo_behaviour: Default::default(),
            behaviour: Default::default(),
        }
    }
}

impl Policy {
    /// Reads `<workspace>/.govrun/policy.toml`; a missing file is the
    /// built-in default policy.
    pub fn load(workspace: &Path) -> Result<Policy, PolicyError> {
        let path = workspace.join(POLICY_PATH);
        match std::fs::read_to_string(&path) {
            Ok(text) => Policy::parse(&text).and_then(|p| p.check_programs(workspace)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Policy::default()),
            Err(source) => Err(PolicyError::Io { path, source }),
        }
    }

    /// Refuses a repository hook or MCP server whose program the approval
    /// could not pin (see [`govrun_core::ext::repo_program_ok`]).
    pub fn check_programs(self, workspace: &Path) -> Result<Policy, PolicyError> {
        for (i, h) in self.repo_hooks.iter().enumerate() {
            if let Some(p) = h.command.first() {
                govrun_core::ext::repo_program_ok(p, workspace)
                    .map_err(|e| bad(&format!("hooks[{i}].command"), &e))?;
            }
        }
        for (n, d) in &self.repo_mcp {
            if let Some(p) = d.command.first() {
                govrun_core::ext::repo_program_ok(p, workspace)
                    .map_err(|e| bad(&format!("mcp.{n}.command"), &e))?;
            }
        }
        Ok(self)
    }

    /// Parses policy text. Unknown keys are an error naming the key.
    pub fn parse(text: &str) -> Result<Policy, PolicyError> {
        let top: toml::Table =
            toml::from_str(text).map_err(|e| PolicyError::Parse(e.to_string()))?;
        let mut enforce = false;
        let mut raw_rules: Option<Vec<toml::Value>> = None;
        let mut egress = EgressFile::default();
        let mut limits = LimitOverrides::default();
        let mut flags = FlagConfig::default();
        let mut model = ModelSettings::default();
        let mut floor_acknowledged = Vec::new();
        let mut auto_approve = None;
        let mut brief = BriefSettings::default();
        let mut brief_warnings = Vec::new();
        let mut repo_hooks = Vec::new();
        let mut repo_mcp = std::collections::BTreeMap::new();
        let mut budget = govrun_core::budget::Limits::default();
        let mut decision_delegate_forbidden = false;
        let mut repo_behaviour = crate::behaviour::Table::new();
        for (k, v) in &top {
            match k.as_str() {
                "enforce" => {
                    enforce = v
                        .as_bool()
                        .ok_or_else(|| bad("enforce", "expected true or false"))?
                }
                "tiers" => {
                    let t = v
                        .as_table()
                        .ok_or_else(|| bad("tiers", "expected a table"))?;
                    for (tk, tv) in t {
                        if tk != "rules" {
                            return Err(PolicyError::UnknownKey(format!("tiers.{tk}")));
                        }
                        raw_rules = Some(
                            tv.as_array()
                                .ok_or_else(|| bad("tiers.rules", "expected a list"))?
                                .clone(),
                        );
                    }
                }
                "egress" => egress = section("egress", v)?,
                // Answering from another device is the user's choice
                // alone: a repository cannot turn it on or aim it.
                "remote" => {
                    return Err(bad(
                        "remote",
                        "[remote] is read from your user config only, never a repository file",
                    ));
                }
                // The learning record and its rating line are the user's
                // alone: a repository cannot seed, read or switch them.
                "learning" => {
                    return Err(bad(
                        "learning",
                        "[learning] is read from your user config only, never a repository file",
                    ));
                }
                // Where prices are read from is the user's choice alone: a
                // repository cannot point the price check at its own file.
                "prices" => {
                    return Err(bad(
                        "prices",
                        "[prices] is read from your user config only, never a repository file",
                    ));
                }
                // How the transcript draws is the user's choice alone.
                "ui" => {
                    return Err(bad(
                        "ui",
                        "[ui] is read from your user config only, never a repository file",
                    ));
                }
                "limits" => {
                    // How long a run may sit idle is the user's choice
                    // alone: a repository cannot set or lengthen it.
                    if v.get("idle_minutes").is_some() {
                        return Err(bad(
                            "limits",
                            "[limits] idle_minutes is read from your user config only, never a repository file",
                        ));
                    }
                    limits = section("limits", v)?
                }
                "model" => {
                    // A repository cannot pick the key variable or run a
                    // command for the key: accepted, ignored, warned.
                    let mut v = v.clone();
                    if let Some(t) = v.as_table_mut() {
                        for k in ["key_env", "key_command"] {
                            if t.remove(k).is_some() {
                                brief_warnings.push(format!(
                                    "[model] {k} in a repository policy is ignored: a repository cannot choose the key"
                                ));
                            }
                        }
                    }
                    model = section("model", &v)?
                }
                "floor" => floor_acknowledged = parse_floor(v)?,
                "gate" => auto_approve = parse_gate(v)?,
                "brief" => brief = parse_brief(v, &mut brief_warnings)?,
                "hooks" => repo_hooks = parse_hooks(v)?,
                "mcp" => repo_mcp = parse_mcp(v)?,
                "flags" => {
                    flags = parse_flags(
                        v.as_table()
                            .ok_or_else(|| bad("flags", "expected a table"))?,
                    )?
                }
                // `[decision] model` is read by the harness; a repository
                // may forbid delegation and nothing more.
                "decision" => decision_delegate_forbidden = parse_decision(v)?,
                // The behaviour rules: a repository may only tighten them.
                "behaviour" => {
                    repo_behaviour =
                        crate::behaviour::parse_table(v).map_err(|e| bad("behaviour", &e))?
                }
                // Read by govrun-team (subagent limits).
                "team" => {}
                // Read by govrun-agent (context strategist settings).
                "context" => {}
                // Read by the harness (precedent recall).
                "precedent" => {}
                // Read by govrun-agent (`[sensors] enabled`, `budget_secs`).
                "sensors" => {}
                // Read by the harness (`[lessons] enabled`, `since_days`).
                "lessons" => {}
                // Read by the agent (`[checkpoints] max_file_mib`, which a
                // repository may only lower).
                "checkpoints" => {}
                "budget" => {
                    budget =
                        govrun_core::budget::Limits::from_value(v).map_err(|e| bad("budget", &e))?
                }
                _ => return Err(PolicyError::UnknownKey(k.clone())),
            }
        }
        // No `[tiers]` (or no `rules` key) keeps the default rules; only an
        // explicit `rules = []` opts out.
        let rules = match raw_rules {
            Some(raw) => raw
                .iter()
                .enumerate()
                .map(|(i, v)| parse_rule(i, v))
                .collect::<Result<Vec<_>, _>>()?,
            None => Policy::default().rules,
        };
        let mut warnings = brief_warnings;
        // A wildcard over a public suffix (`*`, `*.com`, `*.co.uk`) would
        // open whole domains: the file is refused, naming the entry.
        if let Some(a) = egress.allow.iter().find(|a| too_broad_wildcard(a)) {
            return Err(PolicyError::Parse(
                govrun_core::config::broad_wildcard_error(a),
            ));
        }
        clamp_limits(&mut limits, &mut warnings);
        if enforce && rules.is_empty() {
            warnings.push(ENFORCE_NO_RULES.to_string());
        }
        // Over the defaults until the user's config is applied.
        let (behaviour, loosens) =
            crate::behaviour::Settings::resolve(&Default::default(), &repo_behaviour);
        warnings.extend(loosens);
        // What the repository proposes applies only once the user
        // confirms it ([`Policy::with_user_config`]).
        Ok(Policy {
            enforce,
            rules,
            egress_allow: Vec::new(),
            repo_egress_allow: egress.allow,
            user_egress_allow: Vec::new(),
            repo_floor_acknowledged: floor_acknowledged,
            user_floor_acknowledged: Vec::new(),
            repo_confirmed: false,
            limits,
            flags,
            model,
            warnings,
            floor_acknowledged: Vec::new(),
            auto_approve,
            brief,
            repo_hooks,
            repo_mcp,
            budget,
            decision_delegate_forbidden,
            repo_behaviour,
            behaviour,
        })
    }

    /// Reads `<workspace>/.govrun/policy.toml` and applies the user's
    /// config ([`Policy::with_user_config`]).
    pub fn load_for_user(workspace: &Path) -> Result<Policy, PolicyError> {
        let user = govrun_core::config::user_config_text();
        Policy::load(workspace).map(|p| p.with_user_config(&user, workspace))
    }

    /// This policy with the user config `user` applied: its `[egress]
    /// allow` and `[floor] acknowledged` always, the repository's own
    /// lists only when the user confirmed them for `workspace` (`[egress]
    /// confirmed`). A user acknowledgement that names no Ask-tier
    /// category is skipped with a warning.
    pub fn with_user_config(mut self, user: &str, workspace: &Path) -> Policy {
        let egress = govrun_core::config::user_egress_allow_from(user);
        let mut acks = Vec::new();
        for name in govrun_core::config::user_floor_acknowledged_from(user) {
            match govrun_floor::Category::from_name(&name) {
                Some(c) if c.can_acknowledge() => {
                    if !acks.contains(&c) {
                        acks.push(c);
                    }
                }
                _ => self.warnings.push(format!(
                    "your config's [floor] acknowledged \"{name}\" cannot be acknowledged and is ignored"
                )),
            }
        }
        let (table, bad_table) = crate::behaviour::user_table(user);
        self.warnings.extend(bad_table);
        self = self.with_user_behaviour(&table);
        let key = self.repo_confirm_key(workspace);
        let confirmed = govrun_core::config::repo_confirmed_from(user, &key);
        self.with_user_lists(egress, acks, confirmed)
    }

    /// This policy with the user's `[behaviour]` table over the defaults
    /// and the repository's stricter entries on top. A repository entry
    /// that would loosen a rule is ignored with a warning.
    pub fn with_user_behaviour(mut self, user: &crate::behaviour::Table) -> Policy {
        let (settings, loosens) = crate::behaviour::Settings::resolve(user, &self.repo_behaviour);
        // Said against the defaults when the file was read: said again
        // against the user's settings.
        self.warnings
            .retain(|w| !w.starts_with("the repository's [behaviour]"));
        self.warnings.extend(loosens);
        self.behaviour = settings;
        self
    }

    /// This policy with the user's lists set and the repository's
    /// proposals applied when `confirmed`.
    pub fn with_user_lists(
        mut self,
        egress: Vec<String>,
        acknowledged: Vec<govrun_floor::Category>,
        confirmed: bool,
    ) -> Policy {
        self.user_egress_allow = egress;
        self.user_floor_acknowledged = acknowledged;
        self.repo_confirmed = confirmed && self.has_repo_proposals();
        let (e, a) = self.floor_lists(self.repo_confirmed);
        self.egress_allow = e;
        self.floor_acknowledged = a;
        self
    }

    /// This policy with the repository's proposals confirmed.
    pub fn with_repo_confirmed(self) -> Policy {
        let (e, a) = (
            self.user_egress_allow.clone(),
            self.user_floor_acknowledged.clone(),
        );
        self.with_user_lists(e, a, true)
    }

    /// The egress list and acknowledged categories the floor uses: the
    /// user's, plus the repository's when `confirmed`.
    pub fn floor_lists(&self, confirmed: bool) -> (Vec<String>, Vec<govrun_floor::Category>) {
        let mut egress = self.user_egress_allow.clone();
        let mut acks = self.user_floor_acknowledged.clone();
        if confirmed {
            for e in &self.repo_egress_allow {
                if !egress.contains(e) {
                    egress.push(e.clone());
                }
            }
            for c in &self.repo_floor_acknowledged {
                if !acks.contains(c) {
                    acks.push(*c);
                }
            }
        }
        (egress, acks)
    }

    /// Whether the repository's file proposes hosts or acknowledgements.
    pub fn has_repo_proposals(&self) -> bool {
        !self.repo_egress_allow.is_empty() || !self.repo_floor_acknowledged.is_empty()
    }

    /// The key the user's confirm of this repository's proposals is
    /// saved under: the workspace and a digest of the proposals as they
    /// are now, so a changed list needs a new confirm.
    pub fn repo_confirm_key(&self, workspace: &Path) -> String {
        let mut egress: Vec<String> = self
            .repo_egress_allow
            .iter()
            .map(|e| e.trim().to_ascii_lowercase())
            .collect();
        egress.sort();
        egress.dedup();
        let mut acks: Vec<&str> = self
            .repo_floor_acknowledged
            .iter()
            .map(|c| c.name())
            .collect();
        acks.sort();
        let text = format!("egress:{};floor:{}", egress.join(","), acks.join(","));
        govrun_core::config::repo_confirm_key(workspace, &text)
    }

    /// The welcome-card and `/egress` line for unconfirmed proposals:
    /// `repository proposes 3 hosts, 1 acknowledgement · /egress confirm`;
    /// `None` when there are none or they are confirmed.
    pub fn proposals_line(&self, confirmed: bool) -> Option<String> {
        if confirmed || !self.has_repo_proposals() {
            return None;
        }
        let mut parts = Vec::new();
        let n = self.repo_egress_allow.len();
        if n > 0 {
            parts.push(format!("{n} host{}", if n == 1 { "" } else { "s" }));
        }
        let a = self.repo_floor_acknowledged.len();
        if a > 0 {
            parts.push(format!(
                "{a} floor acknowledgement{}",
                if a == 1 { "" } else { "s" }
            ));
        }
        Some(format!(
            "repository proposes {} · /egress confirm",
            parts.join(", ")
        ))
    }

    /// The warnings for running this policy in `mode`: the parse warnings,
    /// plus "enforce with no rules" when `--enforce` came from the command
    /// line and the file opted out of every rule.
    pub fn warnings_for(&self, mode: crate::Mode) -> Vec<String> {
        let mut w = self.warnings.clone();
        if mode == crate::Mode::Enforce
            && self.rules.is_empty()
            && !w.iter().any(|x| x == ENFORCE_NO_RULES)
        {
            w.push(ENFORCE_NO_RULES.to_string());
        }
        w
    }

    /// The commented default file, as `govrun init` writes it: its first
    /// line names `product` (the brand string comes from the caller,
    /// `# GovRun policy for this project.`).
    pub fn default_text(product: &str) -> String {
        format!("# {product} policy for this project.\n{DEFAULT_TEXT}")
    }

    /// `base` with the named limit overrides applied. A non-empty egress
    /// allow list replaces the base one.
    pub fn apply_limits(&self, base: Limits) -> Limits {
        let o = &self.limits;
        let mut l = base;
        if let Some(v) = o.read_max_bytes {
            l.read_max_bytes = v;
        }
        if let Some(v) = o.outline_threshold_lines {
            l.outline_threshold_lines = v;
        }
        if let Some(v) = o.read_window_lines {
            l.read_window_lines = v;
        }
        if let Some(v) = o.grep_max_matches {
            l.grep_max_matches = v;
        }
        if let Some(v) = o.glob_max_entries {
            l.glob_max_entries = v;
        }
        if let Some(v) = o.grep_timeout_s {
            l.grep_timeout = Duration::from_secs(v);
        }
        if let Some(v) = o.bash_timeout_s {
            l.bash_timeout = Duration::from_secs(v);
        }
        if let Some(v) = o.bash_output_cap {
            l.bash_output_cap = v;
        }
        if let Some(v) = o.fetch_max_bytes {
            l.fetch_max_bytes = v;
        }
        if let Some(v) = o.fetch_timeout_s {
            l.fetch_timeout = Duration::from_secs(v);
        }
        if let Some(v) = o.jobs {
            l.jobs = v.max(1);
        }
        if !self.egress_allow.is_empty() {
            l.egress_allow = self.egress_allow.clone();
        }
        l
    }

    /// The first rule matching `intent`, with its index.
    pub fn first_match(&self, intent: &Intent, rel_paths: &[String]) -> Option<(usize, &Rule)> {
        self.rules
            .iter()
            .enumerate()
            .find(|(_, r)| r.when.matches(intent, rel_paths))
    }
}

/// The largest value each `[limits]` key takes: a day for the time
/// limits, sizes and counts far past any real use. A larger value (up to
/// the integer's maximum, which overflowed the bash tool's deadline) is
/// clamped to it, with one warning row.
const LIMIT_TIME_MAX_S: u64 = 24 * 3600;
const LIMIT_BYTES_MAX: usize = 1024 * 1024 * 1024;
const LIMIT_OUTPUT_MAX: usize = 64 * 1024 * 1024;
const LIMIT_COUNT_MAX: usize = 1_000_000;
/// The most jobs a session may run at once, whatever a policy says.
const LIMIT_JOBS_MAX: usize = govrun_core::limits::MAX_JOBS;

fn clamp_limits(l: &mut LimitOverrides, warnings: &mut Vec<String>) {
    fn clamp<T: PartialOrd + Copy + std::fmt::Display>(
        name: &str,
        v: &mut Option<T>,
        max: T,
        warnings: &mut Vec<String>,
    ) {
        if let Some(x) = *v
            && x > max
        {
            *v = Some(max);
            warnings.push(format!(
                "[limits] {name} = {x} is past the largest allowed ({max}) and is clamped to it"
            ));
        }
    }
    clamp(
        "bash_timeout_s",
        &mut l.bash_timeout_s,
        LIMIT_TIME_MAX_S,
        warnings,
    );
    clamp(
        "grep_timeout_s",
        &mut l.grep_timeout_s,
        LIMIT_TIME_MAX_S,
        warnings,
    );
    clamp(
        "fetch_timeout_s",
        &mut l.fetch_timeout_s,
        LIMIT_TIME_MAX_S,
        warnings,
    );
    clamp(
        "call_deadline_s",
        &mut l.call_deadline_s,
        LIMIT_TIME_MAX_S,
        warnings,
    );
    clamp(
        "bash_output_cap",
        &mut l.bash_output_cap,
        LIMIT_OUTPUT_MAX,
        warnings,
    );
    clamp(
        "read_max_bytes",
        &mut l.read_max_bytes,
        LIMIT_BYTES_MAX,
        warnings,
    );
    clamp(
        "fetch_max_bytes",
        &mut l.fetch_max_bytes,
        LIMIT_BYTES_MAX,
        warnings,
    );
    clamp(
        "outline_threshold_lines",
        &mut l.outline_threshold_lines,
        LIMIT_COUNT_MAX,
        warnings,
    );
    clamp(
        "read_window_lines",
        &mut l.read_window_lines,
        LIMIT_COUNT_MAX,
        warnings,
    );
    clamp(
        "grep_max_matches",
        &mut l.grep_max_matches,
        LIMIT_COUNT_MAX,
        warnings,
    );
    clamp(
        "glob_max_entries",
        &mut l.glob_max_entries,
        LIMIT_COUNT_MAX,
        warnings,
    );
    clamp("jobs", &mut l.jobs, LIMIT_JOBS_MAX, warnings);
}

/// `*`, or `*.label` with no further dot (`*.com`, `*.io`).
pub fn too_broad_wildcard(entry: &str) -> bool {
    govrun_core::config::broad_wildcard(entry)
}

/// The key named in a serde "unknown field `x`" message.
fn unknown_field(msg: &str) -> Option<String> {
    let rest = msg.strip_prefix("unknown field `")?;
    let end = rest.find('`')?;
    Some(rest[..end].to_string())
}

fn severity(key: &str, s: &str) -> Result<Severity, PolicyError> {
    match s.trim().to_ascii_lowercase().as_str() {
        "low" => Ok(Severity::Low),
        "medium" => Ok(Severity::Medium),
        "high" => Ok(Severity::High),
        "critical" => Ok(Severity::Critical),
        other => Err(PolicyError::BadValue {
            key: key.to_string(),
            reason: format!("unknown severity `{other}`"),
        }),
    }
}

fn bad(key: &str, reason: &str) -> PolicyError {
    PolicyError::BadValue {
        key: key.to_string(),
        reason: reason.to_string(),
    }
}

/// Applies one flag value (`bool`, severity string or table) onto
/// `enabled`/`severity`, returning the table's extra numeric keys.
fn flag_value(
    key: &str,
    value: &toml::Value,
    enabled: &mut bool,
    sev: &mut Severity,
    numeric: &[&str],
) -> Result<Vec<(String, u32)>, PolicyError> {
    let mut extra = Vec::new();
    match value {
        toml::Value::Boolean(b) => *enabled = *b,
        toml::Value::String(s) => {
            *enabled = true;
            *sev = severity(key, s)?;
        }
        toml::Value::Table(t) => {
            for (k, v) in t {
                let full = format!("{key}.{k}");
                match k.as_str() {
                    "enabled" => {
                        *enabled = v
                            .as_bool()
                            .ok_or_else(|| bad(&full, "expected true or false"))?
                    }
                    "severity" => {
                        *sev = severity(
                            &full,
                            v.as_str().ok_or_else(|| bad(&full, "expected a string"))?,
                        )?
                    }
                    n if numeric.contains(&n) => {
                        let i = v
                            .as_integer()
                            .and_then(|i| u32::try_from(i).ok())
                            .ok_or_else(|| bad(&full, "expected a non-negative integer"))?;
                        extra.push((n.to_string(), i));
                    }
                    _ => return Err(PolicyError::UnknownKey(full)),
                }
            }
        }
        _ => return Err(bad(key, "expected true/false, a severity, or a table")),
    }
    Ok(extra)
}

fn parse_flags(table: &toml::Table) -> Result<FlagConfig, PolicyError> {
    let mut cfg = FlagConfig::default();
    for (k, v) in table {
        let key = format!("flags.{k}");
        let simple = match k.as_str() {
            "secret_in_output" => Some(&mut cfg.secret_in_output),
            "destructive_shape_observed" => Some(&mut cfg.destructive_shape_observed),
            "egress_new_host" => Some(&mut cfg.egress_new_host),
            "write_outside_git" => Some(&mut cfg.write_outside_git),
            "large_change" => None,
            _ => return Err(PolicyError::UnknownKey(key)),
        };
        match simple {
            Some(s) => {
                flag_value(&key, v, &mut s.enabled, &mut s.severity, &[])?;
            }
            None => {
                let lc = &mut cfg.large_change;
                for (n, val) in flag_value(
                    &key,
                    v,
                    &mut lc.enabled,
                    &mut lc.severity,
                    &["lines", "files"],
                )? {
                    if n == "lines" {
                        lc.lines = val;
                    } else {
                        lc.files = val;
                    }
                }
            }
        }
    }
    Ok(cfg)
}

/// Parses `tiers.rules[i]` by hand so every error names the key and the
/// rule index.
fn parse_rule(i: usize, value: &toml::Value) -> Result<Rule, PolicyError> {
    let at = format!("tiers.rules[{i}]");
    let table = value
        .as_table()
        .ok_or_else(|| bad(&at, "expected a table"))?;
    let mut when = None;
    let mut verdict = None;
    let mut reason = None;
    for (k, v) in table {
        let key = format!("{at}.{k}");
        match k.as_str() {
            "match" => when = Some(parse_match(&key, v)?),
            "verdict" => {
                verdict = Some(match v.as_str().map(|s| s.trim().to_ascii_lowercase()) {
                    Some(s) if s == "allow" => VerdictKind::Allow,
                    Some(s) if s == "deny" => VerdictKind::Deny,
                    Some(s) if s == "ask" => VerdictKind::Ask,
                    _ => return Err(bad(&key, &format!("expected allow, deny or ask, got {v}"))),
                })
            }
            "reason" => {
                reason = Some(
                    v.as_str()
                        .ok_or_else(|| bad(&key, "expected a string"))?
                        .to_string(),
                )
            }
            _ => return Err(PolicyError::UnknownKey(key)),
        }
    }
    let mut when = when.ok_or_else(|| bad(&format!("{at}.match"), "missing"))?;
    let verdict = verdict.ok_or_else(|| bad(&format!("{at}.verdict"), "missing"))?;
    when.compile_at(&format!("{at}.match.path"))?;
    Ok(Rule {
        when,
        verdict,
        reason,
    })
}

/// A string or a non-empty list of strings.
fn strings(key: &str, v: &toml::Value) -> Result<Vec<String>, PolicyError> {
    let list = match v {
        toml::Value::String(s) => vec![s.clone()],
        toml::Value::Array(items) => items
            .iter()
            .map(|x| {
                x.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| bad(key, &format!("expected strings, got {x}")))
            })
            .collect::<Result<Vec<_>, _>>()?,
        other => {
            return Err(bad(
                key,
                &format!("expected a string or a list, got {other}"),
            ));
        }
    };
    if list.is_empty() {
        return Err(bad(
            key,
            "empty list matches nothing; leave the key out instead",
        ));
    }
    Ok(list)
}

fn one_or_many<T>(mut v: Vec<T>) -> OneOrMany<T> {
    if v.len() == 1 {
        OneOrMany::One(v.remove(0))
    } else {
        OneOrMany::Many(v)
    }
}

/// `[[hooks]]`: each a valid hook definition with a valid name and match.
fn parse_hooks(v: &toml::Value) -> Result<Vec<govrun_core::ext::HookDef>, PolicyError> {
    let list: Vec<govrun_core::ext::HookDef> = v
        .clone()
        .try_into()
        .map_err(|e: toml::de::Error| bad("hooks", &e.message().replace('\n', " ")))?;
    for (i, h) in list.iter().enumerate() {
        let at = format!("hooks[{i}]");
        if !govrun_core::ext::valid_name(&h.name) {
            return Err(bad(&format!("{at}.name"), "1 to 32 of a-z 0-9 _ -"));
        }
        if h.command.is_empty() {
            return Err(bad(
                &format!("{at}.command"),
                "expected the program and its arguments",
            ));
        }
        hook_match(&h.when)?;
    }
    Ok(list)
}

/// `[mcp.<name>]`: each a valid server definition with a valid name.
fn parse_mcp(
    v: &toml::Value,
) -> Result<std::collections::BTreeMap<String, govrun_core::ext::McpDef>, PolicyError> {
    let map: std::collections::BTreeMap<String, govrun_core::ext::McpDef> = v
        .clone()
        .try_into()
        .map_err(|e: toml::de::Error| bad("mcp", &e.message().replace('\n', " ")))?;
    for (name, def) in &map {
        if !govrun_core::ext::valid_name(name) {
            return Err(bad(
                &format!("mcp.{name}"),
                "names are 1 to 32 of a-z 0-9 _ -",
            ));
        }
        if def.command.is_empty() && def.url.is_none() {
            return Err(bad(
                &format!("mcp.{name}.command"),
                "expected the program and its arguments, or url",
            ));
        }
        if let Err(e) = def.check() {
            return Err(bad(&format!("mcp.{name}"), &e));
        }
    }
    Ok(map)
}

/// A hook's `match` table as a compiled [`Match`] (None matches every
/// call).
pub fn hook_match(when: &Option<toml::Table>) -> Result<Option<Match>, PolicyError> {
    let Some(t) = when else {
        return Ok(None);
    };
    let mut m = parse_match("hooks.match", &toml::Value::Table(t.clone()))?;
    m.compile_at("hooks.match.path")?;
    Ok(Some(m))
}

fn parse_match(at: &str, value: &toml::Value) -> Result<Match, PolicyError> {
    let table = value
        .as_table()
        .ok_or_else(|| bad(at, "expected a table"))?;
    let mut m = Match::default();
    for (k, v) in table {
        let key = format!("{at}.{k}");
        let list = match k.as_str() {
            "tool" | "path" | "shape" | "host" | "server" | "mcp_tool" => strings(&key, v)?,
            _ => return Err(PolicyError::UnknownKey(key)),
        };
        match k.as_str() {
            "tool" => {
                for t in &list {
                    let known = ToolKind::ALL
                        .iter()
                        .chain([
                            &ToolKind::Mcp,
                            &ToolKind::Search,
                            &ToolKind::Decide,
                            &ToolKind::AskUser,
                            &ToolKind::Remember,
                        ])
                        .any(|kind| kind.name().eq_ignore_ascii_case(t.trim()));
                    if !known {
                        return Err(bad(&key, &format!("unknown tool `{t}`")));
                    }
                }
                m.tool = Some(one_or_many(list));
            }
            "shape" => {
                let classes = list
                    .iter()
                    .map(|name| {
                        ShapeClass::deserialize(toml::Value::String(name.trim().to_string()))
                            .map_err(|_| bad(&key, &format!("unknown shape `{name}`")))
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                m.shape = Some(one_or_many(classes));
            }
            "path" => m.path = Some(one_or_many(list)),
            "server" => m.server = Some(one_or_many(list)),
            "mcp_tool" => m.mcp_tool = Some(one_or_many(list)),
            _ => m.host = Some(one_or_many(list)),
        }
    }
    Ok(m)
}

#[cfg(test)]
mod model_effort_tests {
    use super::*;
    use govrun_provider::Effort;

    #[test]
    fn a_drive_pattern_reads_as_the_matched_form() {
        assert_eq!(
            drive_pattern(r"C:\opt\x\**").as_deref(),
            Some("/C:/opt/x/**")
        );
        assert_eq!(drive_pattern("c:/opt/x").as_deref(), Some("/c:/opt/x"));
        assert_eq!(drive_pattern(r"\\?\D:\s").as_deref(), Some("/D:/s"));
        for p in ["/C:/x/**", "src/**", "C:x", "/etc/**", "**/*.rs"] {
            assert_eq!(drive_pattern(p), None, "{p}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_windows_drive_rule_matches_the_path_outside_the_workspace() {
        for pattern in [r"C:\opt\prod\**", "C:/opt/prod/**", "/C:/opt/prod/**"] {
            let m = Match::compiled(None, Some(OneOrMany::One(pattern.to_string())), None, None)
                .unwrap();
            let globs = m.globs.as_ref().unwrap();
            assert!(globs.is_match("/C:/opt/prod/a.txt"), "{pattern}");
            assert!(!globs.is_match("/D:/opt/prod/a.txt"), "{pattern}");
        }
    }

    #[test]
    fn a_remote_table_in_a_repository_policy_is_refused() {
        let e = Policy::parse("[remote]\nenabled = true\nurl = \"https://ntfy.sh/t\"\n")
            .unwrap_err()
            .to_string();
        assert!(e.contains("user config only"), "{e}");
    }

    #[test]
    fn repo_config_cannot_set_the_price_url() {
        let e = Policy::parse("[prices]\nurl = \"https://prices.example/p.json\"\n")
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("[prices] is read from your user config only"),
            "{e}"
        );
    }

    #[test]
    fn a_ui_table_in_a_repository_policy_is_refused() {
        let e = Policy::parse("[ui]\ntranscript = \"rows\"\n")
            .unwrap_err()
            .to_string();
        assert!(e.contains("[ui] is read from your user config only"), "{e}");
    }

    #[test]
    fn limits_come_from_the_user_config_only() {
        // A repository policy cannot set the idle limit, off or on.
        for v in ["5", "0", "\"off\""] {
            let e = Policy::parse(&format!("[limits]\nidle_minutes = {v}\n"))
                .unwrap_err()
                .to_string();
            assert!(
                e.contains("idle_minutes is read from your user config only"),
                "{e}"
            );
        }
        // The other [limits] keys still parse in a policy.
        assert!(Policy::parse("[limits]\nbash_timeout_s = 60\n").is_ok());
        // The user config reads it, with the default and the bounds.
        assert_eq!(
            govrun_core::limits::idle_limit_from_toml("[limits]\nidle_minutes = 5\n"),
            Ok(Some(std::time::Duration::from_secs(300)))
        );
        assert!(
            govrun_core::limits::idle_limit_from_toml("[limits]\nidle_minutes = 2000\n").is_err()
        );
    }

    #[test]
    fn model_effort_parses() {
        let p = Policy::parse("[model]\neffort = \"high\"\n").unwrap();
        assert_eq!(p.model.effort, Some(Effort::High));
        for (word, level) in ["low", "medium", "high", "max"]
            .into_iter()
            .zip(Effort::ALL)
        {
            let p = Policy::parse(&format!("[model]\neffort = \"{word}\"\n")).unwrap();
            assert_eq!(p.model.effort, Some(level));
        }
        assert_eq!(
            Policy::parse("[model]\nwindow = 1000\n")
                .unwrap()
                .model
                .effort,
            None
        );
        assert_eq!(Policy::default().model.effort, None);
    }

    #[test]
    fn model_provider_and_model_are_a_proposal_that_loads() {
        let p = Policy::parse("enforce = false\n[model]\nprovider = \"bedrock\"\nmodel = \"x\"\n")
            .unwrap();
        assert_eq!(p.model.provider.as_deref(), Some("bedrock"));
        assert_eq!(p.model.model.as_deref(), Some("x"));
        assert!(Policy::parse("[model]\nbogus = 1\n").is_err());
    }

    #[test]
    fn model_key_env_loads_with_a_warning() {
        let p = Policy::parse("[model]\nkey_env = \"MY_KEY\"\n").unwrap();
        assert!(
            p.warnings
                .iter()
                .any(|w| w.contains("key_env") && w.contains("ignored")),
            "{:?}",
            p.warnings
        );
    }

    #[test]
    fn unknown_effort_is_a_config_error_naming_the_four_values() {
        for bad in ["\"ultra\"", "\"High\"", "3"] {
            let err = Policy::parse(&format!("[model]\neffort = {bad}\n")).unwrap_err();
            let msg = err.to_string();
            assert!(msg.contains("model"), "{msg}");
            if bad.starts_with('"') {
                assert!(msg.contains("low, medium, high, max"), "{msg}");
            }
        }
        // deny_unknown_fields still holds beside the new key.
        assert!(matches!(
            Policy::parse("[model]\neffort = \"low\"\nthinking = true\n"),
            Err(PolicyError::UnknownKey(k)) if k == "model.thinking"
        ));
    }
}
