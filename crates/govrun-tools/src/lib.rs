//! GovRun native harness tools: the action space. Each tool describes what a
//! call would do ([`Intent`], computed before running) and executes it inside
//! hard limits (workspace fence, size and time caps, command-shape
//! detection, egress allowlist). Governance is a separate layer.

pub mod checkpoint;
pub mod fence;
pub mod getfile;
pub mod images;
pub mod limits;
pub mod linediff;
pub mod notebook;
pub mod outline;
pub mod repair;
pub mod secrets;
pub mod shape;
pub mod spec;
pub mod tools;

use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use govrun_context::SpillStore;
use govrun_provider::ToolSpec;
use serde::{Deserialize, Serialize};

pub use fence::{Fence, FenceError};
/// The notation structured tool results are written in.
pub use govrun_toon as toon;
pub use limits::Limits;
pub use shape::{Shape, ShapeClass, Target};
pub use tools::todo::{TodoItem, TodoState};

/// The eight tools, in the order the model sees them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolKind {
    Read,
    Edit,
    Write,
    Patch,
    Glob,
    Grep,
    Bash,
    Fetch,
    Todo,
    Job,
    Lsp,
    Test,
    /// A tool an MCP server offers (`mcp__<server>__<tool>`). Not in
    /// [`ToolKind::ALL`], which lists the built-in tools.
    Mcp,
    /// Web search (`search`), offered when the user config leaves it on.
    /// Not in [`ToolKind::ALL`]: a session may lack it.
    Search,
    /// A question to the session's decision model (`decide`), offered
    /// while one is picked. No side effect. Not in [`ToolKind::ALL`].
    Decide,
    /// A question to the user (`ask_user`): shown in the pane, answered
    /// by the user. No side effect. Not in [`ToolKind::ALL`].
    AskUser,
    /// One fact about the repository the agent saves (`remember`) to the
    /// memory journal. Not in [`ToolKind::ALL`].
    Remember,
}

impl ToolKind {
    pub const ALL: [ToolKind; 12] = [
        Self::Read,
        Self::Edit,
        Self::Write,
        Self::Patch,
        Self::Glob,
        Self::Grep,
        Self::Bash,
        Self::Fetch,
        Self::Todo,
        Self::Job,
        Self::Lsp,
        Self::Test,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Edit => "edit",
            Self::Write => "write",
            Self::Patch => "patch",
            Self::Glob => "glob",
            Self::Grep => "grep",
            Self::Bash => "bash",
            Self::Fetch => "fetch",
            Self::Todo => "todo",
            Self::Job => "job",
            Self::Lsp => "lsp",
            Self::Test => "test",
            Self::Mcp => "mcp",
            Self::Search => "search",
            Self::Decide => "decide",
            Self::AskUser => "ask_user",
            Self::Remember => "remember",
        }
    }
}

/// A tool call from the model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub input: serde_json::Value,
}

/// What a tool run produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutcome {
    /// What the model sees (before ledger capping).
    pub text: String,
    /// One line for the pane and the audit.
    pub summary: String,
    /// Files changed (edit and write only).
    pub files_touched: Vec<PathBuf>,
    pub bytes: usize,
    pub duration: Duration,
    /// Secrets removed from `text`.
    pub redactions: u32,
    /// Bash only.
    pub shape: Option<Shape>,
    /// Fetch only: the redirect hops followed, host and port, in order.
    pub redirects: Vec<(String, u16)>,
    /// Edit and write only: the change as the pane shows it (its diff and
    /// checkpoint).
    pub change: Option<FileChange>,
    /// Read only: the file was an image and the model takes images.
    pub image: Option<images::ToolImage>,
}

/// Diff lines a change carries for the pane; the rest are counted.
pub const CHANGE_DIFF_MAX: usize = 1000;

/// One file the edit or write tool changed, as the pane's row shows it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FileChange {
    /// The file as the transcript names it.
    pub path: String,
    /// The diff lines (`@@ line N`, `-old`, `+new`), at most
    /// [`CHANGE_DIFF_MAX`]; empty when `note` says why.
    #[serde(default)]
    pub diff: Vec<String>,
    /// Diff lines past [`CHANGE_DIFF_MAX`], not carried.
    #[serde(default)]
    pub omitted: usize,
    /// `binary file changed` or `diff too large`, else empty.
    #[serde(default)]
    pub note: String,
    /// The checkpoint the pre-image went to, when kept.
    #[serde(default)]
    pub checkpoint: Option<u32>,
    /// Why there is no checkpoint (`no checkpoint (cap)`), else empty.
    #[serde(default)]
    pub kept_note: String,
}

