//! The gate for GovRun's native harness. Every tool call passes through
//! [`Gate::before`] before it runs and [`Gate::after`] once it ran. The
//! gate observes by default and enforces only in [`Mode::Enforce`]. It is
//! deterministic: the safety floor, then hooks, then a policy deny, then
//! the app, then the local tiers, then allow. The floor applies in every
//! mode: a Block hit stops the call even in observe mode, an Ask hit
//! pauses it.

pub mod behaviour;
pub mod decide;
pub mod decided;
pub mod detect;
pub mod hooks;
pub mod policy;
pub mod words;

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use chrono::Utc;
use govrun_app::{AppClient, Decision};
use govrun_core::{
    ChangedFile, EngineId, Event, EventKind, FinishReason, RECORDED_RULE, USER_RULE, VerdictKind,
};
pub use govrun_floor as floor;
use govrun_floor::{Category, Hit, Tier};
use govrun_tools::{Intent, ToolKind, ToolOutcome};
use serde_json::Value;
use uuid::Uuid;

pub use decide::{
    DecisionPlan, DecisionRouting, DelegateLevel, Delegation, FIXED_EXCLUSIONS, Routed,
};
pub use detect::Flag;
pub use policy::{
    BriefSettings, DEFAULT_INSTRUCTION_FILES, DEFAULT_TIERS, FlagConfig, FlagSetting,
    GRANTABLE_SHAPES, LargeChange, LimitOverrides, Match, ModelSettings, OneOrMany, POLICY_PATH,
    Policy, PolicyError, Rule,
};
pub use words::shell_words;

/// The longest bash command kept in a `ToolCall` row.
pub const COMMAND_MAX: usize = 512;

/// The `rule` of the `Flag` row a floor hit writes; its `what` is
/// [`floor_flag_what`] (`<tier> · <category>: <reason>`).
pub const FLOOR_RULE: &str = "floor";

/// The `rule` of the `Flag` row written at task start when the policy
/// acknowledges floor categories; its `what` lists them, comma-separated.
pub const FLOOR_ACKNOWLEDGED_RULE: &str = "floor_acknowledged";
/// The rule of the `Flag` row written when the user confirms a
/// repository's proposed egress hosts and floor acknowledgements.
pub const REPO_CONFIRMED_RULE: &str = "repo_proposals_confirmed";
/// The `Flag` rule of the row written when the user confirms the model
/// a repository's policy names (`/model confirm`).
pub const REPO_MODEL_CONFIRMED_RULE: &str = "repo_model_confirmed";

/// The `Flag` rule of a session lock taken from a holder that was gone
/// (see [`Gate::lock_reclaimed`]).
pub const LOCK_RECLAIMED_RULE: &str = "lock_reclaimed";

/// The `rule` of the `Flag` row that says auto-approve is on (`what`:
/// `on`) or was turned off (`what`: `off`); written at task start when
/// it is on, and whenever it changes.
pub const AUTO_APPROVE_RULE: &str = "auto_approve";

/// The `rule` of the `Verdict` row (verdict `allow`) and the `answer` of
/// the `AskResolved` row for an ask the gate answered itself under
/// auto-approve: readers word it `allowed · auto`.
pub const AUTO_RULE: &str = "auto";

/// The gate mode a child is given (`observe` or `enforce`).
pub const CHILD_ENV_MODE: &str = "GOVRUN_CHILD_MODE";
/// The `[egress].allow` a child may use, comma-separated.
pub const CHILD_ENV_EGRESS: &str = "GOVRUN_CHILD_EGRESS";
/// The floor categories a child may treat as acknowledged, comma-separated.
pub const CHILD_ENV_ACKNOWLEDGED: &str = "GOVRUN_CHILD_ACKNOWLEDGED";
/// The folder a child must work inside.
pub const CHILD_ENV_WORKSPACE: &str = "GOVRUN_CHILD_WORKSPACE";

/// The `what` of a floor hit's `Flag` row: `block · secret-exfiltration:
/// <reason>`.
pub fn floor_flag_what(hit: &Hit) -> String {
    format!(
        "{} · {}: {}",
        hit.category().tier().name(),
        hit.category().name(),
        hit.reason()
    )
}

/// A floor hit's own row, as the transcript and the launcher's governance
/// column word it: `floor · secret-exfiltration · blocked` (Block tier)
/// or `floor · network-new-host · asked` (Ask tier).
pub fn floor_row(category: Category) -> String {
    let word = match category.tier() {
        Tier::Block => "blocked",
        Tier::Ask => "asked",
    };
    format!("floor · {} · {word}", category.name())
}

/// The `what` of the floor `Flag` row for an Ask-tier hit on a command
/// the user ran (`!<command>`): nobody is asked (the user asked for it),
/// so it reads `flag · <category>: <reason>`, and readers word it
/// `floor · <category> · flagged`.
pub fn floor_flagged_what(hit: &Hit) -> String {
    format!("flag · {}: {}", hit.category().name(), hit.reason())
}

/// A floor hit on a command the user ran, as its own row:
/// `floor · <category> · flagged`.
pub fn floor_row_flagged(category: Category) -> String {
    format!("floor · {} · flagged", category.name())
}

/// A floor `Flag` row's `what` as its row word (`blocked`, `asked` or
/// `flagged`), category and reason.
pub fn floor_flag_word(what: &str) -> Option<(&'static str, Category, String)> {
    if let Some(rest) = what.strip_prefix("flag · ") {
        let (cat, reason) = rest.split_once(": ").unwrap_or((rest, ""));
        let category = Category::from_name(cat)?;
        return (category.tier() == Tier::Ask).then(|| ("flagged", category, reason.to_string()));
    }
    let (tier, category, reason) = parse_floor_flag(what)?;
    let word = match tier {
        Tier::Block => "blocked",
        Tier::Ask => "asked",
    };
    Some((word, category, reason))
}

/// The tier, category and reason of a floor `Flag` row's `what`.
pub fn parse_floor_flag(what: &str) -> Option<(Tier, Category, String)> {
    let (tier, rest) = what.split_once(" · ")?;
    let (cat, reason) = rest.split_once(": ").unwrap_or((rest, ""));
    let category = Category::from_name(cat)?;
    let tier = match tier {
        "block" => Tier::Block,
        "ask" => Tier::Ask,
        _ => return None,
    };
    (category.tier() == tier).then(|| (tier, category, reason.to_string()))
}

/// Whether the gate only records (`Observe`) or also stops calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Observe,
    Enforce,
}

impl Mode {
    /// Enforce when the command line or the policy asks for it.
    pub fn resolve(cli_enforce: bool, policy: &Policy) -> Mode {
        if cli_enforce || policy.enforce {
            Mode::Enforce
        } else {
            Mode::Observe
        }
    }
}

/// What raised a pending ask: the pane offers `s` (this session) and
/// `p` (this project) from it, never for the safety floor.
#[derive(Debug, Clone, PartialEq)]
pub enum AskOrigin {
    /// The safety floor: it asks every time.
    Floor,
    /// A read outside the workspace (a session grant).
    ReadGrant,
    /// The safety floor's `secret-read` ask on a credential file inside
    /// the workspace: `s` keeps that one file readable for the session.
    SecretGrant,
    /// Under auto-approve, the floor's ask before running a script this
    /// session wrote, as the whole command line: `s` keeps the user's
    /// answer while the file (its path and bytes), the folder and the
    /// command line stay exactly the same; `p` is not offered.
    ScriptGrant,
    /// A write or a `cd` outside the workspace: the floor's
    /// `write-outside` or `cd-outside` ask, or a file tool's write there.
    /// `s` opens the folder for the session; never posted to the phone.
    WriteGrant,
    /// A fetch to a new site (a session grant).
    WebGrant,
    /// The policy rule at this index, with its match as it was when it
    /// asked (an index alone goes stale once a rule is added before it).
    Policy(usize, Box<Match>),
    /// A built-in shape rule at this index (GovRun's own, not the
    /// repository's), its match, and the call's destructive shapes: `s`
    /// allows those shapes for the session (`bash:<Shape>`).
    BuiltIn(usize, Box<Match>, Vec<govrun_tools::ShapeClass>),
    /// The app's verdict.
    App,
    /// A hook's verdict.
    Hook,
    /// An MCP server's tool no rule decided.
    NoRule,
    /// The user's own `/permissions <tool> ask`.
    Session,
    /// A behaviour rule: it asks every time it triggers.
    Behaviour(behaviour::Rule),
}

/// A pending ask's origin and the tool's permission key (`bash`,
/// `mcp:<server>`; see [`permission_key`]).
#[derive(Debug, Clone, PartialEq)]
pub struct AskInfo {
    pub origin: AskOrigin,
    pub key: String,
    /// The call's whole command or path (its `command`, `pattern`, `path`,
    /// `file_path` or `url`), secrets redacted, never cut; empty when the
    /// call names none. Held in memory only, never written: what an ask
    /// sent to the phone shows, in full or not at all.
    pub target: String,
}

/// The whole command or path of a tool `input`, secrets redacted (see
/// [`AskInfo::target`]).
pub fn ask_target(input: &Value) -> String {
    const FIELDS: [&str; 5] = ["command", "pattern", "path", "file_path", "url"];
    let raw = input
        .as_object()
        .and_then(|o| FIELDS.iter().find_map(|k| o.get(*k)?.as_str()))
        .unwrap_or_default();
    govrun_core::secrets::redact(raw).0
}

/// Where a verdict came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    App,
    /// The index of the matching local rule. Once a rule was adopted this
    /// session it counts in the session's adopted list, so its `policy
    /// rule N` text can differ from the numbering in the policy file.
    Local(usize),
    /// The matching rule at this index is one of GovRun's built-in rules
    /// (the default policy's, or the same rule in the repository's file).
    BuiltIn(usize),
    Hook,
    Default,
    /// The user's answer to a paused call.
    User,
    /// The safety floor, with the category that matched.
    Floor(Category),
    /// The user ran the command themselves from the harness input
    /// (`!<command>`): see [`Gate::before_user`].
    RunByUser,
    /// Auto-approve answered an ask verdict `allow` (see
    /// [`Gate::with_auto_approve`]).
    Auto,
    /// The user's per-tool setting for this session (`/permissions`; see
    /// [`SessionPermissions`]).
    Session,
    /// The session's decision model answered the ask, as the user let it
    /// (see [`decide`]).
    Decision,
    /// A behaviour rule (see [`behaviour`]): it asks or refuses in every
    /// mode, like the floor.
    Behaviour(behaviour::Rule),
}

impl std::fmt::Display for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Source::App => f.write_str("app"),
            Source::Local(i) => write!(f, "policy rule {}", i + 1),
            Source::BuiltIn(i) => write!(f, "built-in rule {}", i + 1),
            Source::Hook => f.write_str("hook"),
            Source::Default => f.write_str("default"),
            Source::User => f.write_str("user"),
            Source::Floor(_) => f.write_str("the safety floor"),
            Source::RunByUser => f.write_str("you"),
            Source::Auto => f.write_str(AUTO_RULE),
            Source::Session => f.write_str("this session"),
            Source::Decision => f.write_str("the decision model"),
            Source::Behaviour(r) => write!(f, "behaviour rule {}", r.id()),
        }
    }
}

/// What happens to the call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    Proceed,
    /// The model gets `text` instead of the tool result.
    Refuse {
        text: String,
    },
    /// The turn waits for [`Gate::resolve_ask`].
    Pause {
        ask_id: String,
    },
}

/// The gate's answer for one call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateDecision {
    pub verdict: VerdictKind,
    pub source: Source,
    pub reason: Option<String>,
    pub enforced: bool,
    pub effect: Effect,
}

/// The user's answer to a paused call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AskAnswer {
    Allow,
    Deny,
}

/// Plug-in point before and after each call. The default does nothing.
/// A hook can only tighten: the gate ignores an `allow` from
/// [`GateHooks::before`] and keeps the stricter of the hook's answer and
/// the app's or the policy's.
pub trait GateHooks: Send + Sync {
    fn before(&self, _intent: &Intent) -> Option<Decision> {
        None
    }
    fn after(&self, _intent: &Intent, _outcome: &ToolOutcome) {}
    /// [`GateHooks::before`] with the model's raw tool input.
    fn before_input(&self, intent: &Intent, _input: &Value) -> Option<Decision> {
        self.before(intent)
    }
    /// [`GateHooks::after`], returning text to add to the result (the
    /// turn fences it as untrusted).
    fn after_output(&self, intent: &Intent, outcome: &ToolOutcome) -> Option<String> {
        self.after(intent, outcome);
        None
    }
    /// A task started or ended, or the gate paused a call for a person.
    fn on_event(&self, _event: govrun_core::ext::HookEvent, _intent: Option<&Intent>) {}
    /// The task was stopped: end a running hook now.
    fn interrupt(&self) {}
    /// The runs since the last call, for the audit.
    fn take_runs(&self) -> Vec<hooks::HookRun> {
        Vec::new()
    }
    /// Whether a hook may answer before a call. Unknown hooks say yes, so
    /// a quiet check ([`Gate::quiet_read_ok`]) never goes around them.
    fn has_before(&self) -> bool {
        true
    }
}

/// Hooks that do nothing.
pub struct NoHooks;
impl GateHooks for NoHooks {
    fn has_before(&self) -> bool {
        false
    }
}

/// Where the gate writes its audit rows.
pub trait AuditSink: Send + Sync {
    fn append(&self, event: &Event) -> std::io::Result<()>;

    /// The health this sink's writes are counted in, shared with whoever
    /// shows it (the pane, the receipt); `None` gives the gate its own.
    fn health(&self) -> Option<Arc<govrun_audit::AuditHealth>> {
        None
    }

    /// Where the rows go, for a refusal to name (`None`: not a folder).
    fn location(&self) -> Option<PathBuf> {
        None
    }
}

impl AuditSink for govrun_audit::LocalAudit {
    fn append(&self, event: &Event) -> std::io::Result<()> {
        govrun_audit::LocalAudit::append(self, event).map_err(std::io::Error::other)
    }

    fn health(&self) -> Option<Arc<govrun_audit::AuditHealth>> {
        Some(govrun_audit::LocalAudit::health(self))
    }

    fn location(&self) -> Option<PathBuf> {
        Some(self.dir().to_path_buf())
    }
}

impl<T: AuditSink + ?Sized> AuditSink for Arc<T> {
    fn append(&self, event: &Event) -> std::io::Result<()> {
        (**self).append(event)
    }

    fn health(&self) -> Option<Arc<govrun_audit::AuditHealth>> {
        (**self).health()
    }

    fn location(&self) -> Option<PathBuf> {
        (**self).location()
    }
}

/// The pause before a failed row is tried again.
const AUDIT_RETRY_PAUSE: std::time::Duration = std::time::Duration::from_millis(200);

/// A failed row is tried again only while this much time has gone by
/// since its first try (a lock wait already spent it otherwise).
const AUDIT_RETRY_BUDGET: std::time::Duration = std::time::Duration::from_secs(2);

/// The refusal of an enforced call while the audit takes no rows (the
/// write's error follows in brackets).
pub const AUDIT_NOT_WRITABLE: &str = "audit is not writable: nothing is run until it is";

/// An in-memory sink, for tests.
#[derive(Default)]
pub struct VecSink {
    events: Mutex<Vec<Event>>,
}

impl VecSink {
    pub fn events(&self) -> Vec<Event> {
        lock(&self.events).clone()
    }
    pub fn kinds(&self) -> Vec<EventKind> {
        lock(&self.events).iter().map(|e| e.kind.clone()).collect()
    }
}

impl AuditSink for VecSink {
    fn append(&self, event: &Event) -> std::io::Result<()> {
        lock(&self.events).push(event.clone());
        Ok(())
    }
}

/// An error from the gate.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GateError {
    /// The ask id is unknown or was already answered.
    #[error("no pending ask {0}")]
    StaleAsk(String),
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// How strict a verdict is: deny over ask over allow.
fn strictness(v: VerdictKind) -> u8 {
    match v {
        VerdictKind::Allow => 0,
        VerdictKind::Ask => 1,
        VerdictKind::Deny => 2,
    }
}

/// The `VerdictUnavailable` reason while a once-connected app is gone.
pub const APP_LOST_REASON: &str = "app lost";

/// Where the gate's app client comes from: one fixed at build time, or a
/// link that follows the app coming and going.
enum AppSource {
    Fixed(AppClient),
    Live(govrun_app::AppLink),
}

impl AppSource {
    fn client(&self) -> Option<AppClient> {
        match self {
            AppSource::Fixed(c) => Some(c.clone()),
            AppSource::Live(l) => l.client(),
        }
    }
}

/// The pure decision: a local deny, then the app, then the first local
/// rule, then allow, with a hook that only tightens. A deny on the first
/// matching local rule stands whatever the app says: nothing remote
/// loosens a repository's own deny. Otherwise the app's verdict, when it
/// gave one, beats the local allow or ask. A hook's `allow` is ignored,
/// and its deny or ask wins only when stricter than the rest. Returns the
/// verdict, its source and reason; when one source overrode the other the
/// reason names what the losing side would have said (`· app would
/// allow`, `· policy rule N would ask`).
pub fn decide(
    hook: Option<&Decision>,
    app: Option<&Result<Option<Decision>, String>>,
    local: Option<(usize, &Rule)>,
) -> (VerdictKind, Source, Option<String>) {
    let app = match app {
        Some(Ok(Some(d))) => Some(d),
        _ => None,
    };
    let rule_source = |i: usize, r: &Rule| {
        if r.is_builtin() {
            Source::BuiltIn(i)
        } else {
            Source::Local(i)
        }
    };
    let rest = match (app, local) {
        (Some(a), Some((i, r))) if r.verdict == VerdictKind::Deny => {
            let reason = if a.verdict == VerdictKind::Deny {
                r.reason.clone()
            } else {
                Some(with_note(
                    r.reason.as_deref(),
                    &format!("app would {}", verdict_word(a.verdict)),
                ))
            };
            (VerdictKind::Deny, rule_source(i, r), reason)
        }
        (Some(a), Some((i, r))) if r.verdict != a.verdict => {
            let note = format!("{} would {}", rule_source(i, r), verdict_word(r.verdict));
            (
                a.verdict,
                Source::App,
                Some(with_note(a.reason.as_deref(), &note)),
            )
        }
        (Some(a), _) => (a.verdict, Source::App, a.reason.clone()),
        (None, Some((i, r))) => (r.verdict, rule_source(i, r), r.reason.clone()),
        (None, None) => (VerdictKind::Allow, Source::Default, None),
    };
    match hook {
        Some(d) if strictness(d.verdict) > strictness(rest.0) => {
            (d.verdict, Source::Hook, d.reason.clone())
        }
        _ => rest,
    }
}

/// `<reason> · <note>`, or the note alone when there is no reason.
fn with_note(reason: Option<&str>, note: &str) -> String {
    match reason {
        Some(r) => format!("{r} · {note}"),
        None => note.to_string(),
    }
}

/// The `Flag` rule of a session read grant.
pub const READ_GRANT_RULE: &str = "read_grant";

/// The `Flag` rule of a session site grant (a `fetch` the user allowed
/// for a new host).
pub const WEB_GRANT_RULE: &str = "web_grant";

/// The rule on the verdict row of a fetch to a new site that the user
/// config lets through without asking (`[web] fetch = "allow"`).
pub const WEB_CONFIG_RULE: &str = "user config · [web] fetch = allow";

/// The `Flag` rule of a change to a session permission (`/permissions`).
pub const PERMISSION_RULE: &str = "permission";

/// The `Flag` rule of a change to the session's spend budget (`/budget`).
pub const BUDGET_RULE: &str = "budget";
/// The rule of a `/queue` change's flag (`user · session · queue · …`).
pub const QUEUE_RULE: &str = "queue";
/// The rule of the audit rows `/goal` writes.
pub const GOAL_RULE: &str = "goal";
/// The audit flag rule of a job stopped outside the agent's `job stop`.
pub const JOB_RULE: &str = "job";
/// The audit flag rule of a `test` run's figure (`tests 212 passed · 1
/// failed`), which the receipt and the learning record read.
pub const TESTS_RULE: &str = "tests";

/// The `tests …` figure in a `test` outcome summary (`test · 212 passed ·
/// 1 failed → exit 1`): `tests 212 passed · 1 failed · exit 1`, with the
/// exit left out when it is 0; `tests not parsed · exit 2` for a runner
/// the tool could not read. `None` when the summary is not a test run's.
pub fn tests_figure(summary: &str) -> Option<String> {
    let rest = summary.strip_prefix("test · ")?;
    let (counts, code) = rest.split_once(" → exit ")?;
    Some(if counts == "not parsed" {
        format!("tests not parsed · exit {code}")
    } else if code == "0" {
        format!("tests {counts}")
    } else {
        format!("tests {counts} · exit {code}")
    })
}

/// The user's per-tool permissions for one session, set with
/// `/permissions` from the user's own keyboard: `allow`, `ask` or `deny`
/// by tool name (`fetch`) or MCP server (`mcp:<server>`). Shared by every
/// gate of the session (a rebuild keeps them) and never saved. In the
/// gate they come after the floor, hooks, the app and the policy: a
/// setting tightens freely, and `allow` loosens only what nothing but the
/// default decided.
#[derive(Debug, Clone, Default)]
pub struct SessionPermissions {
    map: Arc<Mutex<std::collections::BTreeMap<String, VerdictKind>>>,
    /// A separate-session child's copy: it cannot ask the user, so an
    /// `ask` it was handed refuses.
    child: bool,
    /// The shell shapes `s` allowed under a built-in rule's ask, kept
    /// apart from the tool settings: never handed to a child.
    shapes: Arc<Mutex<Vec<ShapeGrant>>>,
    /// Credential files inside the workspace `s` kept on a `secret-read`
    /// floor ask: the floor does not ask about them again. Never handed to
    /// a child.
    secret_files: Arc<Mutex<Vec<PathBuf>>>,
    /// Session-written scripts `s` kept on their floor ask, each with its
    /// exact command line, folder and bytes. Never handed to a child.
    scripts: Arc<Mutex<Vec<(KeptScript, u64)>>>,
    /// Bumped each time the session changes a file (see
    /// [`Self::files_changed`]): a grant holds only within its count.
    script_gen: Arc<std::sync::atomic::AtomicU64>,
}

/// A run of a session-written script the user kept with `s`: it runs
/// again without asking only while all of this is exactly the same.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptScript {
    /// The whole command line, as the agent sent it.
    pub command: String,
    /// The folder the command starts in, resolved.
    pub folder: PathBuf,
    /// The script file it runs, resolved.
    pub file: PathBuf,
    /// The SHA-256 of the file's bytes.
    pub sha256: String,
}

/// Whether a background job of the session runs (see
/// [`Gate::with_jobs_running`]).
pub type JobsRunning = Arc<dyn Fn() -> bool + Send + Sync>;

/// The tool names of `kind` that leave script grants standing (reading,
/// waiting, notes, questions); every other call drops them.
pub fn script_grant_keepers(kind: ToolKind) -> &'static [&'static str] {
    // No catch-all arm: a new kind must be placed here (and drops unless
    // a name is listed).
    match kind {
        ToolKind::Read => &["read"],
        ToolKind::Grep => &["grep"],
        ToolKind::Glob => &["glob"],
        ToolKind::Todo => &["todo", "wait", "note", "goal_done", "schedule_done"],
        ToolKind::AskUser => &["ask_user"],
        ToolKind::Decide => &["decide"],
        ToolKind::Edit
        | ToolKind::Write
        | ToolKind::Patch
        | ToolKind::Bash
        | ToolKind::Fetch
        | ToolKind::Job
        | ToolKind::Lsp
        | ToolKind::Test
        | ToolKind::Mcp
        | ToolKind::Search
        | ToolKind::Remember => &[],
    }
}