/// `lines` with secrets redacted over the joined text, so a secret that
/// spans lines (a PEM private key's body) goes whole, then split again.
/// What the pane, attached screens and `/copy` see.
pub fn redact_diff(lines: &[String]) -> Vec<String> {
    if lines.is_empty() {
        return Vec::new();
    }
    let (joined, _) = secrets::redact(&lines.join("\n"));
    joined.split('\n').map(str::to_string).collect()
}

/// The largest file the edit and write tools change: the session's
/// per-file checkpoint cap, else the default.
pub(crate) fn file_cap(fence: &Fence) -> u64 {
    fence
        .checkpoints()
        .map_or(checkpoint::CHECKPOINT_FILE_CAP, |c| c.file_cap())
}

/// The refusal of a change to a file too big to checkpoint.
pub(crate) fn too_large(shown: &str, len: u64, cap: u64) -> ToolError {
    let mib = |n: u64| n.div_ceil(1024 * 1024);
    ToolError::Unavailable(format!(
        "{shown} is {} MiB, over the {} MiB checkpoint cap, so the change could not be undone · not changed. \
         To change it anyway, copy it first (a backup the agent can restore from), \
         or raise [checkpoints] max_file_mib in your user config",
        mib(len),
        mib(cap)
    ))
}

/// The bytes an existing file holds before a tool changes it, read within
/// the per-file cap. With checkpoints on, a file over the cap or one that
/// cannot be read is refused before anything touches it; without them
/// `Ok(None)` (the change goes ahead with no diff).
pub(crate) fn read_before(
    fence: &Fence,
    path: &std::path::Path,
    shown: &str,
) -> Result<Option<Vec<u8>>, ToolError> {
    let keeping = fence.checkpoints().is_some();
    let cap = file_cap(fence);
    let read = std::fs::metadata(path).and_then(|m| {
        if m.len() > cap {
            Ok(Err(m.len()))
        } else {
            std::fs::read(path).map(Ok)
        }
    });
    match read {
        Ok(Ok(bytes)) => Ok(Some(bytes)),
        Ok(Err(len)) if keeping => Err(too_large(shown, len, cap)),
        Err(e) if keeping => Err(ToolError::Unavailable(format!(
            "{shown} cannot be read ({e}), so its checkpoint could not be kept · not changed. \
             Make it readable, or copy it first"
        ))),
        _ => Ok(None),
    }
}

/// Before a tool writes `path`: keeps its pre-image as a checkpoint (when
/// the session keeps them) and computes the row's diff. A change whose
/// pre-image cannot be kept for want of room (the current turn's own
/// checkpoints fill the budget) is refused before anything is written.
pub(crate) fn prepare_change(
    fence: &Fence,
    path: &std::path::Path,
    shown: &str,
    before: Option<&[u8]>,
    after: &[u8],
) -> Result<FileChange, ToolError> {
    prepare_change_in(fence, path, shown, before, Some(after), None)
}

/// [`prepare_change`] for one file of a change kept as a checkpoint group
/// (`group`, see [`checkpoint::Checkpoints::keep_in`]); `after: None`
/// removes the file.
pub(crate) fn prepare_change_in(
    fence: &Fence,
    path: &std::path::Path,
    shown: &str,
    before: Option<&[u8]>,
    after: Option<&[u8]>,
    group: Option<&mut Option<u32>>,
) -> Result<FileChange, ToolError> {
    let mut c = FileChange {
        path: shown.to_string(),
        ..FileChange::default()
    };
    match linediff::diff_bytes(before, after.unwrap_or_default()) {
        linediff::LineDiff::Lines(l, omitted) => {
            c.diff = redact_diff(&l);
            c.omitted = omitted;
        }
        linediff::LineDiff::Binary => c.note = "binary file changed".to_string(),
        linediff::LineDiff::TooLarge => c.note = "diff too large".to_string(),
    }
    if let Some(store) = fence.checkpoints() {
        let kept = match (group, after) {
            (Some(g), _) => store.keep_in(path, shown, before, after, g),
            (None, Some(a)) => store.keep(path, shown, before, a),
            (None, None) => store.keep_in(path, shown, before, None, &mut None),
        };
        match kept {
            checkpoint::Kept::At(n) => c.checkpoint = Some(n),
            checkpoint::Kept::Cap => {
                return Err(ToolError::Unavailable(format!(
                    "{shown}: not changed · this turn's own checkpoints fill the {} MiB budget, \
                     so the change could not be undone. Ask for it in the next turn",
                    store.cap() / (1024 * 1024)
                )));
            }
            checkpoint::Kept::Elsewhere => {
                c.kept_note = "no checkpoint (another process)".to_string()
            }
            checkpoint::Kept::Failed(why) => {
                return Err(ToolError::Unavailable(format!(
                    "{shown}: checkpoint could not be saved: {why}; nothing was changed"
                )));
            }
        }
        if let Some(note) = store.take_evict_note() {
            if c.kept_note.is_empty() {
                c.kept_note = note;
            } else {
                c.kept_note = format!("{} · {note}", c.kept_note);
            }
        }
    }
    Ok(c)
}

/// The write `prepare_change` kept a checkpoint for did not happen.
pub(crate) fn unkeep(fence: &Fence, change: &FileChange) {
    if let (Some(store), Some(n)) = (fence.checkpoints(), change.checkpoint) {
        store.drop_entry(n);
    }
}

impl ToolOutcome {
    pub(crate) fn new(text: String, summary: String) -> Self {
        Self {
            bytes: text.len(),
            text,
            summary,
            files_touched: Vec::new(),
            duration: Duration::ZERO,
            redactions: 0,
            shape: None,
            redirects: Vec::new(),
            change: None,
            image: None,
        }
    }
}

/// What a call would do, computed before execution for the gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Intent {
    pub kind: ToolKind,
    /// Resolved targets.
    pub paths: Vec<PathBuf>,
    pub writes: bool,
    /// Host for fetch.
    pub network: Option<String>,
    /// Bash only.
    pub shape: Option<Shape>,
    pub summary: String,
}

impl Intent {
    /// For an MCP call, its server and tool: the summary of an
    /// [`ToolKind::Mcp`] intent is exactly `<server>.<tool>` (server names
    /// hold no `.`), written by the MCP tool and nothing else.
    pub fn mcp_target(&self) -> Option<(&str, &str)> {
        if self.kind != ToolKind::Mcp {
            return None;
        }
        self.summary.split_once('.')
    }
}

/// Tools that come and go while the toolbox lives (an MCP server's tools
/// appear once it started). Asked on every request for its specs.
pub trait ToolSource: Send + Sync {
    fn specs(&self) -> Vec<ToolSpec>;
    fn tool(&self, name: &str) -> Option<Arc<dyn Tool>>;
}

/// A closest line offered when an edit's `old` text is not found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub line: usize,
    pub text: String,
}

fn render_candidates(c: &[Candidate]) -> String {
    if c.is_empty() {
        return String::new();
    }
    let rows: Vec<String> = c
        .iter()
        .map(|c| format!("L{}: {}", c.line, c.text))
        .collect();
    format!("; closest lines: {}", rows.join(" | "))
}

#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    #[error(transparent)]
    Fence(#[from] FenceError),
    #[error("not found: {0}")]
    NotFound(PathBuf),
    #[error("old text matches {matches} times; add context or set all")]
    Ambiguous { matches: usize },
    #[error("old text not found{}", render_candidates(.closest))]
    NoMatch { closest: Vec<Candidate> },
    #[error("timed out")]
    Timeout,
    #[error("too large: {bytes} bytes (cap {cap})")]
    TooLarge { bytes: usize, cap: usize },
    #[error("egress denied: {0}")]
    EgressDenied(String),
    #[error("bad input: {0}")]
    BadInput(String),
    #[error("io: {0}")]
    Io(#[from] io::Error),
    #[error("http: {0}")]
    Http(String),
    /// The tool cannot work as configured (a search key not set).
    #[error("{0}")]
    Unavailable(String),
}

/// What a fetch needs before it may run, beyond the gate's verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebNeed {
    /// Nothing: an allowlisted or granted host, not a fetch, or an
    /// address the run refuses anyway.
    Ready,
    /// A new public site, let through by `[web] fetch = "allow"`.
    Open { host: String },
    /// A new public site: the user is asked whether it may be fetched
    /// this session.
    Ask { host: String },
    /// A new public site, from an agent that may not ask (a subagent).
    Refused { host: String },
    /// A new public site with `[web] fetch = "deny"`: refused, no ask.
    Denied { host: String },
}