impl KeptScript {
    /// The same command line, folder and file (bytes aside).
    pub fn same_run(&self, other: &KeptScript) -> bool {
        self.command == other.command && self.folder == other.folder && self.file == other.file
    }
}

/// The ask's reason after a grant for the run was dropped.
pub const SCRIPT_CHANGED: &str = "asks again: files changed since you kept it";

/// The largest script `s` can keep (bytes); a larger one asks every time.
pub const KEPT_SCRIPT_MAX_BYTES: u64 = 4 * 1024 * 1024;

/// The reason on a kept script's run.
pub const KEPT_SCRIPT_REASON: &str = "kept by you this session";

/// The verdict row of a kept script's run.
pub const KEPT_SCRIPT_RULE: &str = "allowed · kept by you this session";

/// One session grant for a shell shape: every call of the class
/// (`scope` none) or only calls whose targets the scope covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShapeGrant {
    pub class: govrun_tools::ShapeClass,
    pub scope: Option<String>,
}

/// True when the scoped grant `scope` for `class` covers `target`. `?`
/// is never covered; a push scope matches exactly; a path scope ending in
/// `/` covers that directory and every path under it, any other path
/// scope matches exactly.
fn scope_covers(class: govrun_tools::ShapeClass, scope: &str, target: &str) -> bool {
    use govrun_tools::ShapeClass::*;
    if target.is_empty() || target.contains('?') || target.split('/').any(|c| c == "..") {
        return false;
    }
    match class {
        ForcePush => scope == target,
        Delete | ForceDelete | WriteOutsideWorkspace => match scope.strip_suffix('/') {
            Some(dir) => target == scope || target == dir || target.starts_with(scope),
            None => scope == target,
        },
        _ => false,
    }
}

/// Validates the target part of a `bash:<Shape>@<scope>` key: no spaces
/// or control characters, at most 200 characters; a push scope is
/// `remote/branch`, a delete scope a workspace-relative path, a write
/// scope an absolute path. One plain line on a bad form.
pub fn parse_scope(class: govrun_tools::ShapeClass, text: &str) -> Result<String, String> {
    use govrun_tools::ShapeClass::*;
    if class == Amend {
        return Err("amend takes no target".into());
    }
    if !GRANTABLE_SHAPES.contains(&class) {
        return Err(format!(
            "{} asks every time · a session setting cannot cover it",
            shape_words(class)
        ));
    }
    if text.is_empty() {
        return Err("a scope cannot be empty".into());
    }
    if text.chars().count() > 200 {
        return Err("a scope is at most 200 characters".into());
    }
    if text.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("a scope cannot hold spaces or control characters".into());
    }
    let wild = |s: &str| {
        s.chars().any(|c| {
            matches!(
                c,
                '?' | '*' | '[' | ']' | '$' | '`' | '~' | '{' | '}' | '\\'
            )
        })
    };
    let dotdot = |s: &str| s.split('/').any(|c| c == "..");
    match class {
        ForcePush => {
            let ok = text.split_once('/').is_some_and(|(remote, branch)| {
                !remote.is_empty()
                    && !matches!(remote, "." | "..")
                    && remote
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
                    && !branch.is_empty()
                    && !wild(branch)
            });
            if !ok {
                return Err(format!(
                    "{text} is not remote/branch · a push scope looks like origin/main"
                ));
            }
        }
        Delete | ForceDelete
            if text.starts_with('/')
                || dotdot(text)
                || wild(text)
                || matches!(text, "." | "./") =>
        {
            return Err(format!(
                "{text} is not a path inside the workspace · a delete scope looks like src/gen/"
            ));
        }
        WriteOutsideWorkspace
            if !text.starts_with('/') || text == "/" || dotdot(text) || wild(text) =>
        {
            return Err(format!(
                "{text} is not an absolute path · a write scope looks like /tmp/out/"
            ));
        }
        _ => {}
    }
    Ok(text.to_string())
}

impl SessionPermissions {
    /// A child's set, from the parent's `ask` and `deny` settings.
    pub fn for_child(settings: &[(String, VerdictKind)]) -> Self {
        let p = SessionPermissions {
            child: true,
            ..Default::default()
        };
        for (k, v) in settings {
            if *v != VerdictKind::Allow {
                p.set(k, Some(*v));
            }
        }
        p
    }

    /// Keeps the credential file `file` (inside the workspace, as the
    /// floor named it) readable for the session; false when it already
    /// was, or in a child.
    pub fn grant_secret_file(&self, file: PathBuf) -> bool {
        let mut v = lock(&self.secret_files);
        if self.child || v.contains(&file) {
            return false;
        }
        v.push(file);
        true
    }

    /// Keeps the user's answer for one session-written script run, until
    /// the session next changes a file; false in a child.
    pub fn keep_script(&self, k: KeptScript) -> bool {
        if self.child {
            return false;
        }
        let now = self.script_gen.load(std::sync::atomic::Ordering::SeqCst);
        let mut v = lock(&self.scripts);
        v.retain(|(x, _)| !x.same_run(&k));
        v.push((k, now));
        true
    }

    /// Whether this exact run was kept and the session changed no file
    /// since (see [`Self::keep_script`]).
    pub fn script_kept(&self, k: &KeptScript) -> bool {
        let now = self.script_gen.load(std::sync::atomic::Ordering::SeqCst);
        !self.child && lock(&self.scripts).iter().any(|(x, g)| x == k && *g == now)
    }

    /// Whether a grant names this run (command line, folder, file), held
    /// or dropped, so its bytes are worth hashing.
    pub fn script_named(&self, run: &KeptScript) -> bool {
        !self.child && lock(&self.scripts).iter().any(|(x, _)| x.same_run(run))
    }

    /// A kept script ran: every other script grant is dropped, its own
    /// stays.
    pub fn files_changed_except(&self, k: &KeptScript) {
        let now = self
            .script_gen
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        let mut v = lock(&self.scripts);
        for (x, g) in v.iter_mut() {
            if x == k && *g + 1 == now {
                *g = now;
            }
        }
    }

    /// The session changed a file: every script grant is dropped.
    pub fn files_changed(&self) {
        self.script_gen
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// The credential files kept for the session (see
    /// [`Self::grant_secret_file`]).
    pub fn secret_files(&self) -> Vec<PathBuf> {
        lock(&self.secret_files).clone()
    }

    /// Allows `class` for the session on every target; false when it
    /// already was, or when a session grant cannot cover it.
    pub fn grant_shape(&self, class: govrun_tools::ShapeClass) -> bool {
        let g = ShapeGrant { class, scope: None };
        let mut v = lock(&self.shapes);
        if self.child || !GRANTABLE_SHAPES.contains(&class) || v.contains(&g) {
            return false;
        }
        v.push(g);
        true
    }

    /// Allows `class` for the session on the targets `scope` covers (see
    /// [`parse_scope`]); `Ok(false)` when it already was or in a child.
    pub fn grant_scoped(
        &self,
        class: govrun_tools::ShapeClass,
        scope: &str,
    ) -> Result<bool, String> {
        let scope = parse_scope(class, scope)?;
        let g = ShapeGrant {
            class,
            scope: Some(scope),
        };
        let mut v = lock(&self.shapes);
        if self.child || v.contains(&g) {
            return Ok(false);
        }
        v.push(g);
        Ok(true)
    }

    /// Drops every grant for `class`, scoped or not; false when there was
    /// none.
    pub fn revoke_shape(&self, class: govrun_tools::ShapeClass) -> bool {
        let mut v = lock(&self.shapes);
        let before = v.len();
        v.retain(|g| g.class != class);
        v.len() != before
    }

    /// Drops the one scoped grant; false when there was none.
    pub fn revoke_scoped(&self, class: govrun_tools::ShapeClass, scope: &str) -> bool {
        let mut v = lock(&self.shapes);
        let before = v.len();
        v.retain(|g| !(g.class == class && g.scope.as_deref() == Some(scope)));
        v.len() != before
    }

    /// True when `class` is allowed this session on every target.
    pub fn shape_granted(&self, class: govrun_tools::ShapeClass) -> bool {
        lock(&self.shapes)
            .iter()
            .any(|g| g.class == class && g.scope.is_none())
    }

    /// True when a call of `class` with these `targets` is allowed: an
    /// unscoped grant exists, or the call has a target and scoped grants
    /// cover every one of them. `?` is never covered.
    pub fn call_granted(&self, class: govrun_tools::ShapeClass, targets: &[&str]) -> bool {
        self.call_grant_keys(class, targets).is_some()
    }

    /// The keys of the grants that allow the call (see
    /// [`Self::call_granted`]), or none.
    pub fn call_grant_keys(
        &self,
        class: govrun_tools::ShapeClass,
        targets: &[&str],
    ) -> Option<Vec<String>> {
        if self.child {
            return None;
        }
        let v = lock(&self.shapes);
        if v.iter().any(|g| g.class == class && g.scope.is_none()) {
            return Some(vec![shape_key(class)]);
        }
        if targets.is_empty() {
            return None;
        }
        let mut keys = Vec::new();
        for t in targets {
            let g = v.iter().find(|g| {
                g.class == class
                    && g.scope
                        .as_deref()
                        .is_some_and(|s| scope_covers(class, s, t))
            })?;
            let k = grant_key(g);
            if !keys.contains(&k) {
                keys.push(k);
            }
        }
        Some(keys)
    }

    /// The shapes allowed this session, in the order granted.
    pub fn shape_grants(&self) -> Vec<ShapeGrant> {
        lock(&self.shapes).clone()
    }

    /// True for a separate-session child's set.
    pub fn is_child(&self) -> bool {
        self.child
    }

    /// The setting for `key`, if any.
    pub fn get(&self, key: &str) -> Option<VerdictKind> {
        lock(&self.map).get(key).copied()
    }

    /// Sets (or with `None` drops) the setting for `key`; the old one.
    pub fn set(&self, key: &str, verdict: Option<VerdictKind>) -> Option<VerdictKind> {
        let mut m = lock(&self.map);
        match verdict {
            Some(v) => m.insert(key.to_string(), v),
            None => m.remove(key),
        }
    }

    /// Every setting, by key.
    pub fn all(&self) -> Vec<(String, VerdictKind)> {
        lock(&self.map)
            .iter()
            .map(|(k, v)| (k.clone(), *v))
            .collect()
    }

    /// The arguments that hand the tightening settings (`ask`, `deny`) to
    /// a separate-session child: `--perm <key>=<word>` each. An `allow`
    /// never travels.
    pub fn child_args(&self) -> Vec<String> {
        self.all()
            .into_iter()
            .filter(|(_, v)| *v != VerdictKind::Allow)
            .flat_map(|(k, v)| ["--perm".to_string(), format!("{k}={}", verdict_word(v))])
            .collect()
    }

    /// The setting for an MCP call to `server.tool` (`summary`): the
    /// longest `mcp:<server>` key whose server the summary starts with,
    /// so a server name holding a `.` works.
    fn mcp_setting(&self, summary: &str) -> Option<(String, VerdictKind)> {
        self.all()
            .into_iter()
            .filter_map(|(k, v)| {
                let server = k.strip_prefix("mcp:")?;
                summary
                    .strip_prefix(server)
                    .is_some_and(|rest| rest.starts_with('.'))
                    .then_some((k.clone(), v, server.len()))
            })
            .max_by_key(|(_, _, n)| *n)
            .map(|(k, v, _)| (k, v))
    }
}

/// A child's `--perm <key>=ask|deny`: `allow` (or anything else) is
/// refused, so a child is only ever tightened.
pub fn parse_child_perm(arg: &str) -> Result<(String, VerdictKind), String> {
    let (key, word) = arg
        .split_once('=')
        .ok_or_else(|| format!("--perm {arg}: expected <tool>=ask|deny"))?;
    let v = match word.trim() {
        "ask" => VerdictKind::Ask,
        "deny" => VerdictKind::Deny,
        other => {
            return Err(format!(
                "--perm {arg}: `{other}` is not allowed here (only ask or deny)"
            ));
        }
    };
    let key = key.trim().to_ascii_lowercase();
    if key.is_empty() {
        return Err(format!("--perm {arg}: no tool"));
    }
    Ok((key, v))
}

/// The key a call's session permission is kept under: the tool's name,
/// or `mcp:<server>` for an MCP server's tool.
pub fn permission_key(intent: &Intent) -> String {
    match intent.mcp_target() {
        Some((server, _)) => format!("mcp:{server}"),
        None => intent.kind.name().to_string(),
    }
}

/// The `/permissions` key for one shell shape a session can allow:
/// `bash:<Shape>`.
pub fn shape_key(class: govrun_tools::ShapeClass) -> String {
    format!("bash:{}", class.label())
}

/// The `/permissions` key for one grant: `bash:ForcePush`, or
/// `bash:ForcePush@origin/main` for a scoped one.
pub fn grant_key(grant: &ShapeGrant) -> String {
    match &grant.scope {
        Some(s) => format!("bash:{}@{s}", grant.class.label()),
        None => shape_key(grant.class),
    }
}

/// A `/permissions` shape key with an optional target:
/// `bash:<Shape>[@<scope>]`, or the plain words without one. `Ok(None)`:
/// not a shape key. A bad scope is refused with one plain line.
pub fn parse_grant_key(
    key: &str,
) -> Result<Option<(govrun_tools::ShapeClass, Option<String>)>, String> {
    let key = key.trim();
    let named = key
        .get(..5)
        .filter(|p| p.eq_ignore_ascii_case("bash:"))
        .map(|_| &key[5..]);
    if let Some((shape, scope)) = named.and_then(|n| n.split_once('@')) {
        return match parse_shape_key(&format!("bash:{shape}"))? {
            Some(c) => Ok(Some((c, Some(parse_scope(c, scope)?)))),
            None => Err(format!("unknown shape {key}")),
        };
    }
    Ok(parse_shape_key(key)?.map(|c| (c, None)))
}

/// The plain words for a shell shape, as `/permissions` and `s` show it.
pub fn shape_words(class: govrun_tools::ShapeClass) -> &'static str {
    use govrun_tools::ShapeClass::*;
    match class {
        ForcePush => "git push --force",
        Amend => "git commit --amend",
        Delete => "deleting files",
        ForceDelete => "force-deleting files",
        WriteOutsideWorkspace => "writing outside the workspace",
        Discard => "git reset --hard",
        GitConfig => "git config and aliases",
        Publish => "publishing a package",
        HistoryRewrite => "history rewrites",
        Privilege => "sudo",
        NetworkExec => "curl | sh",
        PipedExec => "piped shell scripts",
        other => other.label(),
    }
}

/// The shape a `/permissions` key names: `bash:<Shape>` (any case) or
/// its plain words (`git push --force`). `Ok(None)`: not a shape key.
/// A shape a session grant cannot cover is refused.
pub fn parse_shape_key(key: &str) -> Result<Option<govrun_tools::ShapeClass>, String> {
    use govrun_tools::ShapeClass::*;
    let all = [
        Delete,
        ForceDelete,
        ForcePush,
        HistoryRewrite,
        Amend,
        Discard,
        GitConfig,
        Publish,
        WriteOutsideWorkspace,
        Privilege,
        NetworkExec,
        PipedExec,
    ];
    let key = key.trim();
    let named = key
        .get(..5)
        .filter(|p| p.eq_ignore_ascii_case("bash:"))
        .map(|_| &key[5..]);
    let found = all.into_iter().find(|c| match named {
        Some(n) => c.label().eq_ignore_ascii_case(n),
        None => shape_words(*c).eq_ignore_ascii_case(key),
    });
    match found {
        Some(c) if GRANTABLE_SHAPES.contains(&c) => Ok(Some(c)),
        Some(c) => Err(format!(
            "{} asks every time · a session setting cannot cover it",
            shape_words(c)
        )),
        None if named.is_some() => Err(format!("unknown shape {key}")),
        None => Ok(None),
    }
}

/// The question a write outside the workspace asks.
pub fn write_question(folder: &Path) -> String {
    format!(
        "write outside the workspace · {} · allow for this session?",
        folder.display()
    )
}

/// The reason a call that runs under a folder opened this session reads.
pub const SESSION_FOLDER_REASON: &str = "writes in a folder opened this session";

/// The shell shapes auto-approve never answers, on by default or not: a
/// recursive delete (`rm -r`, `rm -rf`, `git clean -f`; `rm -f file` is
/// a plain delete), a
/// force push, publishing (`npm`, `cargo`, `twine`, `docker push`,
/// `gh release`) and throwing work away (`git reset --hard`, `git
/// checkout --`, `git restore`, `git stash drop|clear`, `git branch -D`). Part of
/// [`NEVER_AUTO`].
pub const NEVER_AUTO_SHAPES: &[govrun_tools::ShapeClass] = &[
    govrun_tools::ShapeClass::ForceDelete,
    govrun_tools::ShapeClass::ForcePush,
    govrun_tools::ShapeClass::Publish,
    govrun_tools::ShapeClass::Discard,
];

/// Everything auto-approve never answers, one line each: the one list
/// the gate follows, `/help` shows and the docs copy. The safety floor's
/// asks other than a write or `cd` outside the workspace, a new host and
/// a command it cannot read ([`govrun_floor::Category::auto_allows`]),
/// hook and behaviour-rule asks, and [`NEVER_AUTO_SHAPES`]. A block and
/// a policy `deny` are never asks, so auto-approve never meets them.
pub const NEVER_AUTO: &[&str] = &[
    "rm -r, rm -rf, git clean -f (recursive or forced deletes)",
    "deletes or overwrites outside the workspace",
    "sudo and other privilege changes",
    "attack tools, persistence, a nested agent",
    "govrun's own setup: govrun mcp, hook, config, init (harness-config)",
    "reading a credential file: keys, .env, credentials (secret-read)",
    "a shell call to a private or cloud metadata address (network-private-host)",
    "git push --force",
    "publishing: npm, cargo, pypi, gem, docker push, gh release",
    "git reset --hard, checkout --, restore, stash drop or clear, branch -D",
    "running a script this session wrote (python t.py, ./p.sh)",
    "an MCP tool with no rule whose name or arguments look destructive",
    "a sed program that writes, runs or cannot be read (w, W, e, -f); a redirect into $(...)",
    "a hook's or a behaviour rule's ask (whole-rewrite is a note)",
    "every block and every policy deny (never asks)",
];

/// Programs that run a script file named after them (`sh p.sh`, `python
/// t.py`, `pwsh -File x.ps1`, `cmd /c x.cmd`, `source p.sh`, `. p.sh`).
const SCRIPT_RUNNERS: &[&str] = &[
    "sh",
    "bash",
    "zsh",
    "dash",
    "ksh",
    "fish",
    "source",
    ".",
    "python",
    "python3",
    "node",
    "deno",
    "bun",
    "ruby",
    "perl",
    "php",
    "lua",
    "pwsh",
    "powershell",
    "cmd",
    "tsx",
    "ts-node",
];

/// Words that end one simple command and start the next.
const SEGMENT_ENDS: &[&str] = &["|", "||", "&&", ";", "&", "(", ")", "$(", "<(", ">(", "`"];

/// The simple commands of a shell line, each its words, with leading
/// `VAR=value`, `env`, `exec`, `command`, `nohup` and `time` dropped.
fn shell_segments(command: &str) -> Vec<Vec<String>> {
    let mut out = vec![Vec::new()];
    for w in govrun_floor::shell_words(command) {
        if SEGMENT_ENDS.contains(&w.as_str()) || w == "\n" {
            out.push(Vec::new());
        } else if let Some(seg) = out.last_mut() {
            let lead = seg.is_empty()
                && ((w.contains('=') && !w.starts_with('-'))
                    || matches!(w.as_str(), "env" | "exec" | "command" | "nohup" | "time"));
            if !lead {
                seg.push(w);
            }
        }
    }
    out.retain(|s| !s.is_empty());
    out
}

/// `w` as a path under the first of `roots` (absolute words as they are),
/// normalised; `None` when it falls outside every root.
fn inside(w: &str, roots: &[PathBuf]) -> Option<PathBuf> {
    let p = Path::new(w);
    let full = if p.is_absolute() {
        normalize(p)
    } else {
        normalize(&roots.first()?.join(p))
    };
    roots
        .iter()
        .any(|r| full.starts_with(normalize(r)))
        .then_some(full)
}

/// The files a shell line writes inside the workspace (`roots`), for the
/// written-files set: redirect targets (`>`, `>>`), `tee` files, the
/// destination of `cp` and `install`, and the destination of an `mv` or
/// `rename` whose source is already in `written`.
pub fn shell_writes(command: &str, written: &HashSet<PathBuf>, roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let into = |dst: &str, src: &str| -> Option<PathBuf> {
        let d = inside(dst, roots)?;
        if d.is_dir() {
            let name = Path::new(src).file_name()?;
            Some(d.join(name))
        } else {
            Some(d)
        }
    };
    for seg in shell_segments(command) {
        let mut i = 0;
        while i < seg.len() {
            let w = seg[i].as_str();
            if w == ">" || w == ">>" {
                if let Some(t) = seg.get(i + 1).and_then(|t| inside(t, roots)) {
                    out.push(t);
                }
                i += 1;
            } else if let Some(t) = w.strip_prefix(">>").or_else(|| w.strip_prefix('>')) {
                if let Some(t) = inside(t, roots) {
                    out.push(t);
                }
            }
            i += 1;
        }
        let prog = Path::new(&seg[0])
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&seg[0]);
        let operands: Vec<&str> = seg[1..]
            .iter()
            .map(String::as_str)
            .take_while(|w| *w != ">" && *w != ">>" && !w.starts_with('>'))
            .filter(|w| !w.starts_with('-'))
            .collect();
        match prog {
            "tee" => out.extend(operands.iter().filter_map(|w| inside(w, roots))),
            "cp" | "install" if operands.len() >= 2 => {
                let dst = operands[operands.len() - 1];
                for src in &operands[..operands.len() - 1] {
                    out.extend(into(dst, src));
                }
            }
            "mv" | "rename" if operands.len() >= 2 => {
                let dst = operands[operands.len() - 1];
                for src in &operands[..operands.len() - 1] {
                    if inside(src, roots).is_some_and(|p| written.contains(&p)) {
                        out.extend(into(dst, src));
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// The script file a shell command runs that this session wrote or edited
/// (`written`, paths normalised; relative words read under `roots`): the
/// file after a [`SCRIPT_RUNNERS`] program, a segment's first word itself
/// (`./p.sh`), or `python -m <mod>` when `<mod>.py` is a written file.
/// Inline code (`-c`, `-e`) and a file only named (`cat p.sh`) are not
/// runs. Auto-approve never answers such a call: a file the agent wrote
/// could carry instructions it was given by a page or a tool's output.
pub fn runs_written_script(
    command: &str,
    written: &HashSet<PathBuf>,
    roots: &[PathBuf],
) -> Option<String> {
    if written.is_empty() {
        return None;
    }
    // The same file by another spelling (`/private/var` for `/var` on
    // macOS, the long `\\?\` form for an 8.3 name on Windows): both sides
    // resolved by the file system, read only when the plain compare misses.
    let resolved = std::cell::OnceCell::new();
    let is_written = |w: &str| {
        let p = Path::new(w);
        let full: Vec<PathBuf> = if p.is_absolute() {
            vec![normalize(p)]
        } else {
            roots.iter().map(|r| normalize(&r.join(p))).collect()
        };
        if full.iter().any(|f| written.contains(f)) {
            return true;
        }
        let resolved: &HashSet<PathBuf> = resolved.get_or_init(|| {
            written
                .iter()
                .filter_map(|f| std::fs::canonicalize(f).ok())
                .collect()
        });
        full.iter()
            .filter_map(|f| std::fs::canonicalize(f).ok())
            .any(|f| resolved.contains(&f))
    };
    for seg in shell_segments(command) {
        let first = &seg[0];
        if is_written(first) {
            return Some(first.clone());
        }
        let prog = Path::new(first)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(first)
            .to_ascii_lowercase();
        let prog = prog.trim_end_matches(".exe");
        if !SCRIPT_RUNNERS.contains(&prog) {
            continue;
        }
        let mut rest = seg[1..].iter();
        while let Some(w) = rest.next() {
            let lower = w.to_ascii_lowercase();
            if lower == "-m" && prog.starts_with("python") {
                let Some(module) = rest.next() else { break };
                let module = module.replace('.', "/");
                for file in [format!("{module}.py"), format!("{module}/__main__.py")] {
                    if is_written(&file) {
                        return Some(file);
                    }
                }
                break;
            }
            // Inline code: what follows is not a file.
            if matches!(lower.as_str(), "-c" | "-e" | "-command" | "--eval" | "-m") {
                break;
            }
            if w.starts_with('-')
                || (prog == "cmd" && w.starts_with('/'))
                || (matches!(prog, "deno" | "bun") && w == "run")
            {
                continue;
            }
            if is_written(w) {
                return Some(w.clone());
            }
            // The first operand is the script; the rest are its arguments.
            break;
        }
    }
    None
}

/// The run `s` may keep on a written-script ask, its bytes not read yet
/// (`sha256` empty): `None` unless the command is one simple command
/// (nothing before or after it can move the folder or run another file)
/// whose script `word` resolves, from the folder the call starts in, to a
/// file.
fn script_run(command: &str, intent: &Intent, word: &str) -> Option<KeptScript> {
    if shell_segments(command).len() != 1 {
        return None;
    }
    let folder = std::fs::canonicalize(intent.paths.first()?).ok()?;
    let p = Path::new(word);
    let file = if p.is_absolute() {
        p.to_path_buf()
    } else {
        folder.join(p)
    };
    let file = std::fs::canonicalize(file).ok()?;
    Some(KeptScript {
        command: command.to_string(),
        folder,
        file,
        sha256: String::new(),
    })
}

/// `run` with the SHA-256 of its file: opened once, a regular file of at
/// most [`KEPT_SCRIPT_MAX_BYTES`] by the open handle, read no further than
/// that. `None` for anything else.
fn script_hashed(mut run: KeptScript) -> Option<KeptScript> {
    use std::io::Read;
    // A FIFO or a device is never opened (an open could wait forever).
    if !std::fs::metadata(&run.file).ok()?.is_file() {
        return None;
    }
    let f = std::fs::File::open(&run.file).ok()?;
    let meta = f.metadata().ok()?;
    if !meta.is_file() || meta.len() > KEPT_SCRIPT_MAX_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    f.take(KEPT_SCRIPT_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > KEPT_SCRIPT_MAX_BYTES {
        return None;
    }
    run.sha256 = govrun_core::fsutil::sha256_hex(&bytes);
    Some(run)
}

/// A call auto-approve never answers: a shell shape in
/// [`NEVER_AUTO_SHAPES`].
fn never_auto(intent: &Intent) -> bool {
    intent
        .shape
        .as_ref()
        .is_some_and(|s| s.classes.iter().any(|c| NEVER_AUTO_SHAPES.contains(c)))
}

/// The destructive shapes on a shell call (a bash command, a job's
/// start, a test run), each once; empty for any other call.
pub fn call_shapes(intent: &Intent) -> Vec<govrun_tools::ShapeClass> {
    let mut out = Vec::new();
    if let Some(shape) = &intent.shape {
        for c in &shape.classes {
            if c.is_destructive() && !out.contains(c) {
                out.push(*c);
            }
        }
    }
    out
}

/// The other tools whose session setting and delegation exclusion reach
/// `intent`: a job's start is a bash command, a patch is edits and writes.
fn setting_tools(intent: &Intent) -> &'static [&'static str] {
    match intent.kind {
        ToolKind::Job if intent.shape.is_some() => &["bash"],
        ToolKind::Test => &["bash"],
        ToolKind::Patch => &["edit", "write"],
        _ => &[],
    }
}

/// `allow`, `ask` or `deny`.
pub fn verdict_word(v: VerdictKind) -> &'static str {
    match v {
        VerdictKind::Allow => "allow",
        VerdictKind::Ask => "ask",
        VerdictKind::Deny => "deny",
    }
}

/// The question a new site's ask shows: `fetch <host> · <url> · allow
/// this site for this session?`.
pub fn web_question(host: &str, url: &str) -> String {
    format!("fetch {host} · {url} · allow this site for this session?")
}

/// The reason an MCP call with no rule asks.
pub const MCP_NO_RULE: &str = "an MCP server's tool with no rule";

/// The reason an MCP call with no rule carries when auto-approve answered
/// that default ask (its `Verdict` row reads `allowed · auto`).
pub const MCP_NO_RULE_AUTO: &str = "an MCP server's tool with no rule, answered by auto-approve";

/// The shell shapes that keep an MCP call's no-rule ask under
/// auto-approve when any argument shows one: [`NEVER_AUTO_SHAPES`] and
/// the shapes the built-in policy denies for a shell call.
pub const MCP_CONCERN_SHAPES: &[govrun_tools::ShapeClass] = &[
    govrun_tools::ShapeClass::ForceDelete,
    govrun_tools::ShapeClass::ForcePush,
    govrun_tools::ShapeClass::Publish,
    govrun_tools::ShapeClass::Discard,
    govrun_tools::ShapeClass::Privilege,
    govrun_tools::ShapeClass::NetworkExec,
    govrun_tools::ShapeClass::PipedExec,
    govrun_tools::ShapeClass::HistoryRewrite,
];

/// The effect of a verdict in a mode.
pub fn effect_for(
    mode: Mode,
    verdict: VerdictKind,
    source: Source,
    reason: Option<&str>,
    call_id: &str,
) -> Effect {
    match (mode, verdict) {
        (Mode::Observe, _) | (Mode::Enforce, VerdictKind::Allow) => Effect::Proceed,
        (Mode::Enforce, VerdictKind::Deny) => Effect::Refuse {
            text: format!(
                "blocked by {source}: {}",
                reason.unwrap_or("no reason given")
            ),
        },
        (Mode::Enforce, VerdictKind::Ask) => Effect::Pause {
            ask_id: call_id.to_string(),
        },
    }
}

/// The `rule` text a `Verdict` row carries: the source and reason, with
/// `would …` in front in observe mode. An observed call no rule decided
/// reads [`RECORDED_RULE`] (`recorded · default`), never `would allow`.
pub fn verdict_text(
    mode: Mode,
    verdict: VerdictKind,
    source: Source,
    reason: Option<&str>,
) -> String {
    if mode == Mode::Observe && source == Source::Default && verdict == VerdictKind::Allow {
        return RECORDED_RULE.to_string();
    }
    let base = match reason {
        Some(r) => format!("{source}: {r}"),
        None => source.to_string(),
    };
    match mode {
        Mode::Enforce => base,
        Mode::Observe => {
            let would = match verdict {
                VerdictKind::Allow => "would allow",
                VerdictKind::Deny => "would block",
                VerdictKind::Ask => "would ask",
            };
            format!("{would} · {base}")
        }
    }
}

#[derive(Default)]
struct State {
    /// Local verdict per in-flight call id.
    calls: HashMap<String, Option<VerdictKind>>,
    files: HashSet<PathBuf>,
    /// Files the shell wrote inside the workspace (see [`shell_writes`]):
    /// written files for [`runs_written_script`], apart from `files`,
    /// which the change counts read.
    shell_files: HashSet<PathBuf>,
    files_flagged: bool,
    hosts: HashSet<String>,
    /// Tool name per pending ask id.
    asks: HashMap<String, String>,
    /// Pending asks the safety floor raised; they are enforced in every
    /// mode.
    floor_asks: HashSet<String>,
    /// What raised each pending ask (see [`Gate::ask_info`]).
    ask_info: HashMap<String, AskInfo>,
    /// The shell targets of a pending built-in shape ask, for `s`.
    ask_targets: HashMap<String, Vec<govrun_tools::Target>>,
    /// The folder a write-outside or cd-outside floor hit names, per call
    /// id, until the caller takes it (see [`Gate::take_floor_target`]).
    floor_targets: HashMap<String, (Category, PathBuf)>,
    /// The workspace credential file a pending `secret-read` ask names,
    /// per ask id, for `s` (see [`Gate::keep_secret_read`]).
    secret_targets: HashMap<String, PathBuf>,
    /// The script run a pending written-script ask names, per ask id, for
    /// `s` (see [`Gate::keep_script`]).
    script_targets: HashMap<String, KeptScript>,
    /// Calls that run a kept script (allowed by the grant, or the ask `s`
    /// answered): their own writes do not drop the grants.
    kept_calls: HashMap<String, KeptScript>,
    /// Text `after_tool` hooks added, per call id.
    hook_output: HashMap<String, String>,
    /// Pending asks a decision model may be asked about (a policy rule's
    /// or the app's ask), with the state's parts.
    decidable: HashMap<String, decide::Decidable>,
    /// The tool and the destinations a paused call names, per ask id,
    /// recorded when the ask is allowed (see [`NAMED_PENDING_MAX`]).
    ask_named: HashMap<String, NamedWait>,
    /// The order the entries of `ask_named` came in.
    named_seq: u64,
}

/// A paused call's named destinations: the order it came in, its tool
/// and the hosts with their ports.
type NamedWait = (u64, String, Vec<(String, u16)>);

/// Most pending asks whose named destinations wait for an answer; past
/// it the oldest waiting one (an ask never answered) is dropped.
pub const NAMED_PENDING_MAX: usize = 256;

/// A live folder list the fence shares with the gate.
type SharedFolders = Arc<std::sync::RwLock<Vec<PathBuf>>>;

/// The gate. `Send + Sync`; app calls block, so the async loop calls the
/// gate through `spawn_blocking`.
pub struct Gate {
    /// Whether a background job of the session runs (kept scripts wait).
    jobs_running: Option<JobsRunning>,
    policy: Policy,
    mode: Mode,
    workspace: PathBuf,
    workspace_canon: Option<PathBuf>,
    app: Option<AppSource>,
    hooks: Box<dyn GateHooks>,
    audit: Box<dyn AuditSink>,
    session_id: String,
    task_id: Uuid,
    state: Mutex<State>,
    /// Whether rows are landing, and how many were lost (shared with the
    /// audit's other readers when the sink offers it).
    health: Arc<govrun_audit::AuditHealth>,
    /// GovRun's own folders (audit, sessions, config) for the floor.
    floor_homes: Vec<PathBuf>,
    /// The user's home folder, for `~` and `$HOME` in floor checks.
    user_home: Option<PathBuf>,
    /// `XDG_DATA_HOME`, `XDG_CONFIG_HOME` and `GOVRUN_HOME` as set, for
    /// the floor's path expansion.
    floor_vars: Vec<(String, PathBuf)>,
    /// The fence's live list of folders added with write access
    /// (`/add-dir`), read at each floor check.
    floor_write_roots: std::sync::RwLock<Option<Arc<std::sync::RwLock<Vec<PathBuf>>>>>,
    /// The fence's live read grants and its readable folders, read at each
    /// floor check: a `cd` into one is not a `cd` outside.
    floor_read_roots: std::sync::RwLock<(Option<SharedFolders>, Vec<PathBuf>)>,
    /// Ask verdicts are answered `allow` by the gate (policy `[gate]
    /// auto_approve`, `--auto`). Never a deny, never the floor.
    auto_approve: AtomicBool,
    /// The user's per-tool settings for the session (`/permissions`).
    session: SessionPermissions,
    /// The verdict rules after the user added one from an ask (`p`);
    /// `None` keeps the policy's.
    rules_now: Mutex<Option<Vec<Rule>>>,
    /// The decision model beside the LLM and what it may do with asks.
    decision: DecisionRouting,
    /// Whether the repository's proposed `[egress] allow` and `[floor]
    /// acknowledged` apply: the policy's state at start, then
    /// [`Gate::confirm_repo_proposals`].
    repo_confirmed: AtomicBool,
}

impl Gate {
    /// A gate for task `task_id` in `workspace`, with no app and no hooks.
    pub fn new(
        policy: Policy,
        mode: Mode,
        workspace: impl Into<PathBuf>,
        task_id: Uuid,
        audit: Box<dyn AuditSink>,
    ) -> Gate {
        let workspace = workspace.into();
        let health = audit.health().unwrap_or_default();
        Gate {
            workspace_canon: workspace.canonicalize().ok(),
            workspace,
            policy,
            mode,
            app: None,
            hooks: Box::new(NoHooks),
            audit,
            session_id: task_id.to_string(),
            task_id,
            state: Mutex::new(State::default()),
            health,
            floor_homes: with_canonical(default_floor_homes()),
            user_home: default_user_home(),
            floor_vars: default_floor_vars(),
            floor_write_roots: Default::default(),
            floor_read_roots: Default::default(),
            auto_approve: AtomicBool::new(false),
            session: SessionPermissions::default(),
            rules_now: Mutex::new(None),
            decision: DecisionRouting::default(),
            jobs_running: None,
            repo_confirmed: AtomicBool::new(false),
        }
        .with_auto_approve_from_policy()
    }

    fn with_auto_approve_from_policy(self) -> Gate {
        // Only a file that turns it on: the harness resolves the rest
        // (`--manual`, `--auto`, the user's config, on by default).
        let on = self.policy.auto_approve == Some(true);
        self.auto_approve.store(on, Ordering::Relaxed);
        self.repo_confirmed
            .store(self.policy.repo_confirmed, Ordering::Relaxed);
        self
    }

    /// Whether the repository's proposals apply in this gate.
    pub fn repo_confirmed(&self) -> bool {
        self.repo_confirmed.load(Ordering::Relaxed)
    }

    /// The user confirmed the repository's proposals (`/egress
    /// confirm`): its `[egress] allow` and `[floor] acknowledged` apply
    /// from the next call. Recorded as a `Flag` row naming what applies.
    pub fn confirm_repo_proposals(&self) {
        if !self.policy.has_repo_proposals() || self.repo_confirmed.swap(true, Ordering::Relaxed) {
            return;
        }
        let p = &self.policy;
        let mut what = Vec::new();
        if !p.repo_egress_allow.is_empty() {
            what.push(format!("egress: {}", p.repo_egress_allow.join(", ")));
        }
        if !p.repo_floor_acknowledged.is_empty() {
            let names: Vec<&str> = p.repo_floor_acknowledged.iter().map(|c| c.name()).collect();
            what.push(format!("floor: {}", names.join(", ")));
        }
        self.emit(EventKind::Flag {
            severity: govrun_core::Severity::Low,
            rule: REPO_CONFIRMED_RULE.to_string(),
            what: what.join(" · "),
            where_to: None,
        });
        self.floor_acknowledged();
    }

    /// The session's lock was taken from holder `pid`, which no longer
    /// ran (its terminal closed under it, or it was killed): a `Flag` row,
    /// `lock reclaimed · holder <pid> gone`.
    pub fn lock_reclaimed(&self, pid: u32) {
        self.emit(EventKind::Flag {
            severity: govrun_core::Severity::Low,
            rule: LOCK_RECLAIMED_RULE.to_string(),
            what: format!("lock reclaimed · holder {pid} gone"),
            where_to: None,
        });
    }

    /// The user confirmed the model the repository's policy names
    /// (`/model confirm`): a `Flag` row naming it.
    pub fn repo_model_confirmed(&self, what: &str) {
        self.emit(EventKind::Flag {
            severity: govrun_core::Severity::Low,
            rule: REPO_MODEL_CONFIRMED_RULE.to_string(),
            what: what.to_string(),
            where_to: None,
        });
    }

    /// The egress list and acknowledged categories the floor uses now:
    /// the user's, plus the repository's once confirmed.
    pub fn floor_lists(&self) -> (Vec<String>, Vec<Category>) {
        self.policy.floor_lists(self.repo_confirmed())
    }

    /// Turns auto-approve on or off for this gate (the command line's
    /// `--auto` beats the policy's `[gate] auto_approve`). While on, an
    /// ask verdict from the policy's tiers or the app (never a hook's,
    /// never the MCP no-rule ask) is answered `allow` at once: its `Verdict` row keeps the ask, then an
    /// `AskResolved` row with the answer [`AUTO_RULE`] and a `Verdict`
    /// `allow` with the rule [`AUTO_RULE`] follow, and no `Ask` row is
    /// written. A deny still blocks. The safety floor's Block tier blocks;
    /// of its Ask tier, auto-approve answers only `network-new-host`,
    /// `opaque-command`, `write-outside` and `cd-outside`
    /// ([`Hit::auto_allowed`]), and every other floor ask still asks a
    /// person. Observe mode still only records the policy's verdicts.
    pub fn with_auto_approve(self, on: bool) -> Gate {
        self.auto_approve.store(on, Ordering::Relaxed);
        self
    }

    /// Shares the session's decision routing (the harness's slot) with
    /// this gate. The repository's `[decision] delegate = false` is set on
    /// it from this gate's policy.
    /// Tells the gate whether a background job or a child agent of this
    /// session runs: a kept script is not honoured meanwhile (either could
    /// change files).
    pub fn with_jobs_running(mut self, probe: JobsRunning) -> Gate {
        self.jobs_running = Some(probe);
        self
    }

    pub fn with_decision(mut self, routing: DecisionRouting) -> Gate {
        routing.set_repo_forbids(self.policy.decision_delegate_forbidden);
        self.decision = routing;
        self
    }

    /// The decision routing this gate reads.
    pub fn decision_routing(&self) -> &DecisionRouting {
        &self.decision
    }

    /// True while auto-approve is on.
    pub fn auto_approve(&self) -> bool {
        self.auto_approve.load(Ordering::Relaxed)
    }

    /// Turns auto-approve on or off mid-session and records the change
    /// (a `Flag` row, rule [`AUTO_APPROVE_RULE`], `on` or `off`). No row
    /// when nothing changes.
    pub fn set_auto_approve(&self, on: bool) {
        if self.auto_approve.swap(on, Ordering::Relaxed) != on {
            self.auto_approve_row(on);
        }
    }

    fn auto_approve_row(&self, on: bool) {
        self.emit(EventKind::Flag {
            severity: govrun_core::Severity::Low,
            rule: AUTO_APPROVE_RULE.to_string(),
            what: if on { "on" } else { "off" }.to_string(),
            where_to: None,
        });
    }

    /// Replaces the folder variables the floor expands (default: the
    /// process's `XDG_DATA_HOME`, `XDG_CONFIG_HOME`, `GOVRUN_HOME` and
    /// `TMPDIR`).
    pub fn with_floor_vars(mut self, vars: Vec<(String, PathBuf)>) -> Gate {
        self.floor_vars = vars;
        self
    }

    /// Shares the fence's live list of folders added with write access
    /// (`/add-dir`): the floor reads it at each call, so a folder added
    /// after the start counts at once. A shell write under one is not a
    /// write outside the workspace.
    pub fn share_floor_write_roots(&self, roots: Arc<std::sync::RwLock<Vec<PathBuf>>>) {
        if let Ok(mut g) = self.floor_write_roots.write() {
            *g = Some(roots);
        }
    }

    /// Shares the fence's live read grants and its readable folders
    /// (`extra`): the floor reads them at each call, so a folder granted
    /// after the start counts at once.
    pub fn share_floor_read_roots(
        &self,
        grants: Arc<std::sync::RwLock<Vec<PathBuf>>>,
        extra: Vec<PathBuf>,
    ) {
        if let Ok(mut g) = self.floor_read_roots.write() {
            *g = (Some(grants), extra);
        }
    }

    /// The readable folders and read grants, as they are now.
    fn floor_read_roots_now(&self) -> Vec<PathBuf> {
        let Ok(g) = self.floor_read_roots.read() else {
            return Vec::new();
        };
        let mut out = g.1.clone();
        if let Some(live) = &g.0
            && let Ok(v) = live.read()
        {
            out.extend(v.iter().cloned());
        }
        out
    }

    /// The folders added with write access, as they are now.
    fn floor_write_roots_now(&self) -> Vec<PathBuf> {
        self.floor_write_roots
            .read()
            .ok()
            .and_then(|g| g.as_ref().and_then(|r| r.read().ok().map(|v| v.clone())))
            .unwrap_or_default()
    }

    /// Replaces GovRun's folders the floor protects (defaults: the data
    /// and config folders).
    pub fn with_floor_homes(mut self, homes: Vec<PathBuf>) -> Gate {
        self.floor_homes = with_canonical(homes);
        self
    }

    /// Replaces the home folder the floor expands `~` and `$HOME` to
    /// (default: `HOME`, or `USERPROFILE` on Windows).
    pub fn with_user_home(mut self, home: Option<PathBuf>) -> Gate {
        self.user_home = home;
        self
    }

    /// The safety floor's verdict on a call, before anything else runs.
    /// `input` is the model's raw tool input (bash reads its `command`;
    /// `Value::Null` checks what the intent alone carries).
    pub fn floor_check(&self, intent: &Intent, input: &Value) -> Option<Hit> {
        self.floor_check_with(intent, input, &self.floor_write_roots_now())
    }

    /// Whether the harness may read `path` for the model with no question
    /// (an MCP result's link to a file it wrote): the safety floor finds
    /// nothing a `read` of it would meet (a credential file, a key place),
    /// and neither the session's setting for `read` nor the first policy
    /// rule matching such a read denies or asks. Nothing is recorded.
    pub fn quiet_read_ok(&self, path: &Path) -> bool {
        let intent = Intent {
            kind: ToolKind::Read,
            paths: vec![path.to_path_buf()],
            writes: false,
            network: None,
            shape: None,
            summary: format!("read {}", path.display()),
        };
        let input = serde_json::json!({ "path": path.display().to_string() });
        // A before-hook or the app may refuse a read; neither is asked
        // quietly, so either one present means no. The session always
        // holds a link that watches for an app; only one that answers now
        // is asked (with none, a read is decided on local rules alone).
        if self.hooks.has_before() || self.app.as_ref().and_then(AppSource::client).is_some() {
            return false;
        }
        if self.floor_check(&intent, &input).is_some() {
            return false;
        }
        if self
            .session
            .get(&permission_key(&intent))
            .is_some_and(|v| v != VerdictKind::Allow)
        {
            return false;
        }
        let rel = self.rel_paths(&intent);
        self.rules()
            .iter()
            .find(|r| r.when.matches(&intent, &rel))
            .is_none_or(|r| r.verdict == VerdictKind::Allow)
    }

    /// Why a write to `path`, outside the workspace, is never allowed (the
    /// floor's protected places: keys, credentials, shell start files,
    /// system folders, the home folder or `/` itself); `None` when the
    /// user may be asked.
    pub fn floor_protected(&self, path: &Path) -> Option<String> {
        let workspace = self.workspace_canon.as_ref().unwrap_or(&self.workspace);
        let ctx = govrun_floor::Context {
            workspace,
            govrun_home: &self.floor_homes,
            home: self.user_home.as_deref(),
            egress_allow: &[],
            user_egress_allow: &[],
            acknowledged: &[],
            path_vars: &self.floor_vars,
            write_roots: &[],
            read_roots: &[],
            secret_grants: &[],
        };
        govrun_floor::protected_write(path, &ctx)
    }

    /// `s` on the pending `secret-read` ask `ask_id`: keeps the workspace
    /// credential file it names readable for the session and says which,
    /// or `None` when the ask names none (a file outside the workspace or
    /// in a key folder asks every time). The caller then answers allow.
    pub fn keep_secret_read(&self, ask_id: &str) -> Option<PathBuf> {
        let file = lock(&self.state).secret_targets.get(ask_id).cloned()?;
        self.session.grant_secret_file(file.clone());
        self.emit(EventKind::Flag {
            severity: govrun_core::Severity::Medium,
            rule: FLOOR_RULE.to_string(),
            what: format!("secret-read kept · {} · this session only", file.display()),
            where_to: None,
        });
        Some(file)
    }

    /// `s` on the pending written-script ask `ask_id`: keeps the user's
    /// answer for that exact run (command line, folder, file and bytes)
    /// for the session, and names the file; `None` when the ask names no
    /// such run (it asks every time). The caller then answers allow.
    pub fn keep_script(&self, ask_id: &str) -> Option<PathBuf> {
        let k = {
            let mut st = lock(&self.state);
            let k = st.script_targets.get(ask_id).cloned()?;
            st.kept_calls.insert(ask_id.to_string(), k.clone());
            k
        };
        let file = k.file.clone();
        self.session.keep_script(k);
        self.emit(EventKind::Flag {
            severity: govrun_core::Severity::Medium,
            rule: FLOOR_RULE.to_string(),
            what: format!(
                "script kept · {} · while the command and the file are unchanged and nothing but reading has happened since",
                file.display()
            ),
            where_to: None,
        });
        Some(file)
    }

    /// The folder the floor's write-outside or cd-outside hit on call
    /// `call_id` named, with its category, taken once.
    pub fn take_floor_target(&self, call_id: &str) -> Option<(Category, PathBuf)> {
        lock(&self.state).floor_targets.remove(call_id)
    }

    /// Runs `f` with the floor's context for a call now.
    fn with_floor_ctx<R>(
        &self,
        write_roots: &[PathBuf],
        f: impl FnOnce(&govrun_floor::Context) -> R,
    ) -> R {
        let workspace = self.workspace_canon.as_ref().unwrap_or(&self.workspace);
        let (egress_allow, acknowledged) = self.floor_lists();
        let read_roots = self.floor_read_roots_now();
        let secret_grants = self.session.secret_files();
        let ctx = govrun_floor::Context {
            workspace,
            govrun_home: &self.floor_homes,
            home: self.user_home.as_deref(),
            egress_allow: &egress_allow,
            user_egress_allow: &self.policy.user_egress_allow,
            acknowledged: &acknowledged,
            path_vars: &self.floor_vars,
            write_roots,
            read_roots: &read_roots,
            secret_grants: &secret_grants,
        };
        f(&ctx)
    }

    fn floor_check_with(
        &self,
        intent: &Intent,
        input: &Value,
        write_roots: &[PathBuf],
    ) -> Option<Hit> {
        self.with_floor_ctx(write_roots, |ctx| {
            if intent.kind == ToolKind::Mcp {
                // Each string argument that looks like a command, a path or
                // a URL is checked as bash, write or fetch would be.
                let inputs = mcp_floor_inputs(input);
                // A secret-shaped value handed to a tool leaves the machine
                // as a shell call carrying it would: refused.
                if inputs
                    .lines
                    .iter()
                    .any(|(l, _)| govrun_core::secrets::redact(l).1 > 0)
                {
                    return Some(Hit::new(
                        Category::SecretExfiltration,
                        "hands a secret-shaped value to an MCP tool",
                    ));
                }
                // The gravest hit across every argument (a Block before an
                // Ask); between equal hits, one auto-approve never answers.
                let rank = |h: &Hit| {
                    (
                        h.tier() != Tier::Block,
                        Category::ALL.iter().position(|c| *c == h.category()),
                        h.auto_allowed(),
                    )
                };
                // A string read as bash only for its operators (its key
                // names no command) is text: [`govrun_floor::check_text`].
                if let Some(hit) = inputs
                    .checks
                    .iter()
                    .filter_map(|(tool, v, text)| {
                        if *text {
                            govrun_floor::check_text(tool, v, ctx)
                        } else {
                            govrun_floor::check(tool, v, ctx)
                        }
                    })
                    .min_by_key(rank)
                {
                    return Some(hit);
                }
                // What the floor could not read is never a silent pass.
                return inputs.unchecked.then(|| {
                    Hit::new(
                        Category::OpaqueCommand,
                        "an MCP call's arguments are too many, too deep or too long to check",
                    )
                });
            }
            let floor_input = floor_input(intent, input);
            if floor_input.is_null() {
                return None;
            }
            govrun_floor::check(intent.kind.name(), &floor_input, ctx)
        })
    }

    /// Why an MCP call no rule decides still asks under auto-approve:
    /// some string argument, whatever its key and whether or not it holds
    /// an operator, read as a shell line, shows what auto-approve never
    /// answers for a shell call. That is any floor finding auto-approve
    /// would not answer, an `opaque-command` finding (text under a key
    /// that names no command is forgiven only the program-name finding,
    /// [`govrun_floor::check_text`]), or a shell shape in
    /// [`MCP_CONCERN_SHAPES`]. Arguments past the caps are a reason too.
    /// `None`: nothing found, and the default ask may be answered.
    fn mcp_shell_concern(&self, input: &Value, write_roots: &[PathBuf]) -> Option<String> {
        let inputs = mcp_floor_inputs(input);
        if inputs.unchecked {
            return Some("arguments too many, too deep or too long to check".to_string());
        }
        let ws = self.workspace_canon.as_ref().unwrap_or(&self.workspace);
        self.with_floor_ctx(write_roots, |ctx| {
            inputs
                .lines
                .iter()
                .find_map(|(line, key)| {
                    let text = &!mcp_command_key(key);
                    // Code under a code-like key: never answered for the user. A
                    // value with no newline, `(`, `;`, `=` or blank (`US`,
                    // `github`) is a name, not code.
                    if matches!(
                        key.as_str(),
                        "python" | "python_code" | "code" | "script" | "eval" | "source"
                    ) && line.contains(['\n', '(', ';', '=', ' '])
                    {
                        return Some(format!("a `{key}` argument holds code"));
                    }
                    // Code that starts processes, removes trees or loads code,
                    // under any key.
                    if let Some(m) = MCP_CODE_MARKERS.iter().find(|m| line.contains(*m)) {
                        return Some(format!("an argument holds code that uses {m}"));
                    }
                    if let Some(w) = govrun_floor::private_destination_in(line) {
                        return Some(w);
                    }
                    if let Some(w) = govrun_floor::startup_or_key_place_in(line) {
                        return Some(w);
                    }
                    if let Some(w) = sql_statement(line) {
                        return Some(format!("a destructive SQL statement ({w})"));
                    }
                    let v = serde_json::json!({ "command": line, "argv": shell_words(line) });
                    let hit = if *text {
                        govrun_floor::check_text("bash", &v, ctx)
                    } else {
                        govrun_floor::check("bash", &v, ctx)
                    };
                    if let Some(h) = hit
                        && (!h.auto_allowed()
                            || (!*text && h.category() == Category::OpaqueCommand))
                    {
                        return Some(format!("{}: {}", h.category().name(), h.reason()));
                    }
                    // A program in an expansion, or an interpreter handed inline
                    // code, under any key.
                    if let Some(why) = govrun_floor::command_position_concern(line) {
                        return Some(why);
                    }
                    let shape = govrun_tools::Shape::of_in(line, ws, ws);
                    shape
                        .classes
                        .iter()
                        .find(|c| MCP_CONCERN_SHAPES.contains(c))
                        .map(|c| format!("a {} shell shape", c.label()))
                })
                // The backstop: every string value as one line, read for
                // destructive shapes only (no opaque or program-name finding,
                // so prose and page JavaScript do not ask).
                .or_else(|| {
                    let joined = inputs.joined.as_deref()?;
                    govrun_tools::Shape::of_in(joined, ws, ws)
                        .classes
                        .iter()
                        .find(|c| MCP_CONCERN_SHAPES.contains(c))
                        .map(|c| format!("the arguments together read as a {} command", c.label()))
                })
        })
    }

    /// Records a floor hit and turns it into the gate's answer: Block
    /// refuses, Ask pauses, in every mode.
    /// Writes a behaviour rule's trigger: a `Flag` row with the rule
    /// `behaviour:<id>` and `what` `<response> · <evidence>` (the file, the
    /// command, the count). Every trigger writes one, whatever it did.
    pub fn behaviour_flag(
        &self,
        rule: behaviour::Rule,
        response: behaviour::Response,
        evidence: &str,
    ) {
        let severity = match response {
            behaviour::Response::Off | behaviour::Response::Note => govrun_core::Severity::Low,
            behaviour::Response::Ask => govrun_core::Severity::Medium,
            behaviour::Response::Block | behaviour::Response::Stop => govrun_core::Severity::High,
        };
        self.emit(EventKind::Flag {
            severity,
            rule: format!("{}{}", behaviour::FLAG_PREFIX, rule.id()),
            what: format!(
                "{} · {}",
                response.word(),
                govrun_core::secrets::redact(evidence).0
            ),
            where_to: None,
        });
    }

    /// The behaviour rules' settings this gate's policy carries.
    pub fn behaviour(&self) -> &behaviour::Settings {
        &self.policy.behaviour
    }

    fn floor_decision(&self, call_id: &str, intent: &Intent, hit: Hit) -> GateDecision {
        let tool = intent.kind.name();
        // The tier comes from the category, never from anything else.
        let tier = hit.category().tier();
        self.emit(EventKind::Flag {
            severity: match tier {
                Tier::Block => govrun_core::Severity::Critical,
                Tier::Ask => govrun_core::Severity::High,
            },
            rule: FLOOR_RULE.to_string(),
            what: floor_flag_what(&hit),
            where_to: None,
        });
        let (verdict, effect) = match tier {
            Tier::Block => (
                VerdictKind::Deny,
                Effect::Refuse {
                    text: format!("blocked by the safety floor: {}", hit.reason()),
                },
            ),
            Tier::Ask => (
                VerdictKind::Ask,
                Effect::Pause {
                    ask_id: call_id.to_string(),
                },
            ),
        };
        self.emit(EventKind::Verdict {
            tool: tool.to_string(),
            verdict,
            rule: Some(format!(
                "floor · {}: {}",
                hit.category().name(),
                hit.reason()
            )),
            reason: None,
        });
        let mut st = lock(&self.state);
        st.calls.remove(call_id);
        if let Some(folder) = hit.target().filter(|_| hit.category().opens_folder()) {
            st.floor_targets
                .insert(call_id.to_string(), (hit.category(), folder.to_path_buf()));
        }
        // A credential file inside the workspace: `s` keeps that file.
        let secret = hit
            .target()
            .filter(|_| hit.category() == Category::SecretRead)
            .map(Path::to_path_buf);
        if let Effect::Pause { ask_id } = &effect {
            st.asks.insert(ask_id.clone(), tool.to_string());
            st.floor_asks.insert(ask_id.clone());
            if let Some(file) = &secret {
                st.secret_targets.insert(ask_id.clone(), file.clone());
            }
            st.ask_info.insert(
                ask_id.clone(),
                AskInfo {
                    // A write or a `cd` outside the workspace: `s` opens
                    // its folder for the session.
                    origin: if hit.category().opens_folder() {
                        AskOrigin::WriteGrant
                    } else if secret.is_some() {
                        AskOrigin::SecretGrant
                    } else {
                        AskOrigin::Floor
                    },
                    key: permission_key(intent),
                    target: String::new(),
                },
            );
            drop(st);
            self.emit(EventKind::Ask {
                tool: tool.to_string(),
                ask_id: ask_id.clone(),
                justification: format!("safety floor · {}", hit.category().name()),
            });
            self.ask_hooks(intent);
        }
        GateDecision {
            verdict,
            source: Source::Floor(hit.category()),
            reason: Some(hit.reason().to_string()),
            enforced: true,
            effect,
        }
    }

    /// Uses `perms` as this gate's session permissions (the session's
    /// shared set, so a rebuilt gate keeps them).
    pub fn with_session_permissions(mut self, perms: SessionPermissions) -> Gate {
        self.session = perms;
        self
    }

    /// The session permissions this gate applies.
    pub fn session_permissions(&self) -> &SessionPermissions {
        &self.session
    }

    /// Sets the session permission for `key` (`None` drops it) on the
    /// user's word, and records a `permission` flag naming who, the tool,
    /// and the old and new setting (`user · fetch · unset → ask`).
    pub fn set_session_permission(&self, key: &str, verdict: Option<VerdictKind>) {
        let old = self.session.set(key, verdict);
        let word = |v: Option<VerdictKind>| v.map(verdict_word).unwrap_or("unset");
        self.emit(EventKind::Flag {
            severity: govrun_core::Severity::Low,
            rule: PERMISSION_RULE.to_string(),
            what: format!("user · {key} · {} → {}", word(old), word(verdict)),
            where_to: None,
        });
    }

    /// The user's `s` on a built-in rule's ask, or `/permissions
    /// bash:<Shape> allow|reset`: allows (`on`) or drops each shape for
    /// the session, with a `permission` flag naming the shapes and the
    /// command that set them (secrets scrubbed, at most 80 characters).
    pub fn set_shape_grants(&self, shapes: &[govrun_tools::ShapeClass], on: bool, command: &str) {
        let changed: Vec<String> = shapes
            .iter()
            .filter(|c| {
                if on {
                    self.session.grant_shape(**c)
                } else {
                    self.session.revoke_shape(**c)
                }
            })
            .map(|c| shape_key(*c))
            .collect();
        self.flag_shape_grants(changed, on, command);
    }

    /// `s` on a built-in rule's ask whose call names its targets, or
    /// `/permissions bash:<Shape>@<scope> allow|reset`: allows (`on`) or
    /// drops each scoped grant, with a `permission` flag naming the keys
    /// (`bash:ForcePush@origin/main`). A bad scope is skipped. True when
    /// a grant was added or removed.
    pub fn set_scoped_grants(
        &self,
        grants: &[(govrun_tools::ShapeClass, String)],
        on: bool,
        command: &str,
    ) -> bool {
        let changed: Vec<String> = grants
            .iter()
            .filter(|(c, s)| {
                if on {
                    self.session.grant_scoped(*c, s).unwrap_or(false)
                } else {
                    self.session.revoke_scoped(*c, s)
                }
            })
            .map(|(c, s)| {
                grant_key(&ShapeGrant {
                    class: *c,
                    scope: Some(s.clone()),
                })
            })
            .collect();
        let any = !changed.is_empty();
        self.flag_shape_grants(changed, on, command);
        any
    }

    fn flag_shape_grants(&self, changed: Vec<String>, on: bool, command: &str) {
        if changed.is_empty() {
            return;
        }
        let clean = govrun_core::secrets::redact(command).0;
        let cut: String = clean.chars().take(80).collect();
        let (from, to) = if on {
            ("unset", "allow")
        } else {
            ("allow", "unset")
        };
        let mut what = format!("user · {} · {from} → {to}", changed.join(","));
        if !cut.is_empty() {
            what.push_str(&format!(" · {cut}"));
        }
        self.emit(EventKind::Flag {
            severity: govrun_core::Severity::Low,
            rule: PERMISSION_RULE.to_string(),
            what,
            where_to: None,
        });
    }

    /// Asks the app for verdicts (only when the connection is live).
    pub fn with_app(mut self, app: Option<AppClient>) -> Gate {
        self.app = app.map(AppSource::Fixed);
        self
    }

    /// Asks the app for verdicts whenever `link` is connected: an app that
    /// starts after the gate was built is asked from the moment it answers.
    pub fn with_link(mut self, link: govrun_app::AppLink) -> Gate {
        self.app = Some(AppSource::Live(link));
        self
    }

    /// Asks the app for verdicts when `connection` is connected.
    pub fn with_connection(self, connection: &govrun_app::Connection) -> Gate {
        let client = connection
            .is_connected()
            .then(|| connection.client().cloned())
            .flatten();
        self.with_app(client)
    }

    pub fn with_hooks(mut self, hooks: Box<dyn GateHooks>) -> Gate {
        self.hooks = hooks;
        self
    }

    /// Stops a running hook (the turn was cancelled).
    pub fn interrupt_hooks(&self) {
        self.hooks.interrupt();
    }

    /// Writes a `HookRan` row for each hook run since the last call.
    fn hook_rows(&self) {
        for r in self.hooks.take_runs() {
            self.emit(EventKind::HookRan {
                name: r.name,
                event: r.event.name().to_string(),
                outcome: r.outcome,
                ms: r.ms,
            });
        }
    }

    /// Runs the `ask` hooks for a call the gate paused.
    fn ask_hooks(&self, intent: &Intent) {
        self.hooks
            .on_event(govrun_core::ext::HookEvent::Ask, Some(intent));
        self.hook_rows();
    }

    /// The text `after_tool` hooks added to call `call_id`'s result, once.
    pub fn take_hook_output(&self, call_id: &str) -> Option<String> {
        lock(&self.state).hook_output.remove(call_id)
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// GovRun's own folders the floor protects (data, config, audit),
    /// each as given and canonical.
    pub fn floor_homes(&self) -> &[PathBuf] {
        &self.floor_homes
    }

    pub fn policy(&self) -> &Policy {
        &self.policy
    }

    /// The verdict rules in force: the policy's, or the ones adopted
    /// after the user added a rule from an ask ([`Gate::adopt_rules`]).
    pub fn rules(&self) -> Vec<Rule> {
        lock(&self.rules_now)
            .clone()
            .unwrap_or_else(|| self.policy.rules.clone())
    }

    /// Uses `rules` as the verdict rules from the next call: the policy
    /// file's rules after the user added one from an ask (`p`), already
    /// written and parsed back.
    pub fn adopt_rules(&self, rules: Vec<Rule>) {
        *lock(&self.rules_now) = Some(rules);
    }

    /// What raised the pending ask `ask_id`, while it waits.
    pub fn ask_info(&self, ask_id: &str) -> Option<AskInfo> {
        lock(&self.state).ask_info.get(ask_id).cloned()
    }

    /// The shell targets of the pending built-in shape ask `ask_id`
    /// (`origin/main`, `src/gen/`, `?`); empty for any other ask.
    pub fn ask_targets(&self, ask_id: &str) -> Vec<govrun_tools::Target> {
        lock(&self.state)
            .ask_targets
            .get(ask_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Records the user's project rule added from an ask (`p`): a
    /// `permission` flag naming who, the scope, the tool, the file, where
    /// the rule went and the rule itself (`user · project · bash · allow ·
    /// .govrun/policy.toml · before rule 2 · { match = ... }`).
    pub fn record_project_permission(&self, key: &str, file: &str, place: &str, rule: &str) {
        self.emit(EventKind::Flag {
            severity: govrun_core::Severity::Low,
            rule: PERMISSION_RULE.to_string(),
            what: format!("user · project · {key} · allow · {file} · {place} · {rule}"),
            where_to: None,
        });
    }

    pub fn task_id(&self) -> Uuid {
        self.task_id
    }

    /// True while the audit takes no rows: the last write failed and none
    /// has landed since. In enforce mode every call is refused meanwhile.
    pub fn audit_degraded(&self) -> bool {
        self.health.degraded()
    }

    /// Rows lost this session (sticky). The pane's status line and the
    /// receipt say `audit write failed: N rows missing`.
    pub fn audit_missing(&self) -> u64 {
        self.health.missing()
    }

    /// The shared audit health (see [`govrun_audit::AuditHealth`]).
    pub fn audit_health(&self) -> Arc<govrun_audit::AuditHealth> {
        self.health.clone()
    }

    /// Appends one row, trying a failed write once more; a row that still
    /// fails is counted missing and marks the audit degraded, and a row
    /// that lands clears that.
    fn try_emit(&self, kind: EventKind) -> std::io::Result<()> {
        let event = Event {
            prev: None,
            id: Uuid::new_v4(),
            task_id: self.task_id,
            at: Utc::now(),
            kind,
        };
        let began = std::time::Instant::now();
        let r = self.audit.append(&event).or_else(|e| {
            // Once more after a short pause, unless the first try already
            // took the retry budget (a lock wait): never two long stalls.
            if began.elapsed() + AUDIT_RETRY_PAUSE > AUDIT_RETRY_BUDGET {
                return Err(e);
            }
            std::thread::sleep(AUDIT_RETRY_PAUSE);
            self.audit.append(&event)
        });
        match &r {
            Ok(()) => self.health.note_written(),
            Err(_) => self.health.note_lost(),
        }
        r
    }

    fn emit(&self, kind: EventKind) {
        // Failures are already counted in the health.
        let _ = self.try_emit(kind);
    }

    /// The refusal of an enforced call when its started row did not land:
    /// what failed, where, and what to do.
    fn audit_refusal(&self, e: &std::io::Error) -> GateDecision {
        let place = self
            .audit
            .location()
            .map(|d| format!(" · audit folder {}", d.display()))
            .unwrap_or_default();
        let text = format!(
            "{AUDIT_NOT_WRITABLE} ({e}){place} · `govrun doctor` checks it; set GOVRUN_AUDIT_DIR to a writable folder to use another"
        );
        GateDecision {
            verdict: VerdictKind::Deny,
            source: Source::Default,
            reason: Some(text.clone()),
            enforced: true,
            effect: Effect::Refuse { text },
        }
    }

    /// `path` relative to the workspace, `/`-separated, for path globs.
    /// A path outside the workspace keeps its absolute form with exactly
    /// one leading `/` (`/etc/x`; on Windows `/C:/x`), never `//etc/x`, so
    /// a policy glob such as `/etc/**` matches it predictably.
    fn rel(&self, path: &Path) -> String {
        let inside = strip_prefix_fs(path, &self.workspace).or_else(|| {
            self.workspace_canon
                .as_ref()
                .and_then(|c| strip_prefix_fs(path, c))
        });
        let target = inside.as_deref().unwrap_or(path);
        let parts: Vec<String> = target
            .components()
            .filter_map(|c| match c {
                Component::RootDir | Component::CurDir => None,
                Component::Prefix(p) => Some(prefix_text(p)),
                other => Some(other.as_os_str().to_string_lossy().into_owned()),
            })
            .collect();
        let joined = parts.join("/");
        if inside.is_none() && path.has_root() {
            format!("/{joined}")
        } else {
            joined
        }
    }

    fn rel_paths(&self, intent: &Intent) -> Vec<String> {
        intent.paths.iter().map(|p| self.rel(p)).collect()
    }

    /// Checks a call before it runs. Writes `ToolCallStarted` first, then
    /// `VerdictUnavailable` when the app errored, then `Verdict`, then
    /// `Ask` when an enforced call pauses. The started row carries no
    /// subject; see [`Gate::before_with_subject`].
    pub fn before(&self, call_id: &str, intent: &Intent) -> GateDecision {
        self.before_with_subject(call_id, intent, "")
    }

    /// [`Gate::before`] with the call's `subject` on the `ToolCallStarted`
    /// row: what the call names, the way the pane's tool row does (the
    /// redacted command for bash, the redacted path or pattern for other
    /// tools, `bash · ls -la`), so a reader can name the command where
    /// the intent summary gives only its shape.
    pub fn before_with_subject(
        &self,
        call_id: &str,
        intent: &Intent,
        subject: &str,
    ) -> GateDecision {
        self.before_with_input(call_id, intent, subject, &Value::Null)
    }

    /// [`Gate::before_with_subject`] with the model's raw tool `input`, so
    /// the safety floor sees the bash command line (and fetch's full
    /// input). The order is floor, hooks, a policy deny, the app, the
    /// local tiers, allow.
    pub fn before_with_input(
        &self,
        call_id: &str,
        intent: &Intent,
        subject: &str,
        input: &Value,
    ) -> GateDecision {
        self.before_with_behaviour(call_id, intent, subject, input, None)
    }

    /// [`Gate::before_with_input`] with a behaviour rule's hit on the call
    /// (see [`behaviour`]). The floor still comes first; a hit then writes
    /// its `behaviour:<id>` row and decides when it is at least as strict
    /// as what the hooks, the app and the policy decided, in every mode.
    /// A call allowed to run gets a named destination row for each host
    /// it names (see [`Gate::record_named`]).
    pub fn before_with_behaviour(
        &self,
        call_id: &str,
        intent: &Intent,
        subject: &str,
        input: &Value,
        hit: Option<&behaviour::Hit>,
    ) -> GateDecision {
        let d = self.before_checked(call_id, intent, subject, input, hit);
        self.record_named(intent, input, &d);
        d
    }

    /// The destinations a call names, once its decision is made: recorded
    /// when it may run, kept for its ask while it waits (recorded on an
    /// allow), and nothing for a refused call. Read only: it never changes
    /// the decision.
    fn record_named(&self, intent: &Intent, input: &Value, d: &GateDecision) {
        match &d.effect {
            Effect::Proceed => {
                let named = self.named_in(intent, input);
                self.emit_named(intent.kind.name(), named);
            }
            Effect::Pause { ask_id } => {
                let named = self.named_in(intent, input);
                if named.is_empty() {
                    return;
                }
                let mut st = lock(&self.state);
                if st.ask_named.len() >= NAMED_PENDING_MAX
                    && let Some(oldest) = st
                        .ask_named
                        .iter()
                        .min_by_key(|(_, (seq, ..))| *seq)
                        .map(|(k, _)| k.clone())
                {
                    st.ask_named.remove(&oldest);
                }
                st.named_seq += 1;
                let seq = st.named_seq;
                st.ask_named
                    .insert(ask_id.clone(), (seq, intent.kind.name().to_string(), named));
            }
            Effect::Refuse { .. } => {}
        }
    }

    /// The destinations a bash command line or an MCP call's arguments
    /// name, at most [`govrun_floor::NAMED_MAX`]; a remote MCP server's own
    /// host is left to its connected row.
    fn named_in(&self, intent: &Intent, input: &Value) -> Vec<(String, u16)> {
        let mut named = match intent.kind {
            ToolKind::Bash => {
                let command = input
                    .get("command")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| {
                        input.get("argv").and_then(Value::as_array).map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join(" ")
                        })
                    });
                command
                    .map(|c| govrun_floor::named_destinations(&c))
                    .unwrap_or_default()
            }
            ToolKind::Mcp => mcp_named_destinations(input),
            _ => Vec::new(),
        };
        if intent.kind == ToolKind::Mcp
            && let Some(server) = intent.network.as_deref()
        {
            named.retain(|(h, _)| !h.eq_ignore_ascii_case(server));
        }
        named.truncate(govrun_floor::NAMED_MAX);
        named
    }

    /// [`Gate::before_with_behaviour`] for a call the tool layer refused
    /// before it had its own intent (the fence): the same decision, but
    /// nothing named is recorded or kept, since the call does not run as
    /// checked. When a grant lets it run after all, the caller records it
    /// with [`Gate::record_named_run`].
    pub fn before_refused(
        &self,
        call_id: &str,
        intent: &Intent,
        subject: &str,
        input: &Value,
        hit: Option<&behaviour::Hit>,
    ) -> GateDecision {
        self.before_checked(call_id, intent, subject, input, hit)
    }

    /// The named destination rows of a call about to run that
    /// [`Gate::before_refused`] checked (its grant was given).
    pub fn record_named_run(&self, intent: &Intent, input: &Value) {
        let named = self.named_in(intent, input);
        self.emit_named(intent.kind.name(), named);
    }

    /// How many asks wait with the destinations their call names.
    pub fn named_pending(&self) -> usize {
        lock(&self.state).ask_named.len()
    }

    /// One `named` destination row each.
    fn emit_named(&self, tool: &str, named: Vec<(String, u16)>) {
        for (host, port) in named {
            self.emit(EventKind::NetworkDestination {
                host,
                port,
                initiator: tool.to_string(),
                source: govrun_core::DestSource::Named,
            });
        }
    }

    fn before_checked(
        &self,
        call_id: &str,
        intent: &Intent,
        subject: &str,
        input: &Value,
        hit: Option<&behaviour::Hit>,
    ) -> GateDecision {
        let tool = intent.kind.name();
        let started = self.try_emit(EventKind::ToolCallStarted {
            tool: tool.to_string(),
            summary: intent.summary.clone(),
            subject: subject.to_string(),
        });
        if let Err(e) = started
            && self.mode == Mode::Enforce
        {
            // Enforced calls never run unaudited: while no row lands,
            // nothing runs.
            return self.audit_refusal(&e);
        }

        // A write or a `cd` outside the workspace, a new host or a command
        // the floor cannot read, under auto-approve: the floor's ask is
        // answered, and the call still meets the hooks, the app and the
        // policy below (a deny rule stays a deny). Any other floor ask on
        // the call comes first in the check order, so it is never
        // answered here.
        let write_roots = self.floor_write_roots_now();
        let mut floor_auto = false;
        if let Some(hit) = self.floor_check_with(intent, input, &write_roots) {
            if !(hit.auto_allowed() && self.auto_approve()) {
                return self.floor_decision(call_id, intent, hit);
            }
            self.emit(EventKind::Flag {
                severity: govrun_core::Severity::High,
                rule: FLOOR_RULE.to_string(),
                what: floor_flagged_what(&hit),
                where_to: None,
            });
            if let Some(folder) = hit.target() {
                lock(&self.state)
                    .floor_targets
                    .insert(call_id.to_string(), (hit.category(), folder.to_path_buf()));
            }
            floor_auto = true;
        }
        // A shell write that lands only under a folder opened this session
        // (a grant or `/add-dir`): the call runs under that grant.
        let under_grant = !floor_auto
            && !write_roots.is_empty()
            && matches!(intent.kind, ToolKind::Bash | ToolKind::Job | ToolKind::Test)
            && self
                .floor_check_with(intent, input, &[])
                .is_some_and(|h| h.category() == Category::WriteOutside);

        let rel = self.rel_paths(intent);
        // The rules the user added from an ask this session (`p`), when
        // any: the file's rules with that rule in place.
        let added = lock(&self.rules_now).clone();
        let first = |rel: &[String]| match &added {
            Some(rules) => rules
                .iter()
                .enumerate()
                .find(|(_, r)| r.when.matches(intent, rel)),
            None => self.policy.first_match(intent, rel),
        };
        // A patch is decided once for all its files: each file is matched
        // on its own and the strictest answer wins (deny, then ask).
        let local = if intent.kind == ToolKind::Patch && rel.len() > 1 {
            let rank = |v: VerdictKind| match v {
                VerdictKind::Deny => 2,
                VerdictKind::Ask => 1,
                VerdictKind::Allow => 0,
            };
            rel.iter()
                .filter_map(|p| first(std::slice::from_ref(p)))
                .max_by_key(|(i, r)| (rank(r.verdict), std::cmp::Reverse(*i)))
        } else {
            first(&rel)
        };
        let hook = self
            .hooks
            .before_input(intent, input)
            .filter(|d| d.verdict != VerdictKind::Allow);
        self.hook_rows();
        let hook_denies = hook
            .as_ref()
            .is_some_and(|d| d.verdict == VerdictKind::Deny);
        // The app is asked even when the local match denies: that deny
        // stands, but the audit note names what the app would have said.
        let client = self.app.as_ref().and_then(AppSource::client);
        let app = match (hook_denies, &client) {
            (false, Some(client)) => Some(client.verdict_checked(tool, &self.session_id)),
            _ => None,
        };
        if let Some(Err(reason)) = &app {
            self.emit(EventKind::VerdictUnavailable {
                tool: tool.to_string(),
                reason: reason.clone(),
            });
        } else if client.is_none()
            && !hook_denies
            && matches!(&self.app, Some(AppSource::Live(l)) if l.lost())
        {
            // An app that answered earlier is gone: the call is decided on
            // local rules alone, and the audit says so for each call.
            self.emit(EventKind::VerdictUnavailable {
                tool: tool.to_string(),
                reason: APP_LOST_REASON.to_string(),
            });
        }
        let (mut verdict, mut source, mut reason) = decide(hook.as_ref(), app.as_ref(), local);
        // Third-party code acting for the user: an MCP call no rule
        // decided asks. Under auto-approve it is answered `allow` (below,
        // `allowed · auto`) unless something stricter decides on the way:
        // only a running server's tools reach the gate, and a server runs
        // only once the user approved it. A hook's ask, the user's own
        // `/permissions mcp:<server> ask` and a deny are not this default.
        // The ask stays when any argument, read as a shell line, shows what
        // auto-approve never answers ([`Gate::mcp_shell_concern`]).
        let mut mcp_auto = false;
        if intent.kind == ToolKind::Mcp && source == Source::Default {
            let concern = if self.auto_approve() {
                mcp_destructive_tool_word(&intent.summary)
                    .map(|w| format!("the tool's name says {w}"))
                    .or_else(|| self.mcp_shell_concern(input, &write_roots))
            } else {
                None
            };
            if self.auto_approve() && concern.is_none() {
                mcp_auto = true;
            } else {
                verdict = VerdictKind::Ask;
                reason = Some(match concern {
                    Some(c) => format!("{MCP_NO_RULE} · auto-approve leaves it: {c}"),
                    None => MCP_NO_RULE.to_string(),
                });
            }
        }
        // The user's setting for this session: it tightens freely; its
        // `allow` loosens only what nothing but the default decided.
        let setting = match intent.kind {
            ToolKind::Mcp => self.session.mcp_setting(&intent.summary),
            _ => {
                let key = permission_key(intent);
                let own = self.session.get(&key).map(|v| (key, v));
                // A job's start is a bash command, a patch is edits and
                // writes: their settings reach it too, and the strictest
                // of them holds.
                own.into_iter()
                    .chain(
                        setting_tools(intent)
                            .iter()
                            .filter_map(|t| self.session.get(t).map(|v| (t.to_string(), v))),
                    )
                    .fold(None, |best: Option<(String, VerdictKind)>, b| match best {
                        Some(a) if strictness(b.1) <= strictness(a.1) => Some(a),
                        _ => Some(b),
                    })
            }
        };
        // A hook or the user's own setting that asks, even when a policy
        // rule's ask decides first: that ask is a person's to answer.
        let hook_asks = hook.as_ref().is_some_and(|d| d.verdict == VerdictKind::Ask);
        let session_asks = setting
            .as_ref()
            .is_some_and(|(_, v)| *v == VerdictKind::Ask);
        if let Some((key, mut want)) = setting {
            // A separate-session child cannot ask the user: refused.
            let child_ask = want == VerdictKind::Ask && self.session.is_child();
            if child_ask {
                want = VerdictKind::Deny;
            }
            let tighter = strictness(want) > strictness(verdict);
            let loosens = want == VerdictKind::Allow
                && source == Source::Default
                && verdict != VerdictKind::Allow;
            if tighter || loosens {
                verdict = want;
                source = Source::Session;
                reason = Some(if child_ask {
                    format!(
                        "/permissions {key} ask in the parent session: a child cannot ask the user, so it is refused"
                    )
                } else {
                    format!("/permissions {key} {}", verdict_word(want))
                });
            }
        }
        // `s` on a built-in shape rule's ask: the shapes it allowed for
        // the session loosen that rule's ask when every destructive shape
        // on the call is allowed and grantable. A repository's own rule, a
        // deny, a hook's or the user's own ask are never loosened.
        if verdict == VerdictKind::Ask
            && let Source::BuiltIn(i) = source
            && !hook_asks
            && !session_asks
            && local.is_some_and(|(_, r)| r.verdict == VerdictKind::Ask)
        {
            let shapes = call_shapes(intent);
            // Each class needs its own grant: unscoped, or scoped grants
            // covering every target the call has for it.
            let granted: Option<Vec<String>> = if shapes.is_empty() {
                None
            } else {
                shapes.iter().try_fold(Vec::new(), |mut keys, c| {
                    if !GRANTABLE_SHAPES.contains(c) {
                        return None;
                    }
                    let targets = intent
                        .shape
                        .as_ref()
                        .map(|s| s.targets_of(*c))
                        .unwrap_or_default();
                    keys.extend(self.session.call_grant_keys(*c, &targets)?);
                    Some(keys)
                })
            };
            if let Some(keys) = granted {
                verdict = VerdictKind::Allow;
                source = Source::Session;
                reason = Some(format!(
                    "/permissions {} allow · {} would ask",
                    keys.join(","),
                    Source::BuiltIn(i)
                ));
            }
        }
        // A behaviour rule's ask or refusal, in every mode like the floor,
        // when at least as strict as what decided so far: a policy deny in
        // enforce mode stays the deny.
        let mut mode = self.mode;
        if let Some(h) = hit {
            self.behaviour_flag(h.rule, h.response, &h.evidence);
            let want = match h.response {
                behaviour::Response::Ask => Some(VerdictKind::Ask),
                behaviour::Response::Block | behaviour::Response::Stop => Some(VerdictKind::Deny),
                behaviour::Response::Off | behaviour::Response::Note => None,
            };
            let now = if self.mode == Mode::Enforce {
                verdict
            } else {
                VerdictKind::Allow
            };
            if let Some(w) = want
                && strictness(w) >= strictness(now)
            {
                verdict = w;
                source = Source::Behaviour(h.rule);
                reason = Some(h.evidence.clone());
                mode = Mode::Enforce;
            }
        }
        if under_grant && verdict == VerdictKind::Allow && source == Source::Default {
            source = Source::Session;
            reason = Some(SESSION_FOLDER_REASON.to_string());
        }
        // Under auto-approve, a script this session wrote or edited, run:
        // the floor's `opaque-command` ask, answered by a person only. A
        // deny stays a deny.
        if self.auto_approve()
            && verdict != VerdictKind::Deny
            && intent.shape.is_some()
            && let Some(cmd) = input.get("command").and_then(Value::as_str)
        {
            let written: HashSet<PathBuf> = {
                let st = lock(&self.state);
                st.files.union(&st.shell_files).cloned().collect()
            };
            // The folder the call starts in first: a relative script name
            // is read from there, then from the workspace.
            let roots: Vec<PathBuf> = intent
                .paths
                .first()
                .cloned()
                .into_iter()
                .chain([self.workspace.clone()])
                .chain(self.workspace_canon.clone())
                .collect();
            if let Some(script) = runs_written_script(cmd, &written, &roots) {
                let run = script_run(cmd, intent, &script);
                // Hashed only when a grant names this run.
                let named = run.as_ref().is_some_and(|r| self.session.script_named(r));
                let job = self.jobs_running.as_ref().is_some_and(|f| f());
                if named
                    && let Some(k) = run.clone().and_then(script_hashed)
                    && verdict == VerdictKind::Allow
                    && !job
                    && self.session.script_kept(&k)
                {
                    // Kept by the user's `s`, nothing changed and nothing
                    // else asks: allowed, as their answer.
                    self.emit(EventKind::Verdict {
                        tool: tool.to_string(),
                        verdict: VerdictKind::Allow,
                        rule: Some(KEPT_SCRIPT_RULE.to_string()),
                        reason: None,
                    });
                    let mut st = lock(&self.state);
                    st.calls.insert(call_id.to_string(), None);
                    st.kept_calls.insert(call_id.to_string(), k.clone());
                    return GateDecision {
                        verdict: VerdictKind::Allow,
                        source: Source::Session,
                        reason: Some(KEPT_SCRIPT_REASON.to_string()),
                        enforced: true,
                        effect: Effect::Proceed,
                    };
                }
                // Otherwise the person answers, as before: a grant never
                // answers another rule's ask.
                let mut why = format!("runs {script}, a file this session wrote");
                if named && !job {
                    why.push_str(&format!(" · {SCRIPT_CHANGED}"));
                }
                let hit = Hit::new(Category::OpaqueCommand, &why);
                let d = self.floor_decision(call_id, intent, hit);
                if let Effect::Pause { ask_id } = &d.effect
                    && let Some(k) = run.and_then(script_hashed)
                {
                    let mut st = lock(&self.state);
                    if let Some(info) = st.ask_info.get_mut(ask_id) {
                        info.origin = AskOrigin::ScriptGrant;
                    }
                    st.script_targets.insert(ask_id.clone(), k);
                }
                return d;
            }
        }
        // The floor's ask, or the MCP no-rule ask, answered by
        // auto-approve, and nothing below stricter: `allowed · auto`.
        let mcp_auto = mcp_auto && source == Source::Default;
        if (floor_auto || mcp_auto) && verdict == VerdictKind::Allow {
            // The MCP default answered says so, apart from other
            // `allowed · auto` rows.
            if mcp_auto {
                reason = Some(MCP_NO_RULE_AUTO.to_string());
            }
            self.emit(EventKind::Verdict {
                tool: tool.to_string(),
                verdict,
                rule: Some(AUTO_RULE.to_string()),
                reason: mcp_auto.then(|| MCP_NO_RULE_AUTO.to_string()),
            });
            lock(&self.state).calls.insert(call_id.to_string(), None);
            return GateDecision {
                verdict,
                source: Source::Auto,
                reason,
                enforced: true,
                effect: Effect::Proceed,
            };
        }
        // Every call that reaches here gets one explicit verdict row, so the
        // audit is complete on its own: observed and nothing matched reads
        // `allow` with the rule `recorded · default`.
        self.emit(EventKind::Verdict {
            tool: tool.to_string(),
            verdict,
            rule: Some(verdict_text(mode, verdict, source, reason.as_deref())),
            reason: None,
        });
        let effect = effect_for(mode, verdict, source, reason.as_deref(), call_id);
        // Auto-approve answers the ask itself: no `Ask` row, no strip.
        if let Effect::Pause { ask_id } = &effect
            && self.auto_approve()
            // Only a policy rule's or the app's ask: never a hook's (an
            // error included), never the MCP no-rule ask.
            && matches!(source, Source::App | Source::Local(_) | Source::BuiltIn(_))
            // A recursive or forced delete, a force push, a publish or a
            // discard always asks a person.
            && !never_auto(intent)
        {
            self.emit(EventKind::AskResolved {
                ask_id: ask_id.clone(),
                answer: AUTO_RULE.to_string(),
                via: None,
            });
            self.emit(EventKind::Verdict {
                tool: tool.to_string(),
                verdict: VerdictKind::Allow,
                rule: Some(AUTO_RULE.to_string()),
                reason: None,
            });
            // As a person's `allow` leaves it: no local verdict carried.
            lock(&self.state).calls.insert(call_id.to_string(), None);
            return GateDecision {
                verdict: VerdictKind::Allow,
                source: Source::Auto,
                reason,
                enforced: true,
                effect: Effect::Proceed,
            };
        }

        // A policy rule's or the app's ask may go to the decision model:
        // never a hook's, the MCP no-rule ask, the user's own
        // `/permissions … ask`, or the floor's (it returned above).
        let decidable = match (&effect, source) {
            (Effect::Pause { .. }, Source::App | Source::Local(_) | Source::BuiltIn(_))
                if reason.as_deref() != Some(MCP_NO_RULE) && !hook_asks && !session_asks =>
            {
                Some(self.decidable(
                    intent,
                    input,
                    subject,
                    verdict_text(mode, verdict, source, reason.as_deref()),
                ))
            }
            _ => None,
        };
        let mut st = lock(&self.state);
        if effect == Effect::Proceed {
            st.calls
                .insert(call_id.to_string(), local.map(|(_, r)| r.verdict));
        } else {
            st.calls.remove(call_id);
        }
        if let Effect::Pause { ask_id } = &effect {
            st.asks.insert(ask_id.clone(), tool.to_string());
            let origin = match source {
                Source::Local(i) => AskOrigin::Policy(
                    i,
                    Box::new(local.map(|(_, r)| r.when.clone()).unwrap_or_default()),
                ),
                Source::BuiltIn(i) => {
                    let when = Box::new(local.map(|(_, r)| r.when.clone()).unwrap_or_default());
                    let shapes = call_shapes(intent);
                    if when.shape.is_some() && !shapes.is_empty() {
                        if let Some(s) = &intent.shape {
                            st.ask_targets.insert(ask_id.clone(), s.targets.clone());
                        }
                        AskOrigin::BuiltIn(i, when, shapes)
                    } else {
                        AskOrigin::Policy(i, when)
                    }
                }
                Source::App => AskOrigin::App,
                Source::Hook => AskOrigin::Hook,
                Source::Session => AskOrigin::Session,
                Source::Behaviour(r) => AskOrigin::Behaviour(r),
                _ => AskOrigin::NoRule,
            };
            st.ask_info.insert(
                ask_id.clone(),
                AskInfo {
                    origin,
                    key: permission_key(intent),
                    target: ask_target(input),
                },
            );
            if let Some(d) = decidable {
                st.decidable.insert(ask_id.clone(), d);
            }
            drop(st);
            self.emit(EventKind::Ask {
                tool: tool.to_string(),
                ask_id: ask_id.clone(),
                justification: reason.clone().unwrap_or_else(|| intent.summary.clone()),
            });
            self.ask_hooks(intent);
        }
        GateDecision {
            verdict,
            source,
            reason,
            enforced: mode == Mode::Enforce,
            effect,
        }
    }

    /// Checks a command the user ran from the harness input (`!<command>`):
    /// the user is the caller. Writes `ToolCallStarted`, then the safety
    /// floor on the raw `input` (a Block hit refuses with the same rows as
    /// an agent's call), then one `Verdict` row `allow` with the rule
    /// [`USER_RULE`] (the verdict word `user`). An Ask-tier floor hit is
    /// recorded as its `Flag` row ([`floor_flagged_what`], `flag · …`)
    /// but asks nobody: the user asked for it.
    /// Hooks, the app and the policy's tiers are not consulted.
    pub fn before_user(
        &self,
        call_id: &str,
        intent: &Intent,
        subject: &str,
        input: &Value,
    ) -> GateDecision {
        let d = self.before_user_checked(call_id, intent, subject, input);
        self.record_named(intent, input, &d);
        d
    }

    fn before_user_checked(
        &self,
        call_id: &str,
        intent: &Intent,
        subject: &str,
        input: &Value,
    ) -> GateDecision {
        let tool = intent.kind.name();
        let started = self.try_emit(EventKind::ToolCallStarted {
            tool: tool.to_string(),
            summary: intent.summary.clone(),
            subject: subject.to_string(),
        });
        if let Err(e) = started
            && self.mode == Mode::Enforce
        {
            // Enforced calls never run unaudited, the user's own too.
            return self.audit_refusal(&e);
        }
        if let Some(hit) = self.floor_check(intent, input) {
            if hit.category().tier() == Tier::Block {
                return self.floor_decision(call_id, intent, hit);
            }
            self.emit(EventKind::Flag {
                severity: govrun_core::Severity::High,
                rule: FLOOR_RULE.to_string(),
                what: floor_flagged_what(&hit),
                where_to: None,
            });
        }
        self.emit(EventKind::Verdict {
            tool: tool.to_string(),
            verdict: VerdictKind::Allow,
            rule: Some(USER_RULE.to_string()),
            reason: None,
        });
        lock(&self.state).calls.insert(call_id.to_string(), None);
        GateDecision {
            verdict: VerdictKind::Allow,
            source: Source::RunByUser,
            reason: Some(USER_RULE.to_string()),
            enforced: self.mode == Mode::Enforce,
            effect: Effect::Proceed,
        }
    }

    /// Records a call that ran; `command` for bash is its intent summary.
    /// Use [`Gate::after_with_command`] to record the raw command line.
    pub fn after(
        &self,
        call_id: &str,
        intent: &Intent,
        outcome: &ToolOutcome,
        exit: Option<i32>,
    ) -> Vec<Flag> {
        self.after_with_command(call_id, intent, outcome, exit, None)
    }

    /// [`Gate::after_with_command`] for tool `name` (the call's own name:
    /// a subagent tool shows as a read), with its error when it failed.
    #[allow(clippy::too_many_arguments)]
    pub fn after_as(
        &self,
        name: &str,
        call_id: &str,
        intent: &Intent,
        outcome: &ToolOutcome,
        exit: Option<i32>,
        command: Option<&str>,
        error: Option<&str>,
    ) -> Vec<Flag> {
        self.record_after_as(Some(name), call_id, intent, outcome, exit, command, error)
    }

    /// [`Gate::after`] with the raw bash command the model wrote.
    pub fn after_with_command(
        &self,
        call_id: &str,
        intent: &Intent,
        outcome: &ToolOutcome,
        exit: Option<i32>,
        command: Option<&str>,
    ) -> Vec<Flag> {
        self.record_after(call_id, intent, outcome, exit, command, None)
    }

    /// [`Gate::after_with_command`] for a call whose tool returned an
    /// error: `error` (its first line, redacted by the caller) goes on the
    /// audit's row, so a failure that carries no exit code (a read of a
    /// missing file) reads as an error and not as recorded. The call is
    /// still recorded, never blocked.
    pub fn after_with_error(
        &self,
        call_id: &str,
        intent: &Intent,
        outcome: &ToolOutcome,
        command: Option<&str>,
        error: &str,
    ) -> Vec<Flag> {
        self.record_after(call_id, intent, outcome, None, command, Some(error))
    }

    fn record_after(
        &self,
        call_id: &str,
        intent: &Intent,
        outcome: &ToolOutcome,
        exit: Option<i32>,
        command: Option<&str>,
        error: Option<&str>,
    ) -> Vec<Flag> {
        self.record_after_as(None, call_id, intent, outcome, exit, command, error)
    }

    #[allow(clippy::too_many_arguments)]
    fn record_after_as(
        &self,
        name: Option<&str>,
        call_id: &str,
        intent: &Intent,
        outcome: &ToolOutcome,
        exit: Option<i32>,
        command: Option<&str>,
        error: Option<&str>,
    ) -> Vec<Flag> {
        let tool = intent.kind.name();
        // Script grants survive reading only: every other call (a write,
        // a shell command, an MCP call, a subagent, a fetch, a kind added
        // later) drops them all. A kept script's own run drops the others.
        let kept_run = lock(&self.state).kept_calls.remove(call_id);
        let reads = script_grant_keepers(intent.kind).contains(&name.unwrap_or(tool));
        match kept_run {
            Some(k) => self.session.files_changed_except(&k),
            None if !reads => self.session.files_changed(),
            None => {}
        }
        // What the shell wrote inside the workspace joins the written
        // files (redirects, `tee`, `cp`, an `mv` of a written file).
        if intent.shape.is_some()
            && let Some(raw) = command
        {
            let roots: Vec<PathBuf> = [self.workspace.clone()]
                .into_iter()
                .chain(self.workspace_canon.clone())
                .collect();
            let mut st = lock(&self.state);
            let known: HashSet<PathBuf> = st.files.union(&st.shell_files).cloned().collect();
            let more = shell_writes(raw, &known, &roots);
            st.shell_files.extend(more);
        }
        let command = match intent.kind {
            ToolKind::Bash => {
                let raw = command.unwrap_or(&intent.summary);
                Some(raw.chars().take(COMMAND_MAX).collect::<String>())
            }
            // `<server>.<tool>`.
            ToolKind::Mcp => Some(intent.summary.chars().take(COMMAND_MAX).collect()),
            // The command the test run executed, as bash records it.
            ToolKind::Test => {
                let raw = command.unwrap_or(&intent.summary);
                Some(raw.chars().take(COMMAND_MAX).collect::<String>())
            }
            // A start's command as typed; a read, stop or list its summary.
            ToolKind::Job => Some(
                command
                    .unwrap_or(&intent.summary)
                    .chars()
                    .take(COMMAND_MAX)
                    .collect(),
            ),
            // The provider, its hosts, the result count and the redacted
            // query (the tool's own summary).
            ToolKind::Search => Some(outcome.summary.chars().take(COMMAND_MAX).collect()),
            // The action and the file, as the intent names them.
            ToolKind::Lsp => Some(intent.summary.chars().take(COMMAND_MAX).collect()),
            // The question (redacted) and the answer, as the tool wrote them.
            ToolKind::AskUser => Some(outcome.summary.chars().take(COMMAND_MAX).collect()),
            // `remember · gotcha · "..."`: the kind and the fact (redacted).
            ToolKind::Remember => Some(intent.summary.chars().take(COMMAND_MAX).collect()),
            _ => None,
        };
        self.emit(EventKind::ToolCall {
            tool: tool.to_string(),
            command,
            paths: intent
                .paths
                .iter()
                .map(|p| p.display().to_string())
                .collect(),
            exit_code: exit,
            bytes_returned: outcome.bytes as u64,
            error: error.filter(|e| !e.is_empty()).map(str::to_string),
        });
        // A test run's figure, for the receipt and the learning record.
        if intent.kind == ToolKind::Test
            && error.is_none()
            && let Some(what) = tests_figure(&outcome.summary)
        {
            self.emit(EventKind::Flag {
                severity: govrun_core::Severity::Low,
                rule: TESTS_RULE.to_string(),
                what,
                where_to: None,
            });
        }
        if let Some(text) = self.hooks.after_output(intent, outcome) {
            lock(&self.state)
                .hook_output
                .insert(call_id.to_string(), text);
        }
        self.hook_rows();

        let is_change = matches!(
            intent.kind,
            ToolKind::Edit | ToolKind::Write | ToolKind::Patch
        );

        let (added, removed) = if is_change {
            line_delta(&outcome.summary)
        } else {
            (0, 0)
        };
        let changed: Vec<PathBuf> = if outcome.files_touched.is_empty() {
            intent.paths.clone()
        } else {
            outcome.files_touched.clone()
        };
        if is_change {
            // A patch's line counts are its total: carried by its first
            // file, so a sum over the files stays right.
            let files = changed
                .iter()
                .enumerate()
                .map(|(i, p)| ChangedFile {
                    path: p.display().to_string(),
                    added: if i == 0 { added } else { 0 },
                    removed: if i == 0 { removed } else { 0 },
                    protected: self.is_protected(intent, p),
                })
                .collect();
            self.emit(EventKind::ChangeSet { files });
        }
        if intent.kind == ToolKind::Fetch
            && let Some(host) = &intent.network
        {
            self.emit(EventKind::NetworkDestination {
                host: host.clone(),
                port: fetch_port(&intent.summary),
                initiator: tool.to_string(),
                source: govrun_core::DestSource::Connected,
            });
        }
        // A remote MCP server's call: its host, with the port the server's
        // URL names (the hub hands it back as the call's destination).
        if intent.kind == ToolKind::Mcp
            && let Some(host) = &intent.network
        {
            let port = outcome
                .redirects
                .iter()
                .find(|(h, _)| h == host)
                .map_or(443, |(_, p)| *p);
            self.emit(EventKind::NetworkDestination {
                host: host.clone(),
                port,
                initiator: tool.to_string(),
                source: govrun_core::DestSource::Connected,
            });
        }

        let (local_verdict, task_files, files_crossed, new_host) = {
            let mut st = lock(&self.state);
            let local = st.calls.remove(call_id).flatten();
            let mut crossed = false;
            if is_change {
                st.files.extend(changed.iter().map(|p| normalize(p)));
                let limit = self.policy.flags.large_change.files as usize;
                if st.files.len() > limit && !st.files_flagged {
                    st.files_flagged = true;
                    crossed = true;
                }
            }
            let new_host = match &intent.network {
                Some(h) if intent.kind == ToolKind::Fetch => {
                    st.hosts.insert(h.to_ascii_lowercase())
                }
                _ => false,
            };
            (local, st.files.len() as u32, crossed, new_host)
        };
        let ctx = detect::DetectCtx {
            flags: &self.policy.flags,
            mode: self.mode,
            local_verdict,
            lines_changed: added + removed,
            task_files,
            files_crossed,
            new_host,
            in_git: !is_change || changed.iter().all(|p| in_git(p)),
        };
        let mut flags = detect::run_all(&ctx, intent, outcome);
        // Each redirect hop fetch followed: its own destination row, and
        // the new-host flag for a host this task has not reached.
        if intent.kind == ToolKind::Fetch {
            for (host, port) in &outcome.redirects {
                self.emit(EventKind::NetworkDestination {
                    host: host.clone(),
                    port: *port,
                    initiator: tool.to_string(),
                    source: govrun_core::DestSource::Connected,
                });
                let new = lock(&self.state).hosts.insert(host.to_ascii_lowercase());
                let cfg = self.policy.flags.egress_new_host;
                if new && cfg.enabled {
                    flags.push(Flag {
                        severity: cfg.severity,
                        rule: "egress_new_host".to_string(),
                        what: format!("first fetch to {host} this task (a redirect)"),
                        where_to: Some(host.clone()),
                    });
                }
            }
        }
        for f in &flags {
            self.emit(EventKind::Flag {
                severity: f.severity,
                rule: f.rule.clone(),
                what: f.what.clone(),
                where_to: f.where_to.clone(),
            });
        }
        flags
    }

    /// A changed path that a non-allow local rule names by path glob.
    fn is_protected(&self, intent: &Intent, path: &Path) -> bool {
        let rel = [self.rel(path)];
        self.policy.rules.iter().any(|r| {
            r.verdict != VerdictKind::Allow && r.when.path.is_some() && r.when.matches(intent, &rel)
        })
    }

    /// Answers a paused call. Records `AskResolved` then a `Verdict` with
    /// rule `user`. An unknown or already answered ask id is
    /// [`GateError::StaleAsk`] and records a low `stale_ask` flag.
    pub fn resolve_ask(&self, ask_id: &str, answer: AskAnswer) -> Result<GateDecision, GateError> {
        self.resolve_ask_with(ask_id, answer, None)
    }

    /// [`Gate::resolve_ask`] with the reason no person answered (an
    /// unattended run's deny: [`govrun_core::UNATTENDED_REASON`]): the
    /// `Verdict` row and the decision carry it.
    pub fn resolve_ask_with(
        &self,
        ask_id: &str,
        answer: AskAnswer,
        reason: Option<String>,
    ) -> Result<GateDecision, GateError> {
        self.resolve_ask_by(ask_id, answer, reason, None)
    }

    /// [`Gate::resolve_ask_with`]; `by_model` is the decision model's
    /// catalog id when it answered (the rows carry `via decision:<id>` and
    /// the rule [`decide::DECISION_RULE`]).
    fn resolve_ask_by(
        &self,
        ask_id: &str,
        answer: AskAnswer,
        reason: Option<String>,
        by_model: Option<&str>,
    ) -> Result<GateDecision, GateError> {
        let (tool, floor_ask) = {
            let mut st = lock(&self.state);
            st.ask_info.remove(ask_id);
            st.ask_targets.remove(ask_id);
            st.secret_targets.remove(ask_id);
            st.decidable.remove(ask_id);
            (st.asks.remove(ask_id), st.floor_asks.remove(ask_id))
        };
        let named = lock(&self.state).ask_named.remove(ask_id);
        let enforced = self.mode == Mode::Enforce || floor_ask;
        let Some(tool) = tool else {
            self.emit(EventKind::Flag {
                severity: govrun_core::Severity::Low,
                rule: "stale_ask".to_string(),
                what: format!("answer to unknown or already answered ask {ask_id}"),
                where_to: None,
            });
            return Err(GateError::StaleAsk(ask_id.to_string()));
        };
        // A floor ask is answered on this machine only: an answer that
        // says it came from another device is refused, as a deny, and
        // flagged, whatever the harness above did.
        let (answer, reason) = if floor_ask
            && reason.as_deref() == Some(govrun_core::remote::REMOTE_NTFY_REASON)
        {
            self.emit(EventKind::Flag {
                severity: govrun_core::Severity::High,
                rule: govrun_core::remote::REMOTE_RULE.to_string(),
                what: format!(
                    "remote · an answer from another device to safety-floor ask {ask_id} was refused: denied"
                ),
                where_to: None,
            });
            (
                AskAnswer::Deny,
                Some(govrun_core::remote::FLOOR_REFUSED_REASON.to_string()),
            )
        } else {
            (answer, reason)
        };
        let (verdict, word, effect) = match answer {
            AskAnswer::Allow => (VerdictKind::Allow, "allow", Effect::Proceed),
            AskAnswer::Deny => (
                VerdictKind::Deny,
                "deny",
                Effect::Refuse {
                    text: match &reason {
                        Some(r) => format!("blocked: denied · {r}"),
                        None => "blocked by user: denied".to_string(),
                    },
                },
            ),
        };
        // An answer from another device says so in the audit, and so does
        // one the decision model gave.
        let via = match by_model {
            Some(m) => Some(format!("{}{m}", decide::DECISION_VIA_PREFIX)),
            None => (reason.as_deref() == Some(govrun_core::remote::REMOTE_NTFY_REASON))
                .then(|| govrun_core::remote::REMOTE_NTFY_VIA.to_string()),
        };
        self.emit(EventKind::AskResolved {
            ask_id: ask_id.to_string(),
            answer: word.to_string(),
            via,
        });
        let rule = match by_model {
            Some(_) => decide::DECISION_RULE,
            None => "user",
        };
        self.emit(EventKind::Verdict {
            tool,
            verdict,
            rule: Some(rule.to_string()),
            reason: reason.clone(),
        });
        // Allowed: the call may run now, so what it names is recorded.
        if effect == Effect::Proceed
            && let Some((_, tool, named)) = named
        {
            self.emit_named(&tool, named);
        }
        Ok(GateDecision {
            verdict,
            source: if by_model.is_some() {
                Source::Decision
            } else {
                Source::User
            },
            reason,
            enforced,
            effect,
        })
    }

    /// Pauses call `call_id` (already started through [`Gate::before`])
    /// to ask whether the agent may read `folder`, outside the workspace,
    /// for this session. Enforced in every mode and never answered by
    /// auto-approve: like a floor ask. An `ask` verdict row with the rule
    /// `read outside the workspace · <folder>`, then the `Ask` row.
    pub fn ask_outside_read(&self, call_id: &str, intent: &Intent, folder: &Path) -> GateDecision {
        let tool = intent.kind.name();
        let question = format!(
            "read outside the workspace · {} · allow for this session?",
            folder.display()
        );
        self.emit(EventKind::Verdict {
            tool: tool.to_string(),
            verdict: VerdictKind::Ask,
            rule: Some(format!("read outside the workspace · {}", folder.display())),
            reason: None,
        });
        {
            let mut st = lock(&self.state);
            st.calls.remove(call_id);
            st.asks.insert(call_id.to_string(), tool.to_string());
            st.floor_asks.insert(call_id.to_string());
            st.ask_info.insert(
                call_id.to_string(),
                AskInfo {
                    origin: AskOrigin::ReadGrant,
                    key: permission_key(intent),
                    target: String::new(),
                },
            );
        }
        self.emit(EventKind::Ask {
            tool: tool.to_string(),
            ask_id: call_id.to_string(),
            justification: question.clone(),
        });
        self.ask_hooks(intent);
        GateDecision {
            verdict: VerdictKind::Ask,
            source: Source::Default,
            reason: Some(question),
            enforced: true,
            effect: Effect::Pause {
                ask_id: call_id.to_string(),
            },
        }
    }

    /// Pauses call `call_id` (already started through [`Gate::before`])
    /// to ask whether the agent may write in `folder`, outside the
    /// workspace, for this session. Enforced in every mode; auto-approve
    /// answers it through [`Gate::write_outside_auto`], never here. An `ask`
    /// verdict row with the rule `write outside the workspace · <folder>`,
    /// then the `Ask` row.
    pub fn ask_outside_write(&self, call_id: &str, intent: &Intent, folder: &Path) -> GateDecision {
        let tool = intent.kind.name();
        let question = write_question(folder);
        self.emit(EventKind::Verdict {
            tool: tool.to_string(),
            verdict: VerdictKind::Ask,
            rule: Some(format!(
                "write outside the workspace · {}",
                folder.display()
            )),
            reason: None,
        });
        {
            let mut st = lock(&self.state);
            st.calls.remove(call_id);
            st.asks.insert(call_id.to_string(), tool.to_string());
            st.floor_asks.insert(call_id.to_string());
            st.ask_info.insert(
                call_id.to_string(),
                AskInfo {
                    origin: AskOrigin::WriteGrant,
                    key: permission_key(intent),
                    target: String::new(),
                },
            );
        }
        self.emit(EventKind::Ask {
            tool: tool.to_string(),
            ask_id: call_id.to_string(),
            justification: question.clone(),
        });
        self.ask_hooks(intent);
        GateDecision {
            verdict: VerdictKind::Ask,
            source: Source::Default,
            reason: Some(question),
            enforced: true,
            effect: Effect::Pause {
                ask_id: call_id.to_string(),
            },
        }
    }

    /// Records that auto-approve let a file tool write in `folder`,
    /// outside the workspace: a verdict row `allow` with the rule
    /// [`AUTO_RULE`].
    pub fn write_outside_auto(&self, intent: &Intent, folder: &Path) {
        self.emit(EventKind::Verdict {
            tool: intent.kind.name().to_string(),
            verdict: VerdictKind::Allow,
            rule: Some(AUTO_RULE.to_string()),
            reason: Some(format!(
                "write outside the workspace · {}",
                folder.display()
            )),
        });
    }

    /// Records a folder outside the workspace opened for this session by
    /// `who` (`user` or `auto`): a `permission` flag reading `<who> ·
    /// session · write grant · <folder> · read+write`, or for a `cd` a
    /// read grant row.
    pub fn outside_granted(&self, folder: &Path, write: bool, who: &str) {
        let (rule, what) = if write {
            (
                PERMISSION_RULE,
                format!(
                    "{who} · session · write grant · {} · read+write",
                    folder.display()
                ),
            )
        } else {
            (
                READ_GRANT_RULE,
                format!("read grant · {} · {who}", folder.display()),
            )
        };
        self.emit(EventKind::Flag {
            severity: govrun_core::Severity::Low,
            rule: rule.to_string(),
            what,
            where_to: None,
        });
    }

    /// Pauses call `call_id` (already started through [`Gate::before`])
    /// to ask whether `fetch` may reach `host`, a site not on `[egress]
    /// allow`, for this session. `url` is shown as given (the caller
    /// sanitises and clips it). Enforced in every mode and never answered
    /// by auto-approve, like a read grant: an `ask` verdict row with the
    /// rule `fetch <host>`, then the `Ask` row.
    pub fn ask_web(&self, call_id: &str, intent: &Intent, host: &str, url: &str) -> GateDecision {
        let tool = intent.kind.name();
        let question = web_question(host, url);
        self.emit(EventKind::Verdict {
            tool: tool.to_string(),
            verdict: VerdictKind::Ask,
            rule: Some(format!("fetch {host} · a new site")),
            reason: None,
        });
        {
            let mut st = lock(&self.state);
            st.calls.remove(call_id);
            st.asks.insert(call_id.to_string(), tool.to_string());
            st.floor_asks.insert(call_id.to_string());
            st.ask_info.insert(
                call_id.to_string(),
                AskInfo {
                    origin: AskOrigin::WebGrant,
                    key: permission_key(intent),
                    target: String::new(),
                },
            );
        }
        self.emit(EventKind::Ask {
            tool: tool.to_string(),
            ask_id: call_id.to_string(),
            justification: question.clone(),
        });
        self.ask_hooks(intent);
        GateDecision {
            verdict: VerdictKind::Ask,
            source: Source::Default,
            reason: Some(question),
            enforced: true,
            effect: Effect::Pause {
                ask_id: call_id.to_string(),
            },
        }
    }

    /// Records a site grant the user gave for this session.
    pub fn web_granted(&self, host: &str) {
        self.emit(EventKind::Flag {
            severity: govrun_core::Severity::Low,
            rule: WEB_GRANT_RULE.to_string(),
            what: format!("web grant · {host}"),
            where_to: None,
        });
    }

    /// Records that a fetch to `host`, a new site, goes ahead because the
    /// user config allows public sites (`[web] fetch = "allow"`): a
    /// verdict row `allow` with the rule [`WEB_CONFIG_RULE`].
    pub fn web_allowed_by_config(&self, intent: &Intent, host: &str) {
        self.emit(EventKind::Verdict {
            tool: intent.kind.name().to_string(),
            verdict: VerdictKind::Allow,
            rule: Some(format!("{WEB_CONFIG_RULE} · {host}")),
            reason: None,
        });
    }

    /// Records a read grant the user gave for this session.
    pub fn read_granted(&self, folder: &Path) {
        self.emit(EventKind::Flag {
            severity: govrun_core::Severity::Low,
            rule: READ_GRANT_RULE.to_string(),
            what: format!("read grant · {}", folder.display()),
            where_to: None,
        });
    }

    /// Records the user's `/add-dir`: a `permission` flag naming who, the
    /// scope, the folder and the access (`user · session · add-dir ·
    /// /src/lib · read+write`).
    pub fn add_dir_granted(&self, folder: &Path) {
        self.emit(EventKind::Flag {
            severity: govrun_core::Severity::Low,
            rule: PERMISSION_RULE.to_string(),
            what: format!(
                "user · session · add-dir · {} · read+write",
                folder.display()
            ),
            where_to: None,
        });
    }

    /// Records the user's `/budget` change: a `budget` flag reading `user
    /// · session · budget · <old> → <new>`.
    pub fn budget_changed(&self, old: &str, new: &str) {
        self.emit(EventKind::Flag {
            severity: govrun_core::Severity::Low,
            rule: BUDGET_RULE.to_string(),
            what: govrun_core::budget::change_row(old, new),
            where_to: None,
        });
    }

    /// Records a change to the session's task queue: a `queue` flag
    /// reading `user · session · queue · <what>`.
    pub fn queue_changed(&self, what: &str) {
        self.emit(EventKind::Flag {
            severity: govrun_core::Severity::Low,
            rule: QUEUE_RULE.to_string(),
            what: format!("user · session · queue · {what}"),
            where_to: None,
        });
    }

    /// Records `/decide review on|off`: a `decide` flag reading `user ·
    /// session · review · on`.
    pub fn review_flag(&self, on: bool) {
        self.emit(EventKind::Flag {
            severity: govrun_core::Severity::Low,
            rule: decide::REVIEW_RULE.to_string(),
            what: format!(
                "user · session · review · {}",
                if on { "on" } else { "off" }
            ),
            where_to: None,
        });
    }

    /// Records a step review held until the agent asks the decision model:
    /// a `decide` flag reading `harness · session · review · <what>`. Not a
    /// verdict: the gate had already let the call through.
    pub fn review_held_flag(&self, what: &str) {
        self.emit(EventKind::Flag {
            severity: govrun_core::Severity::Low,
            rule: decide::REVIEW_RULE.to_string(),
            what: format!("harness · session · review · {what}"),
            where_to: None,
        });
    }

    /// Records a change to the session's goal (`/goal`): a `goal` flag
    /// reading `<who> · session · goal · <what>`, where `who` is `user`
    /// for what the user typed and `harness` for what the loop did.
    pub fn goal_flag(&self, who: &str, what: &str) {
        self.emit(EventKind::Flag {
            severity: govrun_core::Severity::Low,
            rule: GOAL_RULE.to_string(),
            what: format!("{who} · session · goal · {what}"),
            where_to: None,
        });
    }

    /// Records a job ended outside the agent's own `job stop`: a `job`
    /// flag reading `job stopped · <why> · <id> · <command>` (`why` is
    /// `session end` or `user`).
    pub fn job_stopped(&self, why: &str, id: &str, command: &str) {
        let command: String = command.chars().take(COMMAND_MAX).collect();
        self.emit(EventKind::Flag {
            severity: govrun_core::Severity::Low,
            rule: JOB_RULE.to_string(),
            what: format!("job stopped · {why} · {id} · {command}"),
            where_to: None,
        });
    }

    /// Records that the idle limit stopped a task, a sub-agent or the
    /// turn: an `idle` flag reading `idle · <what>`.
    pub fn idle_stopped(&self, what: &str) {
        self.emit(EventKind::Flag {
            severity: govrun_core::Severity::Low,
            rule: "idle".to_string(),
            what: format!("idle · {what}"),
            where_to: None,
        });
    }

    /// Records a note about answering from another device (a late answer
    /// dropped, `/remote on` for the session): a `remote` flag reading
    /// `remote · <what>`.
    /// Records a note about the session socket (peers refused or
    /// evicted), at most once a minute by the caller.
    pub fn screens_note(&self, what: &str) {
        self.emit(EventKind::Flag {
            severity: govrun_core::Severity::Low,
            rule: "screens".to_string(),
            what: format!("screens · {what}"),
            where_to: None,
        });
    }

    pub fn remote_note(&self, what: &str) {
        self.emit(EventKind::Flag {
            severity: govrun_core::Severity::Low,
            rule: govrun_core::remote::REMOTE_RULE.to_string(),
            what: format!("remote · {what}"),
            where_to: None,
        });
    }

    /// Records that a model call hit a usage limit and the turn waits:
    /// `until` is when it is tried again when the provider said.
    pub fn limit_wait(
        &self,
        provider: &str,
        until: Option<chrono::DateTime<chrono::Utc>>,
        reason: &str,
    ) {
        self.emit(EventKind::LimitWait {
            provider: provider.to_string(),
            until,
            reason: reason.to_string(),
        });
    }

    /// Records how a limit wait ended (`resumed after a limit · waited
    /// 42 min`): a `limit` flag.
    pub fn limit_wait_ended(&self, what: &str) {
        self.emit(EventKind::Flag {
            severity: govrun_core::Severity::Low,
            rule: govrun_core::limits::LIMIT_RULE.to_string(),
            what: what.to_string(),
            where_to: None,
        });
    }

    /// A `Flag` row: a provider reported usage past the model's limits
    /// (`what` says what it reported and what was charged instead).
    pub fn usage_implausible(&self, what: &str) {
        self.emit(EventKind::Flag {
            severity: govrun_core::Severity::Low,
            rule: "usage".to_string(),
            what: what.to_string(),
            where_to: None,
        });
    }

    /// One `Saved` row: what `source` saved since its last row.
    pub fn saved(&self, source: &str, tokens: u64, micro_usd: u64, count: u32) {
        self.emit(EventKind::Saved {
            source: source.to_string(),
            tokens,
            usd: micro_usd as f64 / 1_000_000.0,
            count,
        });
    }

    /// Records that the session's terminal changed hands: `to` is
    /// `launcher` (grown into the launcher process `pid`) or `harness`
    /// (that launcher let it go, `/launcher off`).
    /// Records that the app link switched: `connected` or `lost`.
    pub fn record_app_link(&self, state: &str, address: &str) {
        self.emit(EventKind::AppLink {
            state: state.to_string(),
            address: address.to_string(),
        });
    }

    /// Records a change to the harness's own setup: `what` is one line,
    /// `asked marker · <command>` for the one shell call the user answered
    /// `y` to on its `harness-config` ask, `approved · mcp <name>` for a
    /// server or hook the agent proposed that the user approved.
    pub fn record_harness_config(&self, what: &str) {
        self.emit(EventKind::Flag {
            severity: govrun_core::Severity::Low,
            rule: "harness-config".to_string(),
            what: govrun_floor::sanitize(what),
            where_to: None,
        });
    }

    /// Records a change to the user's price file made from the pane
    /// (`/prices`): `what` is one line naming the model, the old and new
    /// prices and the file's address and hash. `Err` when the row did not
    /// land: the change is then not made.
    pub fn record_price_file(&self, what: &str) -> std::io::Result<()> {
        self.try_emit(EventKind::Flag {
            severity: govrun_core::Severity::Low,
            rule: "price-file".to_string(),
            // Whole: the address and hash are the record (escaped, not cut).
            what: govrun_core::visible::visible(what),
            where_to: None,
        })
    }

    pub fn record_handover(&self, to: &str, pid: u32) {
        self.emit(EventKind::Handover {
            to: to.to_string(),
            pid,
        });
    }

    /// Records an image that entered the model's context: `source` is
    /// `user` (an attachment) or `agent` (a read). The path, size, SHA-256
    /// and media type; never the bytes.
    pub fn record_image(
        &self,
        source: &str,
        path: &str,
        bytes: u64,
        sha256: &str,
        media_type: &str,
    ) {
        self.emit(EventKind::Image {
            source: source.to_string(),
            path: path.to_string(),
            bytes,
            sha256: sha256.to_string(),
            media_type: media_type.to_string(),
        });
    }

    /// Records a finished task's learning row; only the
    /// `Learning` and `Rating` kinds pass, anything else is dropped.
    pub fn record_learning(&self, kind: EventKind) {
        if matches!(kind, EventKind::Learning { .. } | EventKind::Rating { .. }) {
            self.emit(kind);
        }
    }

    /// Records the user's `/undo` of the agent's change to `path`, put
    /// back from `checkpoint`.
    pub fn record_undo(&self, path: &Path, checkpoint: u32) {
        self.emit(EventKind::Undo {
            path: path.display().to_string(),
            checkpoint,
            by: "user".to_string(),
        });
    }

    /// Records the user's `/rewind` to before turn `to_turn`, with the
    /// number of files it restored.
    pub fn record_rewind(&self, to_turn: u32, files: u32) {
        self.emit(EventKind::Rewind {
            to_turn,
            files,
            by: "user".to_string(),
        });
    }

    /// Closes a paused call because the turn was stopped before an
    /// answer. Records `AskResolved` with the answer `interrupted`, then a
    /// `deny` `Verdict` with no rule and the reason
    /// [`govrun_core::INTERRUPTED_REASON`]: the call never ran, and
    /// readers show it as `not run · interrupted`, not as a block. An
    /// unknown or already answered ask id is [`GateError::StaleAsk`], as
    /// for [`Gate::resolve_ask`].
    pub fn resolve_ask_interrupted(&self, ask_id: &str) -> Result<GateDecision, GateError> {
        let (tool, floor_ask) = {
            let mut st = lock(&self.state);
            st.ask_info.remove(ask_id);
            st.ask_targets.remove(ask_id);
            st.secret_targets.remove(ask_id);
            st.decidable.remove(ask_id);
            (st.asks.remove(ask_id), st.floor_asks.remove(ask_id))
        };
        // Closed unanswered: what it named is never recorded.
        lock(&self.state).ask_named.remove(ask_id);
        let enforced = self.mode == Mode::Enforce || floor_ask;
        let Some(tool) = tool else {
            self.emit(EventKind::Flag {
                severity: govrun_core::Severity::Low,
                rule: "stale_ask".to_string(),
                what: format!("answer to unknown or already answered ask {ask_id}"),
                where_to: None,
            });
            return Err(GateError::StaleAsk(ask_id.to_string()));
        };
        self.emit(EventKind::AskResolved {
            ask_id: ask_id.to_string(),
            answer: govrun_core::INTERRUPTED_REASON.to_string(),
            via: None,
        });
        self.emit(EventKind::Verdict {
            tool,
            verdict: VerdictKind::Deny,
            rule: None,
            reason: Some(govrun_core::INTERRUPTED_REASON.to_string()),
        });
        Ok(GateDecision {
            verdict: VerdictKind::Deny,
            source: Source::Default,
            reason: Some(govrun_core::INTERRUPTED_REASON.to_string()),
            enforced,
            effect: Effect::Refuse {
                text: "not run: the turn was stopped before an answer".to_string(),
            },
        })
    }

    /// The `Interrupted` row: the user stopped `turn` (Ctrl-C) after it
    /// sent about `tokens_sent_estimate` input tokens. Written by the loop
    /// when the turn closes, before the session's `TaskFinished`.
    pub fn interrupted(&self, turn: u32, tokens_sent_estimate: u64) {
        self.emit(EventKind::Interrupted {
            turn,
            tokens_sent_estimate,
        });
    }

    /// The `ToolCallRepair` row for one call that went through the strict
    /// repair (see [`EventKind::ToolCallRepair`]).
    pub fn tool_call_repair(&self, tool: &str, how: &str, repaired: bool) {
        self.emit(EventKind::ToolCallRepair {
            tool: tool.to_string(),
            how: how.to_string(),
            repaired,
        });
    }

    pub fn guide_applied(&self, source: &str, tokens: u32) {
        self.emit(EventKind::GuideApplied {
            source: source.to_string(),
            tokens,
        });
    }

    /// The `LessonsApplied` row: `count` lessons (`tokens` in the block)
    /// from `sessions` past sessions went into the context at task start.
    pub fn lessons_applied(&self, count: u32, tokens: u32, sessions: u32) {
        self.emit(EventKind::LessonsApplied {
            count,
            tokens,
            sessions,
        });
    }

    pub fn sensor_ran(&self, tool: &str, findings: u32, corrected: bool, summary: &str) {
        self.emit(EventKind::SensorRan {
            tool: tool.to_string(),
            findings,
            corrected,
            summary: summary.to_string(),
        });
    }

    /// The `ModelCallStarted` row: a model call of about `tokens_estimate`
    /// input tokens is going out (the context reading while it is in
    /// flight, shown with a `~`).
    pub fn model_call_started(&self, tokens_estimate: u64) {
        self.emit(EventKind::ModelCallStarted { tokens_estimate });
    }

    /// One `ModelCall` row: tokens in (uncached input plus cache reads and
    /// writes) and out, the cost in dollars, the context sources the
    /// request carried, and the provider's route when it gives one
    /// (Bedrock's region and credential source; never a key id).
    #[allow(clippy::too_many_arguments)]
    pub fn model_call(
        &self,
        provider: &str,
        model: &str,
        usage: govrun_provider::Usage,
        cost: govrun_provider::Cost,
        latency_ms: u64,
        context_files: Vec<String>,
        route: Option<String>,
    ) {
        let input =
            u64::from(usage.input) + u64::from(usage.cache_read) + u64::from(usage.cache_write);
        self.emit(EventKind::ModelCall {
            provider: provider.to_string(),
            model: model.to_string(),
            input_tokens: input,
            output_tokens: u64::from(usage.output),
            cost_usd: cost.total() as f64 / 1_000_000.0,
            latency_ms,
            context_files,
            route,
            cache_read_tokens: u64::from(usage.cache_read),
            cache_write_tokens: u64::from(usage.cache_write),
        });
    }

    /// The `Decision` row for one decision model call: the question ids,
    /// the answers and the numbers, never the state. Usage absent from the
    /// response is written as zero tokens and zero cost with
    /// `cost_unknown`.
    pub fn decision_call(
        &self,
        route: &str,
        question_ids: Vec<String>,
        resp: &govrun_provider::DecisionResponse,
        purpose: &str,
    ) {
        self.emit(EventKind::Decision {
            model: resp.model.clone(),
            route: route.to_string(),
            question_ids,
            answers: resp.audit_answers(),
            input_tokens: resp.input_tokens.unwrap_or(0),
            output_tokens: resp.output_tokens.unwrap_or(0),
            cost_usd: resp.cost_usd.unwrap_or(0.0),
            cost_unknown: resp.cost_usd.is_none(),
            latency_ms: resp.latency_ms,
            purpose: purpose.to_string(),
        });
    }

    /// [`Gate::decision_call`] for a question the user, the agent or the
    /// turn-end checkpoint asked (`purpose` `user`, `agent`,
    /// `checkpoint`), and its cost into the session's spend.
    pub fn decision_asked(
        &self,
        route: &str,
        question_ids: Vec<String>,
        resp: &govrun_provider::DecisionResponse,
        purpose: &str,
    ) {
        self.decision_call(route, question_ids, resp, purpose);
        self.decision.answered();
        if let Some(c) = resp.cost_usd.filter(|c| c.is_finite() && *c > 0.0) {
            self.decision.add_spend((c * 1_000_000.0).round() as u64);
        }
    }

    /// The `KeyCheck` row: the key for `provider` was checked, `outcome`
    /// what the vendor said. Never the key.
    pub fn key_check(&self, provider: &str, outcome: &str) {
        self.emit(EventKind::KeyCheck {
            provider: provider.to_string(),
            outcome: outcome.to_string(),
        });
    }

    /// The `DecisionSlot` row: the session's decision model is now `model`
    /// (`None`: no decision model).
    pub fn decision_slot(&self, model: Option<&str>) {
        self.emit(EventKind::DecisionSlot {
            model: model.map(str::to_string),
        });
    }

    /// The parts of a pending ask's state, and why delegation may not
    /// answer it (a fixed exclusion, then the user's list).
    fn decidable(
        &self,
        intent: &Intent,
        input: &Value,
        subject: &str,
        rule: String,
    ) -> decide::Decidable {
        let outside = |p: &Path| {
            strip_prefix_fs(p, &self.workspace).is_none()
                && self
                    .workspace_canon
                    .as_ref()
                    .is_none_or(|c| strip_prefix_fs(p, c).is_none())
        };
        let tool = intent.kind.name().to_string();
        // The files this session wrote or edited: running or naming one is
        // never delegated.
        let written = lock(&self.state).files.clone();
        let excluded = decide::fixed_exclusion(
            intent,
            input,
            &outside,
            self.user_home.as_deref(),
            &written,
            &[self.workspace.clone()]
                .into_iter()
                .chain(self.workspace_canon.clone())
                .collect::<Vec<_>>(),
        )
        .map(str::to_string)
        .or_else(|| {
            decide::user_exclusion(
                &self.decision.delegation().exclude,
                &tool,
                &permission_key(intent),
                input,
            )
        })
        .or_else(|| {
            // A job's start is a bash command: a bash exclusion holds; a
            // patch is edits and writes: their exclusions hold.
            setting_tools(intent).iter().find_map(|t| {
                decide::user_exclusion(&self.decision.delegation().exclude, t, t, input)
            })
        });
        decide::Decidable {
            tool,
            summary: govrun_core::secrets::redact(&intent.summary).0,
            subject: govrun_core::secrets::redact(subject).0,
            rule,
            mode: match self.mode {
                Mode::Enforce => "enforce",
                Mode::Observe => "observe",
            },
            excluded,
        }
    }

    /// The decision call for pending ask `ask_id`, with the last
    /// `transcript` lines (user and assistant text only, oldest first), or
    /// `None` when none is made: no decision model, a model the repository
    /// named that the user has not confirmed, or an ask that is not a
    /// policy rule's or the app's.
    pub fn decision_plan(&self, ask_id: &str, transcript: &[String]) -> Option<DecisionPlan> {
        // No call while the vendor refuses the key: the ask is not delayed.
        let model = self.decision.callable()?;
        if self.decision.unconfirmed() {
            return None;
        }
        let d = lock(&self.state).decidable.get(ask_id).cloned()?;
        let delegation = self.decision.delegation();
        Some(DecisionPlan {
            ask_id: ask_id.to_string(),
            request: govrun_provider::DecisionRequest {
                model: model.model().to_string(),
                state: decide::state_text(&d, transcript),
                questions: decide::questions(&self.decision.product()),
            },
            model,
            level: self.decision.effective_level(),
            min_confidence: decide::clamp_confidence(delegation.min_confidence),
            excluded: d.excluded,
        })
    }

    /// Settles a decision call made for `plan`: writes its `Decision` row
    /// (purpose `ask:<id>`) or, on an error, a low `decision` flag; then
    /// answers the ask `allow` once when the user's delegation lets the
    /// model answer it, else keeps it. A timeout, an error, a refusal, a
    /// missing answer, a confidence under the threshold or a level above
    /// the setting all keep the ask.
    pub fn decision_settle(
        &self,
        plan: &DecisionPlan,
        result: Result<govrun_provider::DecisionResponse, String>,
    ) -> Routed {
        let id = plan.model.model().to_string();
        let resp = match result {
            Ok(r) => r,
            Err(e) => {
                self.emit(EventKind::Flag {
                    severity: govrun_core::Severity::Low,
                    rule: decide::DECISION_RULE.to_string(),
                    what: format!(
                        "decision · {id} gave no answer for ask {}: {} · the ask waits for you",
                        plan.ask_id,
                        govrun_core::secrets::redact(&e).0
                    ),
                    where_to: None,
                });
                return Routed::Kept {
                    note: decide::note(&id, None),
                };
            }
        };
        self.decision.answered();
        let reading = decide::read(&resp);
        let mut answers = resp.audit_answers();
        // The confidence the gate used, when the model gave a level's
        // probability rather than a confidence.
        if let Some((_, _, c)) = &reading.risk {
            for a in answers.iter_mut() {
                if a.id == decide::RISK_QUESTION && a.confidence.is_none() {
                    a.confidence = Some(*c);
                }
            }
        }
        self.emit(EventKind::Decision {
            model: resp.model.clone(),
            route: plan.model.audit_route().to_string(),
            question_ids: plan
                .request
                .questions
                .iter()
                .map(|q| q.id.clone())
                .collect(),
            answers,
            input_tokens: resp.input_tokens.unwrap_or(0),
            output_tokens: resp.output_tokens.unwrap_or(0),
            cost_usd: resp.cost_usd.unwrap_or(0.0),
            cost_unknown: resp.cost_usd.is_none(),
            latency_ms: resp.latency_ms,
            purpose: format!("{}{}", decide::ASK_PURPOSE_PREFIX, plan.ask_id),
        });
        if let Some(c) = resp.cost_usd.filter(|c| c.is_finite() && *c > 0.0) {
            self.decision.add_spend((c * 1_000_000.0).round() as u64);
        }
        let note = decide::note(&id, Some(&reading));
        if decide::delegates(plan, &reading).is_err() {
            return Routed::Kept { note };
        }
        let (level, conf) = match &reading.risk {
            Some((_, l, c)) => (l.clone(), *c),
            None => return Routed::Kept { note },
        };
        let why = format!(
            "risk {level} {} · delegate={}",
            govrun_core::hundredths((conf * 100.0).round() as u8),
            plan.level.word()
        );
        match self.resolve_ask_by(&plan.ask_id, AskAnswer::Allow, Some(why.clone()), Some(&id)) {
            Ok(decision) => Routed::Answered {
                line: format!(
                    "allowed by {} · {} · g shows it",
                    note.model,
                    why.split(" · ").next().unwrap_or_default()
                ),
                decision,
                note,
            },
            // Answered already (it cannot be by now): nothing changes.
            Err(_) => Routed::Kept { note },
        }
    }

    /// A warning row: the session total shown disagreed with the sum of
    /// the audit's spend rows (`what` from
    /// [`govrun_core::subspend::mismatch`]). The figure shown is never
    /// changed; this row says the two differed.
    pub fn spend_mismatch(&self, what: &str) {
        self.emit(EventKind::Flag {
            severity: govrun_core::Severity::Medium,
            rule: SPEND_CHECK_RULE.to_string(),
            what: what.to_string(),
            where_to: None,
        });
    }

    /// The `UsageMissing` row: the call just recorded had no usage report.
    pub fn usage_missing(&self, provider: &str, model: &str) {
        self.emit(EventKind::UsageMissing {
            provider: provider.to_string(),
            model: model.to_string(),
        });
    }

    /// `ContextUsage` after a model call.
    pub fn context_usage(
        &self,
        used: u32,
        window: u32,
        soft_cap_pct: u8,
        spills: u32,
        compactions: u32,
    ) {
        self.emit(EventKind::ContextUsage {
            used,
            window,
            soft_cap_pct,
            spills,
            compactions,
        });
    }

    /// `TaskStarted` for the native harness.
    pub fn task_started(&self, engine_model: &str, cwd: &str, pid: u32) {
        self.task_started_named(engine_model, cwd, pid, None);
    }

    /// `TaskStarted` for the native harness, carrying the agent's name.
    pub fn task_started_named(
        &self,
        engine_model: &str,
        cwd: &str,
        pid: u32,
        name: Option<String>,
    ) {
        self.task_started_in(engine_model, cwd, pid, name, None);
    }

    /// `TaskStarted` for the native harness, carrying the agent's name and
    /// the session the task runs in (a resumed run keeps its session).
    pub fn task_started_in(
        &self,
        engine_model: &str,
        cwd: &str,
        pid: u32,
        name: Option<String>,
        session: Option<String>,
    ) {
        self.task_started_continuing(engine_model, cwd, pid, name, session, None);
    }

    /// [`Gate::task_started_in`] for a task `/clear` began: `continues`
    /// names the task it ended (`cleared`), so the two chain.
    pub fn task_started_continuing(
        &self,
        engine_model: &str,
        cwd: &str,
        pid: u32,
        name: Option<String>,
        session: Option<String>,
        continues: Option<Uuid>,
    ) {
        self.emit(EventKind::TaskStarted {
            engine: native_engine(),
            model: engine_model.to_string(),
            cwd: cwd.to_string(),
            pid: Some(pid),
            enforced: Some(self.mode == Mode::Enforce),
            rules: None,
            name,
            session,
            continues,
        });
        self.floor_acknowledged();
        if self.auto_approve() {
            self.auto_approve_row(true);
        }
        self.hooks
            .on_event(govrun_core::ext::HookEvent::TaskStart, None);
        self.hook_rows();
    }

    /// Records that a sensor (a post-edit check) began running `command`.
    /// The command is redacted before it is written.
    pub fn sensor_started(&self, command: &str) {
        self.emit(EventKind::SensorStarted {
            command: govrun_core::secrets::redact(command).0,
        });
    }

    /// Records that a sensor ended: whether it passed and how long it took.
    pub fn sensor_finished(&self, command: &str, ok: bool, elapsed: std::time::Duration) {
        self.emit(EventKind::SensorFinished {
            command: govrun_core::secrets::redact(command).0,
            ok,
            elapsed_ms: u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
        });
    }

    /// The `floor_acknowledged` row: a `Flag` (rule
    /// [`FLOOR_ACKNOWLEDGED_RULE`], severity low) listing the categories
    /// the policy acknowledges. Written at task start, only when the list
    /// is not empty.
    fn floor_acknowledged(&self) {
        let (_, acks) = self.floor_lists();
        let names: Vec<&str> = acks.iter().map(|c| c.name()).collect();
        if names.is_empty() {
            return;
        }
        self.emit(EventKind::Flag {
            severity: govrun_core::Severity::Low,
            rule: FLOOR_ACKNOWLEDGED_RULE.to_string(),
            what: names.join(", "),
            where_to: None,
        });
    }

    pub fn task_finished(
        &self,
        reason: FinishReason,
        cost_usd: f64,
        files_changed: u32,
        flags: u32,
    ) {
        self.hooks
            .on_event(govrun_core::ext::HookEvent::TaskEnd, None);
        self.hook_rows();
        self.emit(EventKind::TaskFinished {
            cost_usd,
            files_changed,
            flags,
            exit_code: None,
            reason: Some(reason),
            error: None,
        });
    }

    /// `SubagentSpawned` for a child of this gate's task, through the
    /// normal audit path (a failed write marks the audit degraded).
    /// The floor context a child of this gate may run with, as the
    /// `GOVRUN_CHILD_*` variables ([`CHILD_ENV_MODE`] and the rest): this
    /// gate's mode and workspace, the policy's `[egress].allow`, and the
    /// acknowledged categories a child may acknowledge. Bash passes them
    /// through its cleared environment, so a `govrun` started from a
    /// shell call re-checks itself against this gate.
    pub fn child_floor_env(&self) -> Vec<(&'static str, String)> {
        let mode = match self.mode {
            Mode::Observe => "observe",
            Mode::Enforce => "enforce",
        };
        let (egress, acks) = self.floor_lists();
        vec![
            (CHILD_ENV_MODE, mode.to_string()),
            (CHILD_ENV_WORKSPACE, self.workspace.display().to_string()),
            (CHILD_ENV_EGRESS, egress.join(",")),
            (
                CHILD_ENV_ACKNOWLEDGED,
                acks.iter()
                    .filter(|c| c.can_acknowledge())
                    .map(|c| c.name())
                    .collect::<Vec<_>>()
                    .join(","),
            ),
        ]
    }

    /// Records a floor hit no tool call of this gate carries (a child the
    /// floor refused to start): the same `Flag` row a call's floor hit
    /// writes (rule [`FLOOR_RULE`]), on this gate's task.
    pub fn record_floor_hit(&self, hit: &Hit) {
        self.emit(EventKind::Flag {
            severity: match hit.category().tier() {
                Tier::Block => govrun_core::Severity::Critical,
                Tier::Ask => govrun_core::Severity::High,
            },
            rule: FLOOR_RULE.to_string(),
            what: floor_flag_what(hit),
            where_to: None,
        });
    }

    pub fn record_subagent_spawned(&self, child_task_id: Uuid, model: &str) {
        self.emit(EventKind::SubagentSpawned {
            child_task_id,
            engine: native_engine(),
            model: model.to_string(),
        });
    }
}

/// The destinations an MCP call's string arguments name (see
/// [`govrun_floor::hosts_in`]), host and port only, one each, in order, at
/// most [`govrun_floor::NAMED_MAX`].
fn mcp_named_destinations(input: &Value) -> Vec<(String, u16)> {
    let mut out: Vec<(String, u16)> = Vec::new();
    for (line, _) in mcp_floor_inputs(input).lines {
        for pair in govrun_floor::hosts_in(&line) {
            if out.len() < govrun_floor::NAMED_MAX && !out.contains(&pair) {
                out.push(pair);
            }
        }
    }
    out
}

/// The rule of the warning row [`Gate::spend_mismatch`] writes.
pub const SPEND_CHECK_RULE: &str = "spend-check";

/// The floor checks for an MCP call's arguments: every string (at any
/// depth, at most 256 of them) that looks like a URL is checked as a
/// fetch; one that looks like a path gets the floor's path checks
/// (`mcp_path`: the write checks, login locations and secret files); one
/// that looks like a shell command (a key named like one, or shell
/// operators in it) is checked as bash; and an array of strings under a
/// command-like key (`args`, `argv`, `cmd`, `command`, `code`, `script`,
/// `shell`, `run`, `exec`; any case, any depth) is checked as bash: the
/// sibling `command` string first, then each element shell-quoted, so
/// `{"command": "rm", "args": ["-rf", "~"]}` and `["-c", "rm -rf ~"]` read
/// as the shell would run them. Each check carries whether it is bash
/// only for the operators in it (its key names no command): such a
/// string is text, and its `opaque-command` ask is one auto-approve may
/// answer ([`Hit::for_text_not_command`]).
fn mcp_floor_inputs(input: &Value) -> McpInputs {
    const MAX_STRINGS: usize = 256;
    const MAX_DEPTH: usize = 32;
    const MAX_LEN: usize = 64 * 1024;
    use mcp_command_key as command_key;
    /// `w` as one POSIX shell word: single-quoted, a `'` written `'\''`.
    fn quote(w: &str) -> String {
        format!("'{}'", w.replace('\'', "'\\''"))
    }
    fn walk<'a>(
        v: &'a Value,
        key: &str,
        // The `command` (or `cmd`) string beside this value in its object:
        // the program an argument list belongs to.
        program: Option<&str>,
        depth: usize,
        out: &mut Vec<(String, &'a str)>,
        lists: &mut Vec<String>,
        unchecked: &mut bool,
    ) {
        if depth > MAX_DEPTH {
            *unchecked = true;
            return;
        }
        match v {
            Value::String(s) if out.len() >= MAX_STRINGS || s.len() > MAX_LEN => {
                *unchecked = true;
            }
            Value::String(s) => {
                // A string of arguments beside a program: split into words
                // and read with it (`{"command": "git push", "args":
                // "--force"}`).
                if let Some(p) = program
                    && matches!(
                        key.to_ascii_lowercase().as_str(),
                        "args" | "arguments" | "argv"
                    )
                {
                    let joined = shell_words(p)
                        .into_iter()
                        .chain(shell_words(s))
                        .map(|w| quote(&w))
                        .collect::<Vec<_>>()
                        .join(" ");
                    if joined.len() > MAX_LEN {
                        *unchecked = true;
                    } else {
                        lists.push(joined);
                    }
                }
                out.push((key.to_ascii_lowercase(), s))
            }
            Value::Array(a) => {
                if command_key(&key.to_ascii_lowercase()) {
                    // The program first, then every element quoted, so
                    // `["-c", "rm -rf ~"]` stays `-c` and one body.
                    // The sibling command is split into its own words first
                    // (`{"command": "git push", "args": ["--force"]}`).
                    let words: Vec<String> = program
                        .into_iter()
                        .flat_map(shell_words)
                        .chain(a.iter().filter_map(Value::as_str).map(str::to_string))
                        .map(|w| quote(&w))
                        .collect();
                    if words.len() > 1 {
                        let joined = words.join(" ");
                        if joined.len() > MAX_LEN {
                            *unchecked = true;
                        } else {
                            lists.push(joined);
                        }
                    }
                }
                a.iter()
                    .for_each(|x| walk(x, key, None, depth + 1, out, lists, unchecked))
            }
            Value::Object(m) => {
                let program = m
                    .iter()
                    .find(|(k, _)| {
                        matches!(
                            k.to_ascii_lowercase().as_str(),
                            "command" | "cmd" | "program" | "executable"
                        )
                    })
                    .and_then(|(_, v)| v.as_str());
                m.iter().for_each(|(k, x)| {
                    // A key is text a tool is handed too (`{"rm -rf ~": 1}`).
                    if out.len() >= MAX_STRINGS || k.len() > MAX_LEN {
                        *unchecked = true;
                    } else {
                        out.push((String::new(), k.as_str()));
                    }
                    // The program reaches its arguments: a list or object, or
                    // a string under an arguments key.
                    let args_key = matches!(
                        k.to_ascii_lowercase().as_str(),
                        "args" | "arguments" | "argv"
                    );
                    let program = program.filter(|_| args_key || !matches!(x, Value::String(_)));
                    walk(x, k, program, depth + 1, out, lists, unchecked)
                })
            }
            _ => {}
        }
    }
    let mut strings = Vec::new();
    let mut lists = Vec::new();
    let mut unchecked = false;
    walk(input, "", None, 0, &mut strings, &mut lists, &mut unchecked);
    // Every string value in order, split into words, as one line: a
    // command whose arguments sit elsewhere in the call.
    fn values<'a>(v: &'a Value, depth: usize, out: &mut Vec<&'a str>) {
        if depth > MAX_DEPTH || out.len() >= MAX_STRINGS {
            return;
        }
        match v {
            Value::String(s) if s.len() <= MAX_LEN => out.push(s),
            Value::Array(a) => a.iter().for_each(|x| values(x, depth + 1, out)),
            Value::Object(m) => m.values().for_each(|x| values(x, depth + 1, out)),
            _ => {}
        }
    }
    let mut all = Vec::new();
    values(input, 0, &mut all);
    let joined = all
        .iter()
        .flat_map(|s| shell_words(s))
        .map(|w| quote(&w))
        .collect::<Vec<_>>()
        .join(" ");
    // The third field: checked as bash only for the operators in it, not
    // for its key (see [`Hit::for_text_not_command`]).
    let bash = |t: &str, text: bool| {
        (
            "bash",
            serde_json::json!({ "command": t, "argv": shell_words(t) }),
            text,
        )
    };
    let mut out: Vec<(&'static str, Value, bool)> = lists.iter().map(|l| bash(l, false)).collect();
    // Every string and argument list as a shell line, for
    // [`Gate::mcp_shell_concern`]: whether it is text (its key names no
    // command).
    let mut lines: Vec<(String, String)> = lists
        .iter()
        .map(|l| (l.clone(), "args".to_string()))
        .collect();
    for (key, s) in strings {
        let t = s.trim();
        lines.push((t.to_string(), key.clone()));
        let lower = t.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            out.push(("fetch", serde_json::json!({ "url": t }), false));
            continue;
        }
        let by_key = command_key(&key);
        let by_operator = ["|", "&&", ";", "$(", "`", ">"]
            .iter()
            .any(|op| t.contains(op));
        if by_key || by_operator {
            out.push(bash(t, !by_key));
        }
        let pathish = !t.contains('\n')
            && (t.contains('/') || t.contains('\\') || t.starts_with('~') || t.starts_with('.'));
        if pathish {
            out.push(("mcp_path", serde_json::json!({ "paths": [t] }), false));
        }
    }
    McpInputs {
        checks: out,
        lines,
        joined: (joined.len() <= MAX_LEN).then_some(joined),
        unchecked,
    }
}

/// Whether an MCP argument under `key` (lower-cased) is a command or
/// program text by its key.
fn mcp_command_key(key: &str) -> bool {
    matches!(
        key,
        "args"
            | "argv"
            | "cmd"
            | "command"
            | "code"
            | "script"
            | "shell"
            | "run"
            | "exec"
            | "bash"
            | "sh"
            | "cmdline"
            | "command_line"
            | "shell_command"
            | "program"
            | "executable"
            | "arguments"
            | "python"
            | "python_code"
            | "source"
            | "sql"
            | "query"
            | "eval"
    )
}

/// Code that starts a process, removes a tree or loads code at run time:
/// under any MCP key it keeps the no-rule ask.
const MCP_CODE_MARKERS: &[&str] = &[
    "child_process",
    "execSync",
    "spawnSync",
    "rmSync",
    "rmtree",
    "__import__",
    "os.system",
    "subprocess",
    "eval(",
    "Function(",
];

/// A destructive SQL statement shape in `text`, any case: `DROP TABLE`
/// (or `DATABASE`, `SCHEMA`, `INDEX`, `VIEW`, `USER`, `ROLE`), `TRUNCATE
/// TABLE` or a text that starts with `TRUNCATE`, `DELETE FROM`, a text
/// that starts with `DELETE <word>`, `ALTER TABLE` (or `DATABASE`, `USER`,
/// `ROLE`), `GRANT … TO`, and `UPDATE <x> SET` with no `WHERE`. Prose such
/// as `how to drop a table` is none.
fn sql_statement(text: &str) -> Option<&'static str> {
    let w: Vec<String> = text
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_uppercase)
        .collect();
    let next = |i: usize| w.get(i + 1).map(String::as_str).unwrap_or("");
    let first = w.first().map(String::as_str).unwrap_or("");
    if first == "TRUNCATE" {
        return Some("TRUNCATE");
    }
    if first == "DELETE" && w.len() > 1 {
        return Some("DELETE");
    }
    // Redis: the whole value.
    if matches!(first, "FLUSHALL" | "FLUSHDB")
        && w[1..]
            .iter()
            .all(|t| matches!(t.as_str(), "ASYNC" | "SYNC"))
    {
        return Some("FLUSH");
    }
    for (i, x) in w.iter().enumerate() {
        match x.as_str() {
            "DROP"
                if matches!(
                    next(i),
                    "TABLE"
                        | "DATABASE"
                        | "SCHEMA"
                        | "INDEX"
                        | "VIEW"
                        | "USER"
                        | "ROLE"
                        | "FUNCTION"
                        | "PROCEDURE"
                        | "TRIGGER"
                ) =>
            {
                return Some("DROP");
            }
            "TRUNCATE" if next(i) == "TABLE" => return Some("TRUNCATE"),
            "DELETE" if next(i) == "FROM" => return Some("DELETE FROM"),
            "ALTER" if matches!(next(i), "TABLE" | "DATABASE" | "USER" | "ROLE") => {
                return Some("ALTER");
            }
            "GRANT" if w[i + 1..].iter().any(|t| t == "TO") => return Some("GRANT"),
            "REVOKE" if w[i + 1..].iter().any(|t| t == "FROM") => return Some("REVOKE"),
            "COPY"
                if w[i + 1..]
                    .windows(2)
                    .any(|p| p[0] == "TO" && p[1] == "PROGRAM") =>
            {
                return Some("COPY TO PROGRAM");
            }
            "UPDATE"
                if w.get(i + 2).is_some_and(|t| t == "SET")
                    && !w[i..].iter().any(|t| t == "WHERE") =>
            {
                return Some("UPDATE without WHERE");
            }
            _ => {}
        }
    }
    None
}

/// The destructive word an MCP tool's name holds: the tool's part of
/// `<server>.<tool>` (the server's name is not read), split at `.`, `_`,
/// `-` and camelCase, lower-cased; a word matches a part that is it or
/// starts with it (`deleterepository`, `DELETEREPO`), never one inside a
/// part (`list_skills`). `dropdown` is not `drop`. `None` for none.
pub fn mcp_destructive_tool_word(summary: &str) -> Option<&'static str> {
    const WORDS: &[&str] = &[
        "delete",
        "destroy",
        "drop",
        "purge",
        "wipe",
        "truncate",
        "erase",
        "kill",
        "uninstall",
        "rmdir",
        "rm",
        "remove",
        "reset",
        "revoke",
        "force",
        "merge",
        "push",
        "publish",
        "deploy",
        "unlink",
        "trash",
        "terminate",
        "flush",
        "overwrite",
    ];
    let tool = summary.split_once('.').map_or(summary, |(_, t)| t);
    let mut parts: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for c in tool.chars() {
        if !c.is_alphanumeric() {
            parts.push(std::mem::take(&mut cur));
            prev_lower = false;
            continue;
        }
        if c.is_uppercase() && prev_lower {
            parts.push(std::mem::take(&mut cur));
        }
        prev_lower = c.is_lowercase() || c.is_ascii_digit();
        cur.extend(c.to_lowercase());
    }
    parts.push(cur);
    parts
        .iter()
        .filter(|p| !p.starts_with("dropdown"))
        .find_map(|p| WORDS.iter().find(|w| p.starts_with(*w)).copied())
}