/// What a running tool may use.
pub struct ToolCx<'a> {
    pub fence: &'a Fence,
    pub limits: &'a Limits,
    pub spill: &'a (dyn SpillStore + Sync),
    pub cwd: PathBuf,
    pub env_allow: Vec<String>,
    /// Variables bash sets in its cleared environment, whatever the
    /// parent's environment holds (the safety floor's `GOVRUN_CHILD_*`).
    pub env_set: Vec<(String, String)>,
    /// The intent computed before the run; when present, the run must act on
    /// exactly the paths it names.
    pub intent: Option<&'a Intent>,
    /// Takes the latest line of output while a call runs (bash): already
    /// redacted and free of control characters.
    pub live: Option<&'a (dyn Fn(&str) + Sync)>,
}

impl ToolCx<'_> {
    /// Refuses a path the intent did not name (the filesystem changed between
    /// the intent and the run).
    pub fn check(&self, path: &std::path::Path) -> Result<(), ToolError> {
        match self.intent {
            Some(i) if !i.paths.iter().any(|p| p == path) => {
                Err(FenceError::Changed(path.to_path_buf()).into())
            }
            _ => Ok(()),
        }
    }
}

#[async_trait]
pub trait Tool: Send + Sync {
    fn spec(&self) -> ToolSpec;
    fn intent(&self, call: &ToolCall, fence: &Fence) -> Result<Intent, ToolError>;
    async fn run(&self, call: &ToolCall, cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError>;
}

/// Parses a call's input into a tool's input struct.
pub(crate) fn parse<T: serde::de::DeserializeOwned>(call: &ToolCall) -> Result<T, ToolError> {
    serde_json::from_value(call.input.clone()).map_err(|e| ToolError::BadInput(e.to_string()))
}

/// The registry of tools one agent may use.
#[derive(Clone)]
pub struct Toolbox {
    tools: Vec<Arc<dyn Tool>>,
    limits: Arc<Limits>,
    fence: Arc<Fence>,
    spill: Arc<dyn SpillStore + Send + Sync>,
    todos: Arc<Mutex<Vec<TodoItem>>>,
    cwd: PathBuf,
    env_allow: Vec<String>,
    env_set: Vec<(String, String)>,
    sources: Vec<Arc<dyn ToolSource>>,
    /// Whether this agent may ask the user to allow a new site (false for
    /// subagents and children).
    web_ask: bool,
    /// `[web] fetch = "deny"`: a site not on the user's `[egress] allow`
    /// is refused without an ask.
    web_deny: bool,
    /// Where `search` sends queries (`api.duckduckgo.com, …`), when on.
    search_hosts: Option<String>,
    /// One-time notes already shown this session (shared by clones).
    shown: Arc<Mutex<Vec<String>>>,
    /// How `read` treats image files (shared by clones).
    images: images::ImageReads,
    /// The session's jobs (shared by clones).
    jobs: tools::job::Jobs,
    /// The command the brief names for a whole test run (shared).
    test_command: tools::test::Configured,
    /// Calls the user answered `y` to on a `harness-config` floor ask,
    /// each a `govrun` setup command alone: run once with the session
    /// marker set to [`govrun_core::ext::SESSION_ASKED`] (shared).
    asked_config: Arc<Mutex<Vec<String>>>,
}

impl Toolbox {
    /// All eight tools. Extra roots from `limits` are added to the fence.
    pub fn new(limits: Limits, fence: Fence, spill: Arc<dyn SpillStore + Send + Sync>) -> Self {
        let fence = fence.with_extra_roots(&limits.extra_roots);
        let todos = Arc::new(Mutex::new(Vec::new()));
        let limits = Arc::new(limits);
        let l = &limits;
        let image_reads = images::ImageReads::default();
        let jobs = tools::job::Jobs::default();
        let test_command = tools::test::Configured::default();
        let tools: Vec<Arc<dyn Tool>> = vec![
            Arc::new(tools::read::ReadTool::new(l.clone()).with_images(image_reads.clone())),
            Arc::new(tools::edit::EditTool::new(l.clone())),
            Arc::new(tools::write::WriteTool::new(l.clone())),
            Arc::new(tools::patch::PatchTool::new(l.clone())),
            Arc::new(tools::glob::GlobTool::new(l.clone())),
            Arc::new(tools::grep::GrepTool::new(l.clone())),
            Arc::new(tools::bash::BashTool::new(l.clone())),
            Arc::new(tools::fetch::FetchTool::new(l.clone())),
            Arc::new(tools::todo::TodoTool::new(l.clone(), todos.clone())),
            Arc::new(tools::job::JobTool::new(l.clone(), jobs.clone())),
            Arc::new(tools::lsp::LspTool::new(l.clone())),
            Arc::new(tools::test::TestTool::new(l.clone(), test_command.clone())),
        ];
        Self {
            tools,
            cwd: fence.workspace().to_path_buf(),
            limits,
            fence: Arc::new(fence),
            spill,
            todos,
            env_allow: Vec::new(),
            env_set: Vec::new(),
            sources: Vec::new(),
            web_ask: true,
            web_deny: false,
            search_hosts: None,
            shown: Arc::new(Mutex::new(Vec::new())),
            images: image_reads,
            jobs,
            test_command,
            asked_config: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Sets the command `test` runs when the call names none (the brief's).
    pub fn set_test_command(&self, command: Option<String>) {
        if let Ok(mut c) = self.test_command.lock() {
            *c = command;
        }
    }

    /// `input` of a `test` call with the command it would run filled in
    /// (and its filter folded into it), so the gate judges that command;
    /// any other call's input as it is.
    pub fn prepared_input(&self, name: &str, input: &serde_json::Value) -> serde_json::Value {
        if name != ToolKind::Test.name() {
            return input.clone();
        }
        tools::test::prepared(input, &self.test_command, self.fence.workspace())
    }

    /// The session's jobs (`/jobs`, the session's end).
    pub fn jobs(&self) -> &tools::job::Jobs {
        &self.jobs
    }

    /// This toolbox with `jobs` as its jobs (a rebuilt agent keeps the
    /// session's).
    pub fn with_jobs(mut self, jobs: tools::job::Jobs) -> Self {
        let tool: Arc<dyn Tool> =
            Arc::new(tools::job::JobTool::new(self.limits.clone(), jobs.clone()));
        if let Some(t) = self.tools.iter_mut().find(|t| t.spec().name == "job") {
            *t = tool;
        }
        self.jobs = jobs;
        self
    }

    /// How `read` treats image files: the agent sets it for its model.
    pub fn image_reads(&self) -> &images::ImageReads {
        &self.images
    }

    /// Adds the web search tool; `hosts` names where queries go, for the
    /// session's one-time line.
    pub fn with_search(mut self, tool: tools::search::SearchTool) -> Self {
        self.search_hosts = Some(tool.hosts().join(", "));
        self.with_tool(Arc::new(tool))
    }

    /// Where `search` sends queries, when this toolbox has it.
    pub fn search_hosts(&self) -> Option<&str> {
        self.search_hosts.as_deref()
    }

    /// Whether this agent may ask the user to allow a new site.
    pub fn with_web_ask(mut self, on: bool) -> Self {
        self.web_ask = on;
        self
    }

    /// Whether a new site is refused outright (`[web] fetch = "deny"`).
    pub fn with_web_deny(mut self, on: bool) -> Self {
        self.web_deny = on;
        self
    }

    /// This toolbox with `web` as its fence's site grants.
    pub fn with_web_grants(mut self, web: fence::WebGrants) -> Self {
        let f = (*self.fence).clone().with_web_grants(web);
        self.fence = Arc::new(f);
        self
    }

    /// True the first time `key` is asked about in this session (clones
    /// share the answer), so a one-time note shows once.
    pub fn first_time(&self, key: &str) -> bool {
        let mut shown = self.shown.lock().unwrap_or_else(|e| e.into_inner());
        if shown.iter().any(|k| k == key) {
            return false;
        }
        shown.push(key.to_string());
        true
    }

    /// What a fetch with `intent` needs before it runs (see [`WebNeed`]).
    pub fn web_need(&self, intent: &Intent) -> WebNeed {
        if intent.kind != ToolKind::Fetch {
            return WebNeed::Ready;
        }
        let Some(host) = intent.network.as_deref() else {
            return WebNeed::Ready;
        };
        let web = self.fence.web();
        // The user's list or a grant: ready. A host only on the
        // repository's list is a new site like any other.
        if tools::fetch::host_allowed(host, &self.limits.user_allow) || web.granted(host) {
            return WebNeed::Ready;
        }
        // An address the run refuses whatever the answer: nothing to ask.
        let local_name = host == "localhost" || host.ends_with(".localhost");
        let private_ip = host
            .parse::<std::net::IpAddr>()
            .is_ok_and(tools::fetch::is_private);
        if local_name || private_ip {
            return WebNeed::Ready;
        }
        let host = host.to_string();
        if web.is_open() {
            WebNeed::Open { host }
        } else if self.web_deny {
            WebNeed::Denied { host }
        } else if self.web_ask {
            WebNeed::Ask { host }
        } else {
            WebNeed::Refused { host }
        }
    }

    /// Adds a source of tools that may change (MCP servers). A built-in
    /// tool's name always wins over a source's.
    pub fn with_source(mut self, source: Arc<dyn ToolSource>) -> Self {
        self.sources.push(source);
        self
    }

    /// Extra environment variable names bash may pass through (secret-shaped
    /// names are still dropped).
    /// The extra environment names children may receive.
    pub fn env_allow(&self) -> &[String] {
        &self.env_allow
    }

    pub fn with_env_allow(mut self, names: Vec<String>) -> Self {
        self.env_allow = names;
        self
    }

    /// Variables bash always sets (replacing any inherited value).
    pub fn env_set(&self) -> &[(String, String)] {
        &self.env_set
    }

    /// Sets the variables bash always sets.
    pub fn with_env_set(mut self, vars: Vec<(String, String)>) -> Self {
        self.env_set = vars;
        self
    }

    /// Marks call `id` as answered `y` on its `harness-config` floor ask:
    /// its next run sets the session marker to
    /// [`govrun_core::ext::SESSION_ASKED`], once.
    pub fn mark_asked_config(&self, id: &str) {
        if let Ok(mut l) = self.asked_config.lock() {
            l.push(id.to_string());
        }
    }

    /// The variables bash sets for call `id`: the session's, plus the
    /// asked marker when the call was marked (taken once).
    fn env_for(&self, id: &str) -> Vec<(String, String)> {
        let mut vars = self.env_set.clone();
        let asked = self.asked_config.lock().is_ok_and(|mut l| {
            let at = l.iter().position(|x| x == id);
            at.map(|i| l.remove(i)).is_some()
        });
        if asked {
            vars.push((
                govrun_core::ext::SESSION_MARKER.to_string(),
                govrun_core::ext::SESSION_ASKED.to_string(),
            ));
        }
        vars
    }

    /// Adds a tool, or replaces the one with the same name (for plugins and
    /// tests).
    pub fn with_tool(mut self, tool: Arc<dyn Tool>) -> Self {
        let name = tool.spec().name;
        self.tools.retain(|t| t.spec().name != name);
        self.tools.push(tool);
        self
    }

    /// A copy limited to the named tools (for subagents). The todo list is
    /// shared, and so are the site grants; a subagent never asks the user
    /// to allow a new site.
    pub fn with_allowlist(&self, names: &[&str]) -> Self {
        let mut t = self.clone();
        t.web_ask = false;
        t.tools
            .retain(|tool| names.contains(&tool.spec().name.as_str()));
        // Sources (MCP servers) are the parent's alone.
        t.sources.clear();
        t
    }

    pub fn fence(&self) -> &Fence {
        &self.fence
    }

    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    pub fn specs(&self) -> Vec<ToolSpec> {
        let mut specs: Vec<ToolSpec> = self.tools.iter().map(|t| t.spec()).collect();
        for s in &self.sources {
            for spec in s.specs() {
                if !specs.iter().any(|x| x.name == spec.name) {
                    specs.push(spec);
                }
            }
        }
        specs
    }

    pub fn names(&self) -> Vec<String> {
        self.specs().into_iter().map(|s| s.name).collect()
    }

    /// A built-in tool by name, else a source's.
    fn any_tool(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools
            .iter()
            .find(|t| t.spec().name == name)
            .cloned()
            .or_else(|| self.sources.iter().find_map(|s| s.tool(name)))
    }

    pub fn get(&self, name: &str) -> Option<&dyn Tool> {
        self.tools
            .iter()
            .find(|t| t.spec().name == name)
            .map(|t| t.as_ref())
    }

    /// The current todo list, for the pane.
    pub fn todos(&self) -> Vec<TodoItem> {
        self.todos.lock().map(|t| t.clone()).unwrap_or_default()
    }

    fn tool(&self, name: &str) -> Result<Arc<dyn Tool>, ToolError> {
        self.any_tool(name)
            .ok_or_else(|| ToolError::BadInput(format!("unknown tool: {name}")))
    }

    pub fn intent(&self, call: &ToolCall) -> Result<Intent, ToolError> {
        self.tool(&call.name)?.intent(call, &self.fence)
    }

    /// The intent the gate sees for a call whose own intent the fence
    /// refused: the tool's kind and the path it named, unfenced (the
    /// fence's own path when it gave one, else the input's `path` joined to
    /// the workspace). So the floor still judges it and the audit still
    /// records it. `None` for an unknown tool or an error that is not the
    /// fence's (a bad input is answered as before).
    pub fn refused_intent(&self, call: &ToolCall, err: &ToolError) -> Option<Intent> {
        if !matches!(err, ToolError::Fence(_)) {
            return None;
        }
        let kind = ToolKind::ALL.into_iter().find(|k| k.name() == call.name)?;
        let named = || {
            let p = call.input.get("path").and_then(|v| v.as_str())?;
            let p = PathBuf::from(p);
            Some(if p.is_absolute() {
                p
            } else {
                self.fence.workspace().join(p)
            })
        };
        let path = match err {
            ToolError::Fence(f) => f.path().map(|p| p.to_path_buf()),
            _ => None,
        }
        .or_else(named);
        let summary = match &path {
            Some(p) => format!("{} {}", kind.name(), p.display()),
            None => kind.name().to_string(),
        };
        Some(Intent {
            kind,
            paths: path.into_iter().collect(),
            writes: matches!(kind, ToolKind::Edit | ToolKind::Write | ToolKind::Patch),
            network: None,
            shape: None,
            summary,
        })
    }

    /// Computes the intent and runs the call against it; secrets are
    /// redacted from the text and summary.
    pub async fn run(&self, call: &ToolCall) -> Result<ToolOutcome, ToolError> {
        let intent = self.intent(call)?;
        self.run_with_intent(call, &intent).await
    }

    /// Runs a call whose intent the gate already saw. The run acts only on
    /// the paths that intent resolved.
    pub async fn run_with_intent(
        &self,
        call: &ToolCall,
        intent: &Intent,
    ) -> Result<ToolOutcome, ToolError> {
        self.run_with_intent_live(call, intent, None).await
    }

    /// [`Toolbox::run_with_intent`] with a sink for the call's latest
    /// output line while it runs (redacted before it leaves the tool).
    pub async fn run_with_intent_live(
        &self,
        call: &ToolCall,
        intent: &Intent,
        live: Option<&(dyn Fn(&str) + Sync)>,
    ) -> Result<ToolOutcome, ToolError> {
        let tool = self.tool(&call.name)?;
        let cx = ToolCx {
            fence: &self.fence,
            limits: &self.limits,
            spill: self.spill.as_ref(),
            cwd: self.cwd.clone(),
            env_allow: self.env_allow.clone(),
            env_set: self.env_for(&call.id),
            intent: Some(intent),
            live,
        };
        let started = Instant::now();
        let mut out = tool.run(call, &cx).await?;
        let (text, n) = secrets::redact(&out.text);
        let (summary, _) = secrets::redact(&out.summary);
        out.text = text;
        out.summary = summary;
        out.redactions += n;
        out.bytes = out.text.len();
        out.duration = started.elapsed();
        Ok(out)
    }
}