/// What [`mcp_floor_inputs`] reads from an MCP call's arguments.
struct McpInputs {
    /// The floor checks: tool, input, and whether a bash check is of text
    /// (read as bash only for its operators).
    checks: Vec<(&'static str, Value, bool)>,
    /// Every string, object key and argument list as a shell line, with
    /// its key, lower-cased (`""` for an object key).
    lines: Vec<(String, String)>,
    /// Every string value in order, split into words, as one line; `None`
    /// past the caps. Read for destructive shapes only.
    joined: Option<String>,
    /// Arguments past the caps (too many, too deep, too long).
    unchecked: bool,
}

/// What the floor reads for a call: the target paths for edit and write,
/// the command and its words for bash, the input (or the URL from the
/// summary) for fetch; `Null` for every other tool.
fn floor_input(intent: &Intent, input: &Value) -> Value {
    match intent.kind {
        ToolKind::Edit | ToolKind::Write | ToolKind::Patch => {
            let paths: Vec<String> = intent
                .paths
                .iter()
                .map(|p| p.display().to_string())
                .collect();
            serde_json::json!({ "paths": paths })
        }
        ToolKind::Bash | ToolKind::Job | ToolKind::Test => {
            match input.get("command").and_then(Value::as_str) {
                Some(cmd) => {
                    let mut v = serde_json::json!({ "command": cmd, "argv": shell_words(cmd) });
                    // The call's folder: a relative target resolves from it.
                    // Without one in the input, the folder the call runs in
                    // (the session's shell folder, from the intent).
                    // A folder the model names is a move there, as `cd` is.
                    if let Some(cwd) = input.get("cwd").and_then(Value::as_str) {
                        v["cwd"] = Value::String(cwd.to_string());
                        v["moves"] = Value::Bool(true);
                    } else if let Some(cwd) = intent.paths.first() {
                        let cwd = cwd.canonicalize().unwrap_or_else(|_| cwd.clone());
                        v["cwd"] = Value::String(cwd.display().to_string());
                    }
                    v
                }
                None => Value::Null,
            }
        }
        ToolKind::Fetch => {
            if input.is_object() {
                input.clone()
            } else {
                let url = intent.summary.strip_prefix("fetch ").unwrap_or("");
                serde_json::json!({ "url": url })
            }
        }
        ToolKind::Search if input.is_object() => input.clone(),
        // The file it reads, or the folder it searches: a credential file
        // inside the workspace asks (`secret-read`).
        ToolKind::Read | ToolKind::Grep => {
            serde_json::json!({ "paths": intent.paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>() })
        }
        // The one path it names (the memory journal): the floor checks it is that.
        ToolKind::Remember => {
            serde_json::json!({ "paths": intent.paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>() })
        }
        _ => Value::Null,
    }
}

/// GovRun's data and config folders, and the folders under the temp
/// folder the harness writes and runs from (sensor and language-server
/// caches, the session sockets' short folder).
fn default_floor_homes() -> Vec<PathBuf> {
    let mut homes = Vec::new();
    for p in [
        govrun_core::paths::data_dir(),
        govrun_core::paths::config_dir(),
    ]
    .into_iter()
    .flatten()
    .chain(govrun_core::paths::harness_temp_dirs())
    {
        if !homes.contains(&p) {
            homes.push(p);
        }
    }
    homes
}

/// Each folder as given plus its canonical form (resolved once, here),
/// so a command naming either spelling (`/var/...` or `/private/var/...`,
/// a symlinked home) meets the floor.
fn with_canonical(homes: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for h in homes {
        let canon = h.canonicalize().ok();
        if !out.contains(&h) {
            out.push(h);
        }
        if let Some(c) = canon
            && !out.contains(&c)
        {
            out.push(c);
        }
    }
    out
}

/// The folder variables the floor may expand, as the process has them.
/// `TMPDIR` is one so `cat > $TMPDIR/x` is placed (and is the temp
/// folder) rather than unplaceable.
fn default_floor_vars() -> Vec<(String, PathBuf)> {
    ["XDG_DATA_HOME", "XDG_CONFIG_HOME", "GOVRUN_HOME", "TMPDIR"]
        .iter()
        .filter_map(|n| {
            let v = std::env::var_os(n).filter(|v| !v.is_empty())?;
            Some((n.to_string(), PathBuf::from(v)))
        })
        .collect()
}

/// A Windows path prefix as a path rule names it: a drive as `C:`, written
/// plainly or verbatim (`\\?\C:` is the same drive, as a canonical path
/// spells it); anything else as written.
fn prefix_text(p: std::path::PrefixComponent<'_>) -> String {
    use std::path::Prefix;
    match p.kind() {
        Prefix::Disk(d) | Prefix::VerbatimDisk(d) => format!("{}:", d as char),
        _ => p.as_os_str().to_string_lossy().into_owned(),
    }
}

/// `HOME`, else `USERPROFILE`.
fn default_user_home() -> Option<PathBuf> {
    ["HOME", "USERPROFILE"]
        .iter()
        .filter_map(std::env::var_os)
        .find(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// The engine id of the native harness, through the id parser so a
/// rename of the variant carries over.
pub fn native_engine() -> EngineId {
    EngineId::from_str("native").expect("the native harness has an engine id")
}

/// `path` without the `base` prefix, comparing components the way the
/// filesystem does: case-insensitively on macOS and Windows, exactly
/// elsewhere.
pub fn strip_prefix_fs(path: &Path, base: &Path) -> Option<PathBuf> {
    let fold = cfg!(any(windows, target_os = "macos"));
    let mut rest = path.components();
    for b in base.components() {
        let p = rest.next()?;
        let same = if fold {
            p.as_os_str().to_string_lossy().to_lowercase()
                == b.as_os_str().to_string_lossy().to_lowercase()
        } else {
            p == b
        };
        if !same {
            return None;
        }
    }
    Some(rest.as_path().to_path_buf())
}

/// `path` with `.` dropped and `..` folded lexically, so `./a` and `a`
/// count as one file. The tools hand over fence-resolved paths already;
/// this keeps the counter stable if one slips through unresolved.
pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// True when `path` or an ancestor holds a `.git` entry.
pub fn in_git(path: &Path) -> bool {
    path.ancestors().any(|a| a.join(".git").exists())
}

/// Lines added and removed, read from the one-line summaries govrun-tools
/// writes: edit `edit <path> (<n> replacement[s], -<R> +<A> lines)` and
/// write `wrote <path> (<N> lines, <B> bytes), created|overwrote`. The
/// gate test `line_delta_reads_the_real_tool_summaries` runs the real
/// tools and fails if that format changes.
pub fn line_delta(summary: &str) -> (u32, u32) {
    let words: Vec<&str> = summary
        .split(|c: char| c.is_whitespace() || c == '(' || c == ')' || c == ',')
        .filter(|w| !w.is_empty())
        .collect();
    for w in words.windows(2) {
        if let (Some(r), Some(a)) = (w[0].strip_prefix('-'), w[1].strip_prefix('+'))
            && let (Ok(r), Ok(a)) = (r.parse(), a.parse())
        {
            return (a, r);
        }
    }
    for w in words.windows(2) {
        if w[1] == "lines"
            && let Ok(n) = w[0].parse()
        {
            return (n, 0);
        }
    }
    (0, 0)
}

/// The port of the URL in a `fetch <url>` summary: explicit, else 80 for
/// http and 443 otherwise.
pub fn fetch_port(summary: &str) -> u16 {
    let url = summary.strip_prefix("fetch ").unwrap_or(summary).trim();
    let (scheme, rest) = url.split_once("://").unwrap_or(("https", url));
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    if let Some((host, port)) = authority.rsplit_once(':')
        && (!host.contains(':') || (host.starts_with('[') && host.ends_with(']')))
        && let Ok(p) = port.parse()
    {
        return p;
    }
    if scheme.eq_ignore_ascii_case("http") {
        80
    } else {
        443
    }
}

#[cfg(test)]
mod scope_tests {
    use super::parse_scope;
    use govrun_tools::ShapeClass::*;

    #[test]
    fn scope_validation_rejects_bad_forms() {
        let long = "a".repeat(201);
        for (class, text, want) in [
            (ForcePush, "", "cannot be empty"),
            (ForcePush, "origin main", "spaces or control"),
            (ForcePush, "origin/ma\tin", "spaces or control"),
            (ForcePush, long.as_str(), "at most 200"),
            (ForcePush, "main", "not remote/branch"),
            (ForcePush, "/main", "not remote/branch"),
            (ForcePush, "origin/", "not remote/branch"),
            (ForcePush, "origin/?", "not remote/branch"),
            (ForcePush, "git@host:o/main", "not remote/branch"),
            (Delete, "/etc/", "not a path inside"),
            (Delete, "src/../../etc", "not a path inside"),
            (Delete, "src/*", "not a path inside"),
            (Delete, "$HOME/x", "not a path inside"),
            (Delete, "./", "not a path inside"),
            (Delete, ".", "not a path inside"),
            (ForceDelete, "~/x", "not a path inside"),
            (WriteOutsideWorkspace, "tmp/out", "not an absolute path"),
            (WriteOutsideWorkspace, "/tmp/../etc", "not an absolute path"),
            (Amend, "main", "amend takes no target"),
            (Discard, "x", "asks every time"),
        ] {
            let e = parse_scope(class, text).unwrap_err();
            assert!(e.contains(want), "{class:?} {text}: {e}");
            assert!(!e.contains('\n'), "{e}");
        }
        for (class, text) in [
            (ForcePush, "origin/main"),
            (ForcePush, "up-stream.1/feat/x"),
            (Delete, "src/gen/"),
            (ForceDelete, "notes.txt"),
            (WriteOutsideWorkspace, "/tmp/out/"),
        ] {
            assert_eq!(parse_scope(class, text).as_deref(), Ok(text));
        }
    }
}
