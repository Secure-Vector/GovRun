//! The view's state and input handling.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use crossterm::event::{
    Event as TermEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use govrun_core::EventKind;
use govrun_engines::{Detected, LaunchRequest};
use govrun_observer::Observer;
use uuid::Uuid;

use crate::git::{GitWatch, SystemGit};
use crate::hit::{FooterKey, HitMap, Target};
use crate::keys::{MouseEncoding, is_back_key, key_to_bytes, mouse_to_bytes, paste_to_bytes};
use crate::layout::{self as layout_mod, Inspector, LayoutOpts, MAX_PANES, WATCH_ROWS};
use crate::model::{self, RAIL_CAP, TaskState, ViewTask};
use crate::owned::{OwnedPty, lock};
use crate::theme::{Depth, Palette};
use crate::{HOSTED_ENV, HOSTED_HINT_ENV, LaunchSpec, Opened, ViewContext};

/// How long a finishing task's waiter may take to post queued app events.
const FINISH_FLUSH: Duration = Duration::from_secs(2);
/// Rows one wheel notch scrolls the rail, the watch feed or a pane.
const WHEEL_ROWS: usize = 3;
/// The form's fields: engine, model, prompt, name.
pub const FORM_FIELDS: usize = 4;

/// One engine choice in the form.
#[derive(Debug, Clone)]
pub enum Choice {
    /// govrun's own native harness (not in this binary yet).
    Native,
    /// A detected launched harness.
    Engine(Detected),
    /// Picks the engine from the model.
    Auto,
}

impl Choice {
    /// The chip's id (`govrun`, `claude-code`, `auto`), as config and the
    /// CLI name it; [`Choice::display`] is what the form shows.
    #[cfg(test)]
    pub fn label(&self) -> &'static str {
        match self {
            Choice::Native => govrun_core::EngineId::Native.as_str(),
            Choice::Engine(d) => d.id.as_str(),
            Choice::Auto => "auto",
        }
    }

    /// The chip's word on the form: the engine's product name (`GovRun
    /// harness`, `Claude Code`, `Auto`); the ids stay for config and the
    /// CLI.
    pub fn display(&self) -> &'static str {
        match self {
            Choice::Native => crate::render::engine_tab_word(govrun_core::EngineId::Native),
            Choice::Engine(d) => crate::render::engine_tab_word(d.id),
            Choice::Auto => govrun_tui::AUTO_WORD,
        }
    }
}

/// The new-agent form.
pub struct Form {
    /// Detected engines.
    pub engines: Vec<Detected>,
    /// The engine chips: the native harness, the detected harnesses in
    /// [`govrun_core::EngineId::ORDER`], then `auto`.
    pub choices: Vec<Choice>,
    /// The chosen chip; the native harness when the form opens.
    pub engine_idx: usize,
    pub model: String,
    pub prompt: String,
    /// The agent's name; empty takes the default.
    pub name: String,
    /// 0 engine, 1 model, 2 prompt, 3 name.
    pub field: usize,
    /// What the workspace says it already uses (`.claude` first, then
    /// `CLAUDE.md`, `.codex`, `AGENTS.md`), read once when the form
    /// opens: the `found …` chip beside that engine. With both a Claude
    /// and a Codex marker only the first found gets the chip.
    pub repo_marker: Option<(govrun_core::EngineId, &'static str)>,
    pub error: Option<String>,
    /// Where the agent starts: in a tile here (false), or in a new
    /// terminal window of its own (Ctrl-T toggles).
    pub window: bool,
}

impl Form {
    pub fn new(engines: Vec<Detected>) -> Form {
        let mut sorted = engines.clone();
        sorted.sort_by_key(|d| d.id.rank());
        let choices = std::iter::once(Choice::Native)
            .chain(
                sorted
                    .into_iter()
                    .filter(|d| d.id != govrun_core::EngineId::Native)
                    .map(Choice::Engine),
            )
            .chain(std::iter::once(Choice::Auto))
            .collect();
        Form {
            engines,
            choices,
            engine_idx: 0,
            model: String::new(),
            prompt: String::new(),
            name: String::new(),
            // Focus starts on the engine row; typing goes on to the model.
            field: 0,
            repo_marker: None,
            error: None,
            window: false,
        }
    }

    /// The name the agent gets when the name field is left empty, as the
    /// form shows it while the prompt is typed: the prompt's first four
    /// words, else the directory `cwd` names (the CLI's rule), made
    /// unique among `taken`.
    pub fn default_name<'a>(
        &self,
        cwd: &std::path::Path,
        taken: impl Iterator<Item = &'a str>,
    ) -> String {
        let base = govrun_core::default_agent_name(
            Some(self.prompt.trim()).filter(|p| !p.is_empty()),
            &cwd.display().to_string(),
        );
        unique_name(&base, taken)
    }

    /// The name the agent is launched with: the name field when filled,
    /// else [`Form::default_name`].
    pub fn launch_name<'a>(
        &self,
        cwd: &std::path::Path,
        taken: impl Iterator<Item = &'a str>,
    ) -> String {
        govrun_core::given_agent_name(Some(&self.name))
            .unwrap_or_else(|| self.default_name(cwd, taken))
    }

    fn text(&mut self) -> Option<&mut String> {
        match self.field {
            1 => Some(&mut self.model),
            2 => Some(&mut self.prompt),
            3 => Some(&mut self.name),
            _ => None,
        }
    }

    /// True when the form has an engine row to choose from: more than
    /// the native harness alone (the other engines are on).
    pub fn engine_row(&self) -> bool {
        self.choices.len() > 1
    }

    /// The first field the cursor lands on: the engine row, or the model
    /// field when there is no engine to choose.
    pub fn first_field(&self) -> usize {
        usize::from(!self.engine_row())
    }

    /// The next field after `field` (Tab), or the previous one (Shift-Tab),
    /// skipping the engine row when there is none.
    fn step_field(&mut self, forward: bool) {
        let first = self.first_field();
        let n = FORM_FIELDS - first;
        let at = self.field.saturating_sub(first);
        let next = if forward {
            (at + 1) % n
        } else {
            (at + n - 1) % n
        };
        self.field = first + next;
    }

    fn cycle_engine(&mut self, forward: bool) {
        let n = self.choices.len();
        self.engine_idx = if forward {
            (self.engine_idx + 1) % n
        } else {
            (self.engine_idx + n - 1) % n
        };
    }

    /// The chosen chip.
    pub fn choice(&self) -> &Choice {
        &self.choices[self.engine_idx.min(self.choices.len() - 1)]
    }

    /// The engine to launch, or why there is none. With `auto`, the
    /// engine the model's prefix names (see [`model_engine`]) when it is
    /// detected, else the first detected engine that supports the model.
    fn choose(&self) -> Result<Detected, String> {
        if matches!(self.choice(), Choice::Native) {
            // govrun runs itself: the launch builder puts the govrun
            // binary in argv, so no path is needed here.
            return Ok(Detected {
                id: govrun_core::EngineId::Native,
                path: std::path::PathBuf::new(),
                version: None,
            });
        }
        let model = self.model.trim();
        if model.is_empty() {
            return Err("enter a model, e.g. claude".to_string());
        }
        match self.choice() {
            Choice::Engine(d) => Ok(d.clone()),
            _ => model_engine(model)
                .and_then(|id| self.engines.iter().find(|d| d.id == id).cloned())
                .or_else(|| govrun_engines::pick(&self.engines, model))
                .ok_or_else(|| format!("no detected engine supports model '{model}'")),
        }
    }

    /// The line under the model field: `engine auto → opencode` when auto
    /// picks from the model, or a warning (`true`) when the chosen engine
    /// contradicts the model's prefix. Enter still launches either way.
    pub fn engine_note(&self) -> Option<(String, bool)> {
        let model = self.model.trim();
        if model.is_empty() {
            return None;
        }
        let chosen = match self.choice() {
            Choice::Native => return None,
            Choice::Auto => {
                return self.choose().ok().map(|d| {
                    (
                        format!("engine auto → {}", govrun_tui::engine_name(d.id)),
                        false,
                    )
                });
            }
            Choice::Engine(d) => d.id,
        };
        let looks = model_engine(model)?;
        (looks != chosen).then(|| {
            (
                format!(
                    "model looks like {}, engine is {} · Enter launches anyway",
                    govrun_tui::engine_name(looks),
                    govrun_tui::engine_name(chosen)
                ),
                true,
            )
        })
    }
}

/// Model prefixes that name their engine: `opencode/` is OpenCode's
/// provider/model form, `claude` Claude Code, `gemini` Gemini, and `gpt-`,
/// `o1`, `o3`, `o4` and `codex` Codex.
pub const MODEL_PREFIXES: &[(&str, govrun_core::EngineId)] = &[
    ("opencode/", govrun_core::EngineId::OpenCode),
    ("claude", govrun_core::EngineId::ClaudeCode),
    ("gemini", govrun_core::EngineId::Gemini),
    ("gpt-", govrun_core::EngineId::Codex),
    ("o1", govrun_core::EngineId::Codex),
    ("o3", govrun_core::EngineId::Codex),
    ("o4", govrun_core::EngineId::Codex),
    ("codex", govrun_core::EngineId::Codex),
];

/// The engine a model's prefix names, from [`MODEL_PREFIXES`] (case
/// ignored), or `None` for a model the table does not know.
pub fn model_engine(model: &str) -> Option<govrun_core::EngineId> {
    let m = model.trim().to_ascii_lowercase();
    MODEL_PREFIXES
        .iter()
        .find(|(prefix, _)| m.starts_with(prefix))
        .map(|(_, id)| *id)
}

/// The inspector card's tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InspectorTab {
    Governance,
    Watch,
}

/// What a form key did.
enum FormAction {
    None,
    Close,
    Launch,
}

/// A Warden reaction playing for one agent: the state, from which tick,
/// and what caused it (`floor`, a rule, a tool) for the state word.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reaction {
    pub state: govrun_mascot::WardenState,
    pub at: u32,
    pub detail: String,
}

/// Which reaction wins while another plays: blocked, then flagged, then
/// relaxed (a user's answer).
pub fn reaction_rank(s: govrun_mascot::WardenState) -> u8 {
    use govrun_mascot::WardenState::*;
    match s {
        Blocked => 3,
        Flagged => 2,
        Relaxed => 1,
        _ => 0,
    }
}

/// What a key says when it lands on a mirrored tile (the harness runs in
/// another window): the keys type nowhere here.
const ELSEWHERE_HINT: &str =
    "that agent's terminal is in another window · a pulls it in here · t opens it there";

/// Whether a flag row is a detector finding worth the Warden's flagged
/// face: the safety floor, `egress_new_host`, `secret_in_output`,
/// `write_outside_git`, `large_change`, `destructive_shape_observed`, or any rule at `Medium` or above. The gate also
/// writes settings as `Flag` rows (`permission`, `budget`, `queue`,
/// `screens`, `remote` (which plays only for its High floor-refusal row), `limit`, `usage`, `stale_ask`,
/// `floor_acknowledged`, `read_grant`, `web_grant`, the `[web] fetch`
/// config row and `auto_approve`); those play nothing.
fn is_detector_flag(rule: &str, severity: govrun_core::Severity) -> bool {
    matches!(
        rule,
        crate::model::FLOOR_RULE
            | "egress_new_host"
            | "secret_in_output"
            | "write_outside_git"
            | "large_change"
            | "destructive_shape_observed"
    ) || matches!(
        severity,
        govrun_core::Severity::Medium
            | govrun_core::Severity::High
            | govrun_core::Severity::Critical
    )
}

/// How long each reaction plays, in ticks (12 a second): blocked until
/// the next key ([`u32::MAX`]: a key ends it), flagged 2 s, done
/// [`govrun_mascot::DONE_TICKS`]. An ask holds while it is pending (the
/// derived state), so it has no timer; an answered ask plays nothing.
pub fn reaction_ticks(s: govrun_mascot::WardenState) -> u32 {
    use govrun_mascot::WardenState::*;
    match s {
        Blocked => u32::MAX,
        Flagged | Relaxed => 24,
        Done => govrun_mascot::DONE_TICKS,
        _ => 0,
    }
}

/// One agent's call rows as the column last saw them: the audit length
/// they were counted at, how many there were, and the rows still
/// arriving (from which row, since which tick).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Arrival {
    pub events: usize,
    pub calls: usize,
    pub from: usize,
    pub at: Option<u32>,
}

/// A rail card under the mouse button: pressed, then dragged. Dropped on
/// the rail's `› new terminal` row it opens in a new terminal window (as
/// `t`); on the tiles it is pulled in (as `a`); anywhere else nothing
/// happens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drag {
    Pressed(Uuid),
    Dragging {
        id: Uuid,
        over: Option<Target>,
    },
    /// A rule being dragged: pressed at column `from_x` while its side
    /// was `from_w` wide.
    Rule {
        which: Rule,
        from_x: u16,
        from_w: u16,
    },
}

/// The two rules the mouse resizes: the rail's right edge and the
/// governance column's left edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rule {
    Rail,
    Column,
}

/// Two presses on a rule within this make a double-click: the side goes
/// back to its default width.
pub const DOUBLE_CLICK: Duration = Duration::from_millis(400);

/// The widths are saved this long after their last change.
pub const WIDTHS_SAVE_AFTER: Duration = Duration::from_millis(500);

/// Columns `[` and `]` take from or give to the rail or the column.
pub const NUDGE_COLS: u16 = 2;

impl Drag {
    /// The agent being dragged (`None` for a rule).
    pub fn id(&self) -> Option<Uuid> {
        match self {
            Drag::Pressed(id) | Drag::Dragging { id, .. } => Some(*id),
            Drag::Rule { .. } => None,
        }
    }

    /// The agent a drag is carrying (after it moved), for the highlight.
    pub fn dragging(&self) -> Option<Uuid> {
        match self {
            Drag::Dragging { id, .. } => Some(*id),
            Drag::Pressed(_) | Drag::Rule { .. } => None,
        }
    }

    /// The rule a drag is resizing.
    pub fn rule(&self) -> Option<Rule> {
        match self {
            Drag::Rule { which, .. } => Some(*which),
            _ => None,
        }
    }
}

/// The rule under the pointer, if any.
fn rule_of(target: Option<Target>) -> Option<Rule> {
    match target {
        Some(Target::RailRule) => Some(Rule::Rail),
        Some(Target::ColumnRule) => Some(Rule::Column),
        _ => None,
    }
}

/// What dropping a dragged card on `over` does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropAction {
    NewTerminal,
    PullIn,
    Cancel,
}

/// The drop's action for a card released over `over`.
pub fn drop_action(over: Option<Target>) -> DropAction {
    match over {
        Some(Target::NewTerminal) => DropAction::NewTerminal,
        Some(Target::Pane(_) | Target::Tab(_) | Target::HiddenTab(_)) => DropAction::PullIn,
        _ => DropAction::Cancel,
    }
}

/// The question a quit asks when agents it launched have other screens.
pub fn keep_question(n: usize) -> String {
    let noun = if n == 1 {
        "1 agent has".to_string()
    } else {
        format!("{n} agents have")
    };
    format!("{noun} other screens open · keep them running? (y/n)")
}

/// The first eight characters of `id`, as `govrun attach` takes it.
/// What `r` launches for a finished native task: the harness with
/// `--resume <short id>`, its model and name. `None` for a running task,
/// another engine, or a setup run.
pub fn resume_spec(t: &ViewTask) -> Option<LaunchSpec> {
    let finished = !t.is_live() && !t.is_elsewhere();
    if !finished || t.engine != govrun_core::EngineId::Native || t.setup {
        return None;
    }
    Some(LaunchSpec {
        detected: Detected {
            id: govrun_core::EngineId::Native,
            path: std::path::PathBuf::new(),
            version: None,
        },
        model: if t.model.trim().is_empty() {
            govrun_core::NATIVE_DEFAULT_MODEL.to_string()
        } else {
            t.model.clone()
        },
        prompt: None,
        name: Some(t.name.clone()),
        args: vec!["--resume".to_string(), short_id(t.id)],
        setup: false,
    })
}

pub fn short_id(id: Uuid) -> String {
    id.to_string().chars().take(8).collect()
}

/// The environment of the grown-from session's tile ([`App::adopt`]):
/// [`attach_env`], marked as the session's first screen so Ctrl-C reaches
/// the session. Not a secret: the harness admits that screen only as one
/// this launcher started, after it vouched with the token.
pub fn adopt_env(vars: impl Iterator<Item = (String, String)>) -> Vec<(String, String)> {
    let mut env = attach_env(vars);
    env.push((
        govrun_engines::screens::FIRST_SCREEN_ENV.to_string(),
        "1".to_string(),
    ));
    env
}

/// The environment of a tile's `govrun attach`: what finds the socket and
/// draws, never a key.
pub fn attach_env(vars: impl Iterator<Item = (String, String)>) -> Vec<(String, String)> {
    const KEEP: &[&str] = &[
        "PATH",
        "HOME",
        "USER",
        "LOGNAME",
        "TERM",
        "COLORTERM",
        "LANG",
        "TMPDIR",
        "XDG_RUNTIME_DIR",
        "XDG_DATA_HOME",
        "GOVRUN_HOME",
        "NO_COLOR",
        "SYSTEMROOT",
        "SystemRoot",
        "USERPROFILE",
        "LOCALAPPDATA",
        "APPDATA",
    ];
    vars.filter(|(k, _)| KEEP.contains(&k.as_str()) || k.starts_with("LC_"))
        .filter(|(k, _)| !govrun_core::switches::LAUNCHER_ONLY_ENV.contains(&k.as_str()))
        .collect()
}

pub struct App {
    pub ctx: ViewContext,
    pub version: String,
    pub connected: bool,
    pub palette: Palette,
    pub tasks: Vec<ViewTask>,
    /// The task whose governance and watch show: the focused tile's task.
    pub selected: Option<Uuid>,
    /// The tiled panes, each holding a task or empty. Never fewer than one.
    pub tiles: Vec<Option<Uuid>>,
    /// Which tile has keyboard focus.
    pub focus: usize,
    /// The focused tile fills the workspace; the others are hidden.
    pub zoom: bool,
    /// The inspector card's active tab.
    pub inspector_tab: InspectorTab,
    /// The inspector is down to its one summary row (`i`).
    pub inspector_collapsed: bool,
    /// The WATCH feed under the tiles is shown (`w`); hidden by default,
    /// the governance column carries the calls.
    pub watch_on: bool,
    /// Rows of the inspector's WATCH tab: [`WATCH_ROWS`] or
    /// [`layout_mod::WATCH_ROWS_MIN`] on short terminals: fixed per size.
    pub watch_rows: u16,
    /// The git branch of the working directory, when it is a checkout.
    pub branch: Option<String>,
    /// The help overlay is open (`?`).
    pub help_open: bool,
    /// Help rows scrolled down from its top (a short terminal).
    pub help_scroll: usize,
    /// The DONE section is expanded (`Some(true)`) or collapsed, as `h`
    /// last set it; `None` follows [`App::history_expanded`]'s default.
    pub history_open: Option<bool>,
    /// Terminal mode: every key goes to the focused agent; only Ctrl-G
    /// comes back to GovRun mode (the default, where plain keys drive the
    /// view).
    pub typing: bool,
    /// What the pointer is over, highlighted (never focused).
    pub hover: Option<Target>,
    /// The clickable regions of the last frame.
    pub hits: HitMap,
    /// Each drawn pane's terminal area, by tile index, from the last frame.
    pub pane_rects: Vec<(usize, ratatui::layout::Rect)>,
    /// The rail's first shown line when the wheel scrolled it; `None`
    /// keeps the selected card in view.
    pub rail_scroll: Option<usize>,
    /// The rail's first shown line and its largest, in the last frame.
    pub rail_start: (usize, usize),
    /// Watch-feed rows scrolled up from the newest.
    pub watch_scroll: usize,
    /// The git state of the running agents' workspaces.
    pub git: GitWatch,
    /// Whether the waiting indicator animates (`GOVRUN_MASCOT=still` stops it).
    pub mascot_animate: bool,
    /// The waiting indicator's tick (12 a second, advanced only while a
    /// call is in flight).
    pub wait_tick: u32,
    /// The terminal's width, as last drawn or reported.
    pub cols: u16,
    /// The terminal's height, as last reported.
    pub rows: u16,
    /// The governance column is on (`g` toggles it where it fits).
    pub column_on: bool,
    /// An ask was pending at the last frame: the column opened for it
    /// once and stays as the user leaves it until no ask waits.
    pub ask_latch: bool,
    /// Governance-column rows scrolled down from its top.
    pub column_scroll: usize,
    /// A finished agent's card rows scrolled down from its top, by agent
    /// (the wheel or `↑`/`↓` where the tile is too short for the card).
    pub card_scroll: HashMap<Uuid, usize>,
    /// The agent a tile last focused: the governance column and the watch
    /// keep showing it while no tile is focused on one.
    pub last_inspected: Option<Uuid>,
    /// A button press was forwarded to the agent, so its release is too.
    mouse_forwarded: bool,
    /// Each agent's call rows as last seen, and the rows still arriving.
    pub arrivals: HashMap<Uuid, Arrival>,
    /// The governance column has the keys (`Tab`), on this call row of
    /// this agent; dropped once the inspected agent is another one.
    pub column_row: Option<(Uuid, usize)>,
    /// The last frame drew the governance column: `Tab` needs it.
    pub column_drawn: bool,
    /// Events of each agent the Warden has scanned (a start point only;
    /// a rewound audit is scanned again from its start).
    pub warden_seen: HashMap<Uuid, usize>,
    /// Event ids that played a reaction: never twice.
    pub warden_reacted: std::collections::HashSet<Uuid>,
    /// When the view opened: events recorded before it (an agent's
    /// history, a resumed or replayed session) never react.
    pub opened_at: chrono::DateTime<chrono::Utc>,
    /// The reaction playing per agent; a lower one never replaces a
    /// higher one still playing (blocked, then flagged, then relaxed).
    pub reactions: HashMap<Uuid, Reaction>,
    /// Reactions waiting for the one playing to end, per agent.
    pub reactions_queued: HashMap<Uuid, std::collections::VecDeque<Reaction>>,
    /// `GOVRUN_REDUCED_MOTION=1`, read once: the Warden pins its frames.
    pub reduced_motion: bool,
    /// The setup task a relaunch failed for: never retried.
    pub relaunch_failed: Option<Uuid>,
    /// Every reaction played, kept in tests (one per recorded event).
    #[cfg(test)]
    pub reactions_played: Vec<(Uuid, govrun_mascot::WardenState)>,
    /// Bytes sent to agents, kept in tests.
    #[cfg(test)]
    pub sent: Vec<Vec<u8>>,
    /// The last launch's argv and environment, kept in tests.
    #[cfg(test)]
    pub last_launch: Option<govrun_engines::Launch>,
    /// Owned tasks that were still running when quit stopped them.
    stopped_by_quit: HashSet<Uuid>,
    /// Audit files that did not load, by (size, mtime), so an unchanged
    /// bad file is not read again every discovery pass.
    rejected: HashMap<Uuid, (u64, SystemTime)>,
    /// `c` last cleared the rail: finished tasks whose audit file
    /// was last written before then stay off it (the files are kept).
    pub cleared_at: Option<SystemTime>,
    /// Set to the running count after the first quit request.
    pub quit_armed: Option<usize>,
    /// When the last Ctrl-C came: a second within [`DOUBLE_CTRL_C`] quits,
    /// as it exits the harness.
    pub last_ctrl_c: Option<Instant>,
    /// Ctrl-C twice closed the view (the exit code is the interrupt's).
    pub quit_by_ctrl_c: bool,
    pub quit: bool,
    pub form: Option<Form>,
    pub message: Option<String>,
    pub dirty: Arc<AtomicBool>,
    /// The terminal pane size (rows, cols) new PTYs open at.
    pub pane: (u16, u16),
    /// The agent launched when the view opened, if any.
    pub home_task: Option<Uuid>,
    /// Opens terminal windows (`t`, the form's new-window choice); a dry
    /// run in tests, so no test ever opens one.
    pub windows: govrun_engines::window::Spawner,
    /// Where the harnesses' session sockets are (`None`: nowhere).
    pub socket_dir: Option<std::path::PathBuf>,
    /// A rail card under the mouse button.
    pub drag: Option<Drag>,
    /// A quit waits on [`keep_question`] for these agents.
    pub keep_ask: Option<Vec<Uuid>>,
    /// Plain `govrun`: the home harness ended with no other agent here,
    /// so the view closed with the harness's own exit lines.
    pub harness_ended_alone: bool,
    /// The rail and column widths the user chose (`[launcher]`, a drag
    /// of a rule, `[` and `]`).
    pub widths: layout_mod::Widths,
    /// When the widths last changed, while not yet taken by
    /// [`App::take_width_change`] or [`App::take_width_change_at`].
    widths_changed: Option<Instant>,
    /// The last left-press on a rule, for the double-click that resets it.
    rule_pressed: Option<(Rule, Instant)>,
    next_seq: u64,
}

impl App {
    pub fn new(ctx: ViewContext, pane: (u16, u16)) -> App {
        let data_dir = ctx.data_dir.clone();
        let governance_open = ctx.governance_open;
        let widths = layout_mod::Widths {
            rail: ctx.rail_width.map(layout_mod::clamp_rail),
            column: ctx.governance_width.map(layout_mod::clamp_column),
            native: false,
        };
        let dirty = Arc::new(AtomicBool::new(true));
        App {
            version: ctx.version.clone(),
            connected: ctx.app_link().is_connected(),
            palette: Palette::new(Depth::detect(ctx.color)),
            branch: git_branch(&ctx.cwd),
            watch_rows: WATCH_ROWS,
            ctx,
            tasks: Vec::new(),
            selected: None,
            tiles: vec![None],
            focus: 0,
            zoom: false,
            inspector_tab: InspectorTab::Governance,
            inspector_collapsed: false,
            watch_on: false,
            help_open: false,
            help_scroll: 0,
            history_open: None,
            typing: false,
            hover: None,
            hits: HitMap::default(),
            pane_rects: Vec::new(),
            rail_scroll: None,
            rail_start: (0, 0),
            watch_scroll: 0,
            git: GitWatch::start(SystemGit, dirty.clone()),
            // `GOVRUN_REDUCED_MOTION=1` freezes the dots as `GOVRUN_MASCOT`
            // does.
            mascot_animate: govrun_tui::MascotMode::from_env(
                std::env::var("GOVRUN_MASCOT").ok().as_deref(),
            ) == govrun_tui::MascotMode::Animate
                && !govrun_mascot::reduced_motion(),
            wait_tick: 0,
            cols: 0,
            rows: 0,
            column_on: governance_open,
            ask_latch: false,
            column_scroll: 0,
            card_scroll: HashMap::new(),
            last_inspected: None,
            mouse_forwarded: false,
            arrivals: HashMap::new(),
            column_row: None,
            column_drawn: false,
            warden_seen: HashMap::new(),
            warden_reacted: std::collections::HashSet::new(),
            opened_at: chrono::Utc::now(),
            reactions: HashMap::new(),
            reactions_queued: HashMap::new(),
            reduced_motion: govrun_mascot::reduced_motion(),
            relaunch_failed: None,
            #[cfg(test)]
            reactions_played: Vec::new(),
            #[cfg(test)]
            sent: Vec::new(),
            #[cfg(test)]
            last_launch: None,
            stopped_by_quit: HashSet::new(),
            rejected: HashMap::new(),
            cleared_at: read_cleared(&ctx_cleared_path(&data_dir)),
            quit_armed: None,
            last_ctrl_c: None,
            quit_by_ctrl_c: false,
            quit: false,
            form: None,
            message: None,
            dirty,
            pane,
            home_task: None,
            #[cfg(not(test))]
            windows: govrun_engines::window::Spawner::real(),
            #[cfg(test)]
            windows: govrun_engines::window::Spawner::dry_run(),
            #[cfg(not(test))]
            socket_dir: govrun_engines::screens::socket_dir(),
            #[cfg(test)]
            socket_dir: None,
            drag: None,
            keep_ask: None,
            harness_ended_alone: false,
            widths,
            widths_changed: None,
            rule_pressed: None,
            next_seq: 0,
        }
    }

    /// True when task `id` runs the native harness.
    fn is_native(&self, id: Uuid) -> bool {
        self.tasks
            .iter()
            .any(|t| t.id == id && t.engine == govrun_core::EngineId::Native)
    }

    /// True when a drawn tile shows a native-harness agent: the tile then
    /// keeps the width and height the full harness needs
    /// ([`layout_mod::NATIVE_TILE_COLS`] x [`layout_mod::NATIVE_TILE_ROWS`]),
    /// the rail makes way for it (see [`layout_mod::rail_beside_native`])
    /// and no split shrinks it: the other agents live in the tab strip,
    /// one tile at a time.
    pub fn native_tiled(&self) -> bool {
        self.visible_tiles()
            .into_iter()
            .filter_map(|(_, id)| id)
            .any(|id| self.is_native(id))
    }

    /// The rail on a terminal `cols` wide: beside a native-harness tile
    /// only where the tile keeps its width, else the full rail.
    fn rail_at(&self, cols: u16) -> layout_mod::Rail {
        if self.native_tiled() {
            layout_mod::rail_beside_native_with(cols, self.widths)
        } else {
            layout_mod::Rail::Full
        }
    }

    /// Plain `govrun`: true once the harness the view opened with has
    /// ended on its own (not stopped from the view) and the window holds
    /// no other agent, so the view closes as the bare harness would.
    pub fn home_harness_ended(&self) -> bool {
        if self.ctx.opened != Opened::Harness {
            return false;
        }
        let Some(id) = self.home_task else {
            return false;
        };
        let mut owned = self.tasks.iter().filter(|t| t.owned.is_some());
        let (Some(t), None) = (owned.next(), owned.next()) else {
            return false;
        };
        // Stopped from the view (`x`, by signals or its Ctrl-C twice):
        // the view stays open.
        t.id == id && !t.is_live() && !t.stopped_by_user && t.keys_sent_at.is_none()
    }

    /// `govrun launch`: the harness it started ran its setup card and
    /// saved a choice, then ended. The tile would be dead, so the harness
    /// starts again in the same tile (now with the saved model) and the
    /// saved line shows as the message. The card's task recorded nothing
    /// and leaves the rail. True when it started again.
    pub fn relaunch_after_setup(&mut self) -> bool {
        if self.ctx.opened != Opened::Launch {
            return false;
        }
        let Some(old) = self.home_task else {
            return false;
        };
        if self.relaunch_failed == Some(old) {
            return false;
        }
        let Some(saved) = self.setup_saved_line() else {
            return false;
        };
        let tile = self.tiles.iter().position(|t| *t == Some(old));
        if let Some(i) = tile {
            self.tiles[i] = None;
            self.focus = i;
        }
        match self.launch(crate::harness_spec()) {
            Ok(id) => {
                self.tasks.retain(|t| t.id != old);
                self.home_task = Some(id);
                self.message = Some(saved);
                self.type_into_focused();
                true
            }
            Err(e) => {
                // The card's task stays (its saved line is still printed
                // on the way out) and is never retried: no loop.
                if let Some(i) = tile {
                    self.tiles[i] = Some(old);
                }
                self.relaunch_failed = Some(old);
                self.message = Some(e);
                false
            }
        }
    }

    /// The setup card's saved line, when the home harness ran the card
    /// (no model could run) and ended after saving the choice: the last
    /// `saved to …` line on its screen. `None` while it runs, or when it
    /// ran a session instead.
    pub fn setup_saved_line(&self) -> Option<String> {
        let t = self
            .home_task
            .and_then(|id| self.tasks.iter().find(|t| t.id == id))?;
        if !t.setup || t.is_live() {
            return None;
        }
        let screen = t.screen.as_ref()?;
        let contents = lock(screen).screen().contents();
        contents
            .lines()
            .map(str::trim)
            .rev()
            .find(|l| l.starts_with(SAVED_LINE_START))
            .map(govrun_tui::sanitize)
    }

    /// The lines printed when the home harness ends on its own (plain
    /// `govrun`): the same two as every other path (see
    /// [`closing_lines`](App::closing_lines)), or, when the harness ran
    /// the setup card, its saved line alone once it saved the choice and
    /// [`SETUP_NOTHING_STARTED`] when the card was left (Esc, Ctrl-C): no
    /// agent ran and nothing was recorded, so there is no agent line and
    /// no audit path to print. A session the card led to (the harness
    /// recorded a task under the same id) gets the usual two.
    pub fn harness_exit_lines(&self) -> Vec<String> {
        if let Some(saved) = self.setup_saved_line() {
            return vec![saved];
        }
        let Some(t) = self
            .home_task
            .and_then(|id| self.tasks.iter().find(|t| t.id == id))
        else {
            return Vec::new();
        };
        // The harness this launcher grew from prints its own.
        if t.adopted {
            return Vec::new();
        }
        if never_started(t) {
            return vec![SETUP_NOTHING_STARTED.to_string()];
        }
        agent_lines(t)
    }

    /// Terminal mode on the focused agent: the keyboard goes inside its
    /// tile (plain `govrun` opens this way).
    pub fn type_into_focused(&mut self) {
        self.enter_terminal();
    }

    pub fn mark_dirty(&self) {
        self.dirty.store(true, Ordering::Release);
    }

    /// What the layout must make room for right now.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn layout_opts(&self) -> LayoutOpts {
        self.layout_opts_at(self.cols)
    }

    /// What the layout must make room for on a terminal `cols` wide.
    pub fn layout_opts_at(&self, cols: u16) -> LayoutOpts {
        let column = self.column_shown(cols);
        let rail = self.rail_at(cols);
        LayoutOpts {
            panes: if self.zoom { 1 } else { self.tiles.len() },
            // The agents are listed in one place per width: the tab strip
            // only while the rail is hidden (it made way for the tile),
            // and never on the home screen, where no pane holds an agent.
            strip: !self.zoom && self.has_agent_pane() && rail == layout_mod::Rail::Hidden,
            rail,
            // Beside the column no row under the tiles: the column's
            // first lines say what the summary row would.
            // Collapsed by choice (wide enough for the column, `g` or the
            // default put it away): the header strip says it, no drawer.
            inspector: if (column || self.collapsed_by_choice(cols)) && !self.watch_on {
                Inspector::Hidden
            } else if self.inspector_collapsed {
                Inspector::Collapsed
            } else {
                match self.inspector_tab(cols) {
                    InspectorTab::Governance => Inspector::Governance,
                    InspectorTab::Watch => Inspector::Watch(self.watch_height()),
                }
            },
            column,
            widths: layout_mod::Widths {
                native: self.native_tiled(),
                ..self.widths
            },
        }
    }

    /// True when the governance column is collapsed to the header strip:
    /// the terminal is wide enough for it, an agent is on screen, and it is
    /// turned off (the default, or `g`).
    pub fn collapsed_by_choice(&self, cols: u16) -> bool {
        !self.column_on
            && layout_mod::column_width(cols).is_some()
            && self.has_agent_pane()
            && !self.welcome_only()
    }

    /// True when some pane holds an agent (not the home screen).
    pub fn has_agent_pane(&self) -> bool {
        self.tiles.iter().any(Option::is_some)
    }

    /// True when the governance column shows on a terminal `cols` wide:
    /// wide enough, not turned off with `g`, and not the home screen.
    pub fn column_shown(&self, cols: u16) -> bool {
        self.column_on
            && layout_mod::column_width(cols).is_some()
            && self.has_agent_pane()
            && !self.welcome_only()
            && !self.column_starves_tiles(cols)
    }

    /// True when the governance column, on, would leave a grid tile
    /// narrower than [`layout_mod::GRID_TILE_COLS`] and hiding it widens
    /// the tiles: the column then collapses on its own (the pane foot
    /// keeps the one-line counts) and the footer says why.
    pub fn column_starves_tiles(&self, cols: u16) -> bool {
        let n = if self.zoom { 1 } else { self.tiles.len() };
        self.column_starves_n(cols, n)
    }

    /// [`App::column_starves_tiles`] for `n` tiles.
    fn column_starves_n(&self, cols: u16, n: usize) -> bool {
        if n < 2 {
            return false;
        }
        let rows = if self.rows >= layout_mod::MIN_ROWS {
            self.rows
        } else {
            40
        };
        let area = ratatui::layout::Rect::new(0, 0, cols, rows);
        let narrowest = |column: bool| {
            layout_mod::compute(
                area,
                LayoutOpts {
                    panes: n,
                    strip: true,
                    inspector: Inspector::Collapsed,
                    column,
                    rail: layout_mod::Rail::Full,
                    widths: self.widths,
                },
            )
            .and_then(|l| l.panes.iter().map(|r| r.width).min())
            .unwrap_or(0)
        };
        let with = narrowest(true);
        with < layout_mod::GRID_TILE_COLS && narrowest(false) > with
    }

    /// The footer's note while the column hid itself for the tiles.
    pub fn column_note(&self) -> Option<&'static str> {
        (self.column_on
            && layout_mod::column_width(self.cols).is_some()
            && self.has_agent_pane()
            && !self.welcome_only()
            && self.column_starves_tiles(self.cols))
        .then_some("column hidden · tiles need the width")
    }

    /// The welcome panel fills the only pane: the form is open and no
    /// agent runs there.
    pub(crate) fn welcome_only(&self) -> bool {
        self.form.is_some() && self.tiles.get(self.focus).copied().flatten().is_none()
    }

    /// The tab under the panes: the watch feed while the governance column
    /// shows (it has governance), else the one `g` and `w` last chose.
    pub fn inspector_tab(&self, cols: u16) -> InspectorTab {
        if self.column_shown(cols) {
            InspectorTab::Watch
        } else {
            self.inspector_tab
        }
    }

    /// The tiles as drawn: all of them, or only the focused one when zoomed.
    pub fn visible_tiles(&self) -> Vec<(usize, Option<Uuid>)> {
        if self.zoom {
            vec![(self.focus, self.tiles[self.focus])]
        } else {
            self.tiles.iter().copied().enumerate().collect()
        }
    }

    /// Focuses tile 0 (tests).
    #[cfg(test)]
    pub fn focus_first_for_test(&mut self) {
        self.focus_tile(0);
    }

    /// Where a newly launched agent goes: an empty tile when there is one,
    /// else a new tile when the layout has room for one more, else the
    /// focused tile (its agent keeps running on the rail).
    fn place_new(&mut self, id: Uuid) {
        if let Some(i) = self.tiles.iter().position(Option::is_none) {
            self.focus = i;
            self.show_in_focus(Some(id));
            return;
        }
        if self.tiles.len() < MAX_PANES
            && self.room_for_tiles_with(self.tiles.len() + 1, self.is_native(id))
        {
            self.tiles.push(Some(id));
            self.zoom = false;
            self.focus_tile(self.tiles.len() - 1);
            return;
        }
        self.show_in_focus(Some(id));
    }

    /// Puts task `id` in the focused tile and selects it. When another
    /// tile already shows it, that tile is focused instead: two tiles
    /// never show the same agent.
    pub(crate) fn show_in_focus(&mut self, id: Option<Uuid>) {
        if let Some(id) = id
            && let Some(i) = self.tiles.iter().position(|t| *t == Some(id))
        {
            self.focus_tile(i);
            return;
        }
        self.tiles[self.focus] = id;
        self.selected = id;
        if id.is_some() {
            self.last_inspected = id;
        }
        self.rail_scroll = None;
        self.watch_scroll = 0;
        self.column_scroll = 0;
        self.column_row = None;
        self.settle_typing();
    }

    /// Focuses tile `i` and selects its agent.
    fn focus_tile(&mut self, i: usize) {
        if i < self.tiles.len() {
            self.focus = i;
            self.selected = self.tiles[i];
            if self.selected.is_some() {
                self.last_inspected = self.selected;
            }
            self.rail_scroll = None;
            self.watch_scroll = 0;
            self.column_scroll = 0;
            self.column_row = None;
        }
        self.settle_typing();
    }

    /// The agent in the focused tile, when it runs in this window: the one
    /// terminal mode types into.
    pub(crate) fn focused_live(&self) -> Option<&ViewTask> {
        let id = self.tiles.get(self.focus).copied().flatten()?;
        // Live agents are this window's own: another window's run
        // elsewhere, and a finished one has no input.
        self.tasks.iter().find(|t| t.id == id && t.shows_screen())
    }

    /// The name of the agent `Enter` would type into.
    pub fn typing_target(&self) -> Option<String> {
        self.focused_live().map(|t| t.name.clone())
    }

    /// Leaves terminal mode when the focused agent no longer takes input.
    fn settle_typing(&mut self) {
        if self.typing && self.focused_live().is_none() {
            self.typing = false;
            self.mark_dirty();
        }
    }

    /// True when the focused tile's agent runs in another launcher window.
    fn focused_tile_is_elsewhere(&self) -> bool {
        let id = self.tiles.get(self.focus).copied().flatten();
        id.and_then(|id| self.tasks.iter().find(|t| t.id == id))
            .is_some_and(|t| t.is_elsewhere())
    }

    /// `Enter`: terminal mode on the focused agent, when it runs here.
    fn enter_terminal(&mut self) {
        let Some(id) = self.focused_live().map(|t| t.id) else {
            let id = self.tiles.get(self.focus).copied().flatten();
            let t = id.and_then(|id| self.tasks.iter().find(|t| t.id == id));
            self.message = Some(match t {
                Some(t) if t.is_elsewhere() => ELSEWHERE_HINT.to_string(),
                Some(_) => "this agent has finished · n starts a new one".to_string(),
                None => "no agent in this pane · n starts one".to_string(),
            });
            return;
        };
        self.selected = Some(id);
        self.typing = true;
        self.scroll_pane(id, None);
    }

    /// Scrolls agent `id`'s pane: `Some(up)` one wheel notch, `None` back
    /// to the live screen.
    fn scroll_pane(&mut self, id: Uuid, up: Option<bool>) {
        let live = self.tasks.iter().any(|t| t.id == id && t.shows_screen());
        if !live {
            // A finished agent's card: its rows scroll (the frame clamps).
            let now = self.card_scroll.get(&id).copied().unwrap_or(0);
            let next = match up {
                None => 0,
                Some(true) => now.saturating_sub(WHEEL_ROWS),
                Some(false) => now + WHEEL_ROWS,
            };
            self.card_scroll.insert(id, next);
            return;
        }
        let Some(screen) = self
            .tasks
            .iter()
            .find(|t| t.id == id)
            .and_then(|t| t.screen.as_ref())
        else {
            return;
        };
        let mut p = lock(screen);
        let now = p.screen().scrollback();
        let next = match up {
            None => 0,
            Some(true) => now + WHEEL_ROWS,
            Some(false) => now.saturating_sub(WHEEL_ROWS),
        };
        p.set_scrollback(next);
        crate::owned::clamp_scrollback(&mut p);
    }

    /// The git text of `t`'s workspace for its pane foot: `main* ↑1`,
    /// from the live git state, else the branch in `.git/HEAD`.
    pub fn git_text_of(&self, t: &ViewTask) -> Option<String> {
        match self.git.get(&self.git_dir_of(t)) {
            Some(Some(g)) => crate::git::git_text(&g),
            Some(None) => None,
            None => self.head_branch_of(t),
        }
    }

    fn head_branch_of(&self, t: &ViewTask) -> Option<String> {
        if t.cwd.as_os_str().is_empty() || t.cwd == self.ctx.cwd {
            self.branch.clone()
        } else {
            t.branch.clone()
        }
    }

    /// The folder whose git state `t` shows: its workspace, or the view's
    /// own folder for an agent with none recorded (the hosted harness
    /// before its first line), so its foot and heading still refresh.
    pub fn git_dir_of(&self, t: &ViewTask) -> std::path::PathBuf {
        if t.cwd.as_os_str().is_empty() {
            self.ctx.cwd.clone()
        } else {
            t.cwd.clone()
        }
    }

    /// Watches the workspaces of the agents in the AGENTS section (the
    /// hosted harness's included).
    fn watch_git(&self) {
        self.git.watch(
            self.tasks
                .iter()
                .filter(|t| t.is_live() || t.is_elsewhere())
                .map(|t| self.git_dir_of(t)),
        );
    }

    /// The terminal area the layout works in: the last size drawn, or a
    /// 120x40 stand-in before the first frame.
    fn screen_area(&self) -> ratatui::layout::Rect {
        let (cols, rows) = if self.cols >= layout_mod::MIN_COLS && self.rows >= layout_mod::MIN_ROWS
        {
            (self.cols, self.rows)
        } else {
            (120, 40)
        };
        ratatui::layout::Rect::new(0, 0, cols, rows)
    }

    /// Where each tile sits, by tile index, as the layout places `n` of
    /// them at the current size.
    fn tile_rects_for(&self, n: usize) -> Vec<ratatui::layout::Rect> {
        let area = self.screen_area();
        let mut opts = self.layout_opts_at(area.width);
        opts.panes = n;
        opts.strip = true;
        // The column as it would be with `n` tiles: it collapses on its
        // own where it would starve them.
        opts.column = opts.column
            || (self.column_on
                && layout_mod::column_width(area.width).is_some()
                && self.has_agent_pane()
                && !self.welcome_only());
        opts.column = opts.column && !self.column_starves_n(area.width, n);
        layout_mod::compute(area, opts)
            .map(|l| l.panes)
            .unwrap_or_default()
    }

    /// True when `n` tiles each keep at least
    /// [`layout_mod::MIN_TILE_COLS`] x [`layout_mod::MIN_TILE_ROWS`] at the
    /// current size; with a native-harness agent among them (in a tile,
    /// or `native` about to take one) each tile must keep the full
    /// harness's size, so that agent's tile is never shrunk.
    pub fn room_for_tiles(&self, n: usize) -> bool {
        self.room_for_tiles_with(n, self.native_tiled())
    }

    /// [`App::room_for_tiles`], with `native` saying whether a
    /// native-harness agent would be among the tiles.
    fn room_for_tiles_with(&self, n: usize, native: bool) -> bool {
        if n <= 1 {
            return true;
        }
        let (min_w, min_h) = if native || self.native_tiled() {
            (layout_mod::NATIVE_TILE_COLS, layout_mod::NATIVE_TILE_ROWS)
        } else {
            (layout_mod::MIN_TILE_COLS, layout_mod::MIN_TILE_ROWS)
        };
        let rects = self.tile_rects_for(n);
        rects.len() == n && rects.iter().all(|r| r.width >= min_w && r.height >= min_h)
    }

    /// Closes tiles the terminal has no room for (after a resize): the
    /// last ones that are not focused go first. Their agents keep running
    /// on the rail.
    fn fit_tiles(&mut self) {
        while self.tiles.len() > 1 && !self.room_for_tiles(self.tiles.len()) {
            let drop = (0..self.tiles.len())
                .rev()
                .find(|&i| i != self.focus)
                .unwrap_or(0);
            self.tiles.remove(drop);
            if self.focus > drop {
                self.focus -= 1;
            }
            self.focus = self.focus.min(self.tiles.len() - 1);
            self.selected = self.tiles[self.focus];
            self.message = Some("no room for another tile at this size".to_string());
        }
    }

    /// `s`: opens one more tile with the next agent running here that no
    /// tile shows (rail order), in the next free quadrant; existing tiles
    /// never move. When every running agent is shown already it only says
    /// so: `s` never makes an empty tile. A tile narrower than
    /// [`layout_mod::MIN_TILE_COLS`] or shorter than
    /// [`layout_mod::MIN_TILE_ROWS`] is never made.
    fn split(&mut self) {
        let Some(next) = self.next_untiled() else {
            self.message = Some("every agent is already shown · n starts one".to_string());
            return;
        };
        // A tile left empty (the home screen's) takes it in place.
        if let Some(i) = self.tiles.iter().position(Option::is_none) {
            self.focus = i;
            self.zoom = false;
            self.show_in_focus(Some(next));
            return;
        }
        if self.tiles.len() >= MAX_PANES {
            self.message = Some(format!("at most {MAX_PANES} panes"));
            return;
        }
        if !self.room_for_tiles_with(self.tiles.len() + 1, self.is_native(next)) {
            self.message = Some(if self.native_tiled() || self.is_native(next) {
                "one tile at a time here: the harness keeps its width · ↑/↓ or a click picks the agent"
                    .to_string()
            } else {
                "no room for another tile at this size".to_string()
            });
            return;
        }
        self.tiles.push(Some(next));
        self.zoom = false;
        self.focus_tile(self.tiles.len() - 1);
    }

    /// The first agent running in this window that no tile shows, in rail
    /// order.
    fn next_untiled(&self) -> Option<Uuid> {
        self.order()
            .into_iter()
            .filter(|&i| self.tasks[i].is_live())
            .map(|i| self.tasks[i].id)
            .find(|id| !self.tiles.contains(&Some(*id)))
    }

    /// An arrow: moves focus to the tile beside the focused one in that
    /// direction (`↑`/`↓` across the vertical stack, `←`/`→` side by
    /// side). Focus stops at the edges; it never wraps around, and never
    /// changes which agent a tile shows. With one tile and other agents
    /// running (one tile at a time beside a native harness), `↑`/`↓`
    /// pick which agent fills it, as `j`/`k` do.
    fn move_focus(&mut self, key: KeyCode) {
        let n = self.tiles.len();
        let rects = self.tile_rects_for(n);
        if n > 1
            && let Some(next) = neighbour(&rects, self.focus, key)
        {
            self.focus_tile(next);
            self.zoom = false;
            return;
        }
        if n == 1
            && matches!(key, KeyCode::Up | KeyCode::Down)
            && self.tiles[0].is_some()
            && self.walk_order().len() > 1
        {
            self.move_selection(key == KeyCode::Down);
            return;
        }
        // No tile that way: `↑`/`↓` scroll a finished agent's card.
        if matches!(key, KeyCode::Up | KeyCode::Down)
            && let Some(id) = self.tiles.get(self.focus).copied().flatten()
            && !self.tasks.iter().any(|t| t.id == id && t.is_live())
        {
            let now = self.card_scroll.get(&id).copied().unwrap_or(0);
            let next = if key == KeyCode::Up {
                now.saturating_sub(1)
            } else {
                now + 1
            };
            self.card_scroll.insert(id, next);
        }
    }

    /// `x` on a tile with no live agent closes the tile instead.
    fn close_focused_tile(&mut self) {
        if self.tiles.len() > 1 {
            self.tiles.remove(self.focus);
            self.focus = self.focus.min(self.tiles.len() - 1);
        } else {
            self.tiles[0] = None;
        }
        self.zoom = false;
        self.selected = self.tiles[self.focus];
        self.settle_typing();
    }

    /// `c`: clears every finished agent (DONE, orphans included) off the
    /// rail, and keeps them off across restarts. Nothing is deleted: the
    /// audit files stay, and `govrun agents` still lists them. Running
    /// agents, in this window or another, stay.
    pub fn clear_rail(&mut self) {
        let gone: HashSet<Uuid> = self
            .tasks
            .iter()
            .filter(|t| matches!(t.state, TaskState::Finished { .. }))
            .map(|t| t.id)
            .collect();
        if gone.is_empty() {
            self.message = Some("nothing to clear: no finished agents in the rail".to_string());
            return;
        }
        let now = SystemTime::now();
        self.cleared_at = Some(now);
        write_cleared(&ctx_cleared_path(&self.ctx.data_dir), now);
        for f in model::list_audit_files(self.ctx.audit.dir()) {
            if gone.contains(&f.id) {
                self.rejected.insert(f.id, (f.size, f.mtime));
            }
        }
        self.tasks.retain(|t| !gone.contains(&t.id));
        // Tiles of cleared agents close (the others keep their places);
        // the last one left empty shows the next running agent, if any.
        let focused = self.tiles[self.focus];
        self.tiles
            .retain(|tile| !tile.is_some_and(|id| gone.contains(&id)));
        if self.tiles.is_empty() {
            self.tiles.push(None);
        }
        self.focus = self
            .tiles
            .iter()
            .position(|t| *t == focused)
            .unwrap_or(0)
            .min(self.tiles.len() - 1);
        self.selected = self.tiles[self.focus];
        if self.last_inspected.is_some_and(|id| gone.contains(&id)) {
            self.last_inspected = None;
        }
        if self.selected.is_none()
            && self.form.is_none()
            && let Some(next) = self.next_untiled()
        {
            self.show_in_focus(Some(next));
        }
        self.card_scroll.retain(|id, _| !gone.contains(id));
        let n = gone.len();
        self.message = Some(format!(
            "cleared {n} finished agent{} from the rail · audit kept (govrun agents)",
            if n == 1 { "" } else { "s" }
        ));
        self.mark_dirty();
    }

    /// Starts the watch pane hidden on short terminals.
    /// The terminal's size, for the layout's width rules.
    pub fn set_terminal_size(&mut self, cols: u16, rows: u16) {
        self.cols = cols;
        self.set_terminal_rows(rows);
    }

    pub fn set_terminal_rows(&mut self, rows: u16) {
        self.rows = rows;
        self.fit_tiles();
        // The watch's height follows the terminal's alone.
        self.watch_rows = if rows < layout_mod::WATCH_DEFAULT_ROWS {
            layout_mod::WATCH_ROWS_MIN
        } else {
            WATCH_ROWS
        };
    }

    /// The WATCH tab's height: its tab row, the table header and one row
    /// per event, up to the cap `w` cycles; the stage takes the rest.
    pub fn watch_height(&self) -> u16 {
        // Fixed per terminal size: never the filtered row count, so a focus
        // change never resizes the tiles or their terminals.
        self.watch_rows
    }

    /// `w`: shows or hides the watch. Beside the governance column it
    /// shows or hides the watch row; without the column it selects the
    /// WATCH tab, and on it already hides the card to its summary row.
    /// The watch's height is fixed per terminal size.
    fn watch_key(&mut self) {
        if self.column_shown(self.cols) {
            if self.watch_on && !self.inspector_collapsed {
                self.watch_on = false;
            } else {
                self.watch_on = true;
                self.inspector_collapsed = false;
            }
            return;
        }
        if self.inspector_tab(self.cols) == InspectorTab::Watch && !self.inspector_collapsed {
            self.inspector_collapsed = true;
            return;
        }
        self.inspector_tab = InspectorTab::Watch;
        self.inspector_collapsed = false;
    }

    /// A pending ask (or a harness prompt) opens the column once, as the
    /// approval inbox lives there; it then stays as the user leaves it
    /// (`g` closes it) until no ask waits. Blocks and flags do not open it.
    pub fn note_ask_column(&mut self) {
        let pending = self
            .tasks
            .iter()
            .any(|t| t.is_live() && (t.ask > 0 || t.waiting.is_some()));
        if !pending {
            self.ask_latch = false;
        } else if !self.ask_latch {
            self.ask_latch = true;
            if !self.column_on {
                self.column_on = true;
                self.fit_tiles();
            }
        }
    }

    /// `g`: selects the GOVERNANCE tab.
    fn governance_key(&mut self) {
        if layout_mod::column_width(self.cols).is_some() && self.has_agent_pane() {
            // Where the column fits, `g` shows or hides it; tiles the
            // narrower workspace has no room for close.
            self.column_on = !self.column_on;
            self.fit_tiles();
            return;
        }
        self.inspector_tab = InspectorTab::Governance;
        self.inspector_collapsed = false;
    }

    /// The rail order: AGENTS (grouped by workspace when there are
    /// several), then DONE.
    pub fn order(&self) -> Vec<usize> {
        let mut o = model::rail_order(&self.tasks);
        model::hide_listed_subagents(&self.tasks, &mut o, self.history_expanded());
        model::group_by_workspace(&self.tasks, &mut o);
        o
    }

    /// The agent the governance column and the watch show: the focused
    /// tile's, else the one a tile last focused, else the first running
    /// one; `None` only when there is no agent to show.
    pub fn inspected_task(&self) -> Option<&ViewTask> {
        if let Some(t) = self.selected_task() {
            return Some(t);
        }
        if let Some(id) = self.last_inspected
            && let Some(t) = self.tasks.iter().find(|t| t.id == id)
        {
            return Some(t);
        }
        self.order()
            .into_iter()
            .map(|i| &self.tasks[i])
            .find(|t| t.is_live() || t.is_elsewhere())
    }

    /// What the window title names: the inspected agent, else the
    /// folder the view opened in (`GovRun · <this>`).
    pub fn title_subject(&self) -> String {
        match self.inspected_task() {
            Some(t) if !t.name.trim().is_empty() => t.name.clone(),
            _ => self
                .ctx
                .cwd
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default(),
        }
    }

    pub fn selected_task(&self) -> Option<&ViewTask> {
        let id = self.selected?;
        self.tasks.iter().find(|t| t.id == id)
    }

    fn selected_task_mut(&mut self) -> Option<&mut ViewTask> {
        let id = self.selected?;
        self.tasks.iter_mut().find(|t| t.id == id)
    }

    /// Opens the form on `engine`'s chip when it is one of the form's
    /// (the rail's engine words), else as [`App::open_form`] does.
    pub fn open_form_on(&mut self, engine: Option<govrun_core::EngineId>) {
        self.open_form();
        if let (Some(id), Some(form)) = (engine, &mut self.form)
            && let Some(i) = form
                .choices
                .iter()
                .position(|c| matches!(c, Choice::Engine(d) if d.id == id))
        {
            form.engine_idx = i;
        }
    }

    pub fn open_form(&mut self) {
        let mut form = Form::new(self.ctx.detected.clone());
        if !self.ctx.other_engines {
            // Other engines off: no engine to choose, so the form has no
            // engine row and opens on the model field.
            form.engines.clear();
            form.choices = vec![Choice::Native];
            form.engine_idx = 0;
        }
        // The form always starts on the harness; the engine the
        // repository already uses gets a `found .claude` chip instead.
        form.repo_marker = model::repo_marker(&self.ctx.cwd);
        form.field = form.first_field();
        self.form = Some(form);
        self.mark_dirty();
    }

    /// The names of the agents this view launched (running or ended): the
    /// only names a new agent's default must not repeat. Agents of earlier
    /// sessions found under the same HOME are history and take no name,
    /// so the view names an agent the way the harness alone does (`repo`)
    /// and `govrun agents` lists the same rows for both.
    pub fn names_here(&self) -> impl Iterator<Item = &str> {
        self.tasks
            .iter()
            .filter(|t| t.owned.is_some())
            .map(|t| t.name.as_str())
    }

    /// Launches a task in a new PTY through the same launch builder as the
    /// plain launcher, records `TaskStarted`, and selects it.
    pub fn launch(&mut self, spec: LaunchSpec) -> Result<Uuid, String> {
        let task_id = Uuid::new_v4();
        let ctx = &self.ctx;
        // No tile runs unrecorded: the audit folder must take a record.
        ctx.audit.check_writable().map_err(|e| {
            format!(
                "the audit folder {} cannot be written: {e}",
                ctx.audit.dir().display()
            )
        })?;
        let name = spec.name.clone().unwrap_or_else(|| {
            let base = govrun_core::default_agent_name(
                spec.prompt.as_deref(),
                &ctx.cwd.display().to_string(),
            );
            unique_name(&base, self.names_here())
        });
        let mut extra_env = ctx
            .app_link()
            .client()
            .map(|c| {
                vec![(
                    govrun_app::APP_URL_ENV.to_string(),
                    c.base_url().to_string(),
                )]
            })
            .unwrap_or_default();
        let native = spec.detected.id == govrun_core::EngineId::Native;
        // No model can run: the harness runs as its own screen in the
        // tile, so its setup card opens there (see [`LaunchSpec::setup`]).
        let setup = native && spec.setup;
        if native {
            // The native harness writes this task's audit rows itself, to
            // the file this view tails.
            extra_env.push((
                "GOVRUN_AUDIT_DIR".to_string(),
                ctx.audit.dir().display().to_string(),
            ));
            // In a tile the harness always draws its full screen (the
            // launcher's header and the column, open or collapsed to the
            // header strip, are the one place for context and cost).
            extra_env.push((HOSTED_ENV.to_string(), "1".to_string()));
            // Hosted by the launcher: the harness may say other engines
            // run from its rail (drawn by the harness, later).
            extra_env.push((HOSTED_HINT_ENV.to_string(), "1".to_string()));
            if ctx.manual_approve {
                extra_env.push((crate::AUTO_APPROVE_ENV.to_string(), "0".to_string()));
            } else if ctx.auto_approve {
                extra_env.push((crate::AUTO_APPROVE_ENV.to_string(), "1".to_string()));
            }
        }
        let req = LaunchRequest {
            task_id,
            cwd: ctx.cwd.clone(),
            model: Some(spec.model.clone()),
            prompt: spec.prompt.clone().filter(|p| !p.is_empty()),
            govrun_bin: ctx.govrun_bin.clone(),
            task_dir: ctx.data_dir.join("tasks").join(task_id.to_string()),
            non_interactive: false,
            engines_dir: ctx.data_dir.join("engines"),
            user_config: govrun_engines::UserConfigSources::from_env(),
            extra_env,
            name: Some(name.clone()),
            enforce: native && ctx.enforce,
        };
        let mut launch =
            govrun_engines::build_launch(&spec.detected, &req).map_err(|e| e.to_string())?;
        // No model given: the harness picks its own (its saved choice
        // and provider). The engines crate fills in the default model,
        // which would beat that choice, so it goes, before the user's own
        // flags (which keep any `--model` they gave).
        if setup && spec.model.trim().is_empty() {
            strip_model_args(&mut launch.argv);
        }
        if native {
            harness_args(&mut launch.argv, &spec.args);
            // `--no-lessons` given to the launcher holds for its tiles.
            if govrun_core::switches::no_lessons()
                && !launch.argv.iter().any(|a| a == "--no-lessons")
            {
                harness_args(&mut launch.argv, &["--no-lessons".to_string()]);
            }
        }
        if setup {
            setup_args(&mut launch.argv);
        }
        #[cfg(test)]
        {
            self.last_launch = Some(launch.clone());
        }
        // The native harness decides its own calls: enforced with
        // `--enforce` (or the policy's `enforce = true`), else observed.
        let enforced = if native {
            ctx.enforce
        } else {
            self.connected && !govrun_engines::launch_guarded(&launch)
        };

        // A Guard plugin on this machine serves the other engines; the
        // native harness gates its own calls, so it never reads observed
        // because of one.
        let guarded = !native && govrun_engines::launch_guarded(&launch);
        let observer = Observer::with_link(task_id, ctx.audit.clone(), ctx.app_link());
        // The app's rule count goes into the record, so the finished card
        // and `govrun summary` can still say `enforced · 0 rules`.
        let app_rules = ctx
            .app_link()
            .client()
            .and_then(|c| c.rule_count(&task_id.to_string()));
        // A setup launch records nothing: the harness records its own
        // task once its card yields a model, and a card left without one
        // never ran a task.
        if !setup {
            // A native tile names its session, so a resumed tile shows it.
            let session = native
                .then(|| self.tile_session(task_id, &spec.args))
                .flatten();
            observer.emit(EventKind::TaskStarted {
                engine: spec.detected.id,
                model: spec.model.clone(),
                cwd: ctx.cwd.display().to_string(),
                pid: Some(std::process::id()),
                enforced: Some(enforced),
                rules: app_rules.map(|n| n as u32),
                name: Some(name.clone()),
                session,
                continues: None,
            });
        }
        let finisher = observer.clone();
        // Set when the view hands its quit to the harness as Ctrl-C twice
        // (see [`App::stop_all_and_quit`]): a harness that then exits
        // 130 was stopped by the user, not interrupted.
        let quit_keys_sent = Arc::new(AtomicBool::new(false));
        let forwarded = quit_keys_sent.clone();
        let spawned = OwnedPty::spawn_reading(
            task_id,
            ctx.audit.clone(),
            &launch,
            &ctx.cwd,
            self.pane.0,
            self.pane.1,
            self.dirty.clone(),
            move |code, screen| {
                if !setup {
                    // Killed from outside (the view got SIGTERM or
                    // SIGHUP): interrupted, whatever the harness exited
                    // with and whether or not a turn ran.
                    let reason = if crate::owned::ended_abruptly(task_id) {
                        govrun_core::FinishReason::Interrupted
                    } else if forwarded.load(Ordering::Acquire) && code == crate::CTRL_C_EXIT {
                        govrun_core::FinishReason::StoppedByYou
                    } else {
                        govrun_core::FinishReason::from_exit_code(Some(code))
                    };
                    // A failure says why: the harness's error line from
                    // its screen, once its last output is read, redacted
                    // and cut as the exit line shows it.
                    let error = (reason == govrun_core::FinishReason::Failed)
                        .then(|| failure_on_screen(&screen.final_contents(FAILURE_READ_WAIT)))
                        .flatten();
                    finisher.finish_with(code, reason, FINISH_FLUSH, error);
                }
            },
        );
        let (owned, screen) = match spawned {
            Ok(s) => s,
            Err(e) => {
                // Close the task record so it does not look like it is
                // running elsewhere.
                if !setup {
                    observer.finish(1, FINISH_FLUSH);
                }
                return Err(e);
            }
        };
        // A setup task is never finalized by the view: nothing was
        // recorded for it, so nothing is closed (a signal or the quit
        // wait would otherwise leave a lone finish row).
        if setup {
            crate::owned::forget_pending(task_id);
        }

        let mut task = ViewTask::from_audit(task_id, ctx.audit.task_file(task_id));
        task.name = name;
        task.cwd = ctx.cwd.clone();
        task.branch = self.branch.clone();
        task.engine = spec.detected.id;
        task.effort = effort_arg(&spec.args);
        task.model = spec.model;
        task.visibility = launch.visibility;
        task.guard_plugin = guarded;
        task.enforced = Some(enforced);
        task.app_rules = app_rules;
        task.setup = setup;
        task.quit_keys_sent = quit_keys_sent;
        task.owned = Some(owned);
        task.screen = Some(screen);
        task.state = TaskState::Running {
            since: std::time::Instant::now(),
        };
        task.seq = self.next_seq;
        self.next_seq += 1;
        task.poll_audit();
        self.tasks.push(task);
        self.place_new(task_id);
        self.watch_git();
        if !launch.notices.is_empty() {
            self.message = Some(launch.notices.join(" · "));
        }
        self.mark_dirty();
        Ok(task_id)
    }

    /// The session a native tile launched with `args` runs in: a new one
    /// named after `task_id`, or with `--resume <id>` the session of the
    /// task it resumes (that task's recorded session, else its own id).
    /// `None` when the resumed task is not known here.
    fn tile_session(&self, task_id: Uuid, args: &[String]) -> Option<String> {
        let mut resume = None;
        for (i, a) in args.iter().enumerate() {
            if a == "--resume" {
                resume = args.get(i + 1).cloned();
            } else if let Some(v) = a.strip_prefix("--resume=") {
                resume = Some(v.to_string());
            }
        }
        let Some(prefix) = resume.map(|p| p.trim().to_ascii_lowercase()) else {
            return Some(task_id.to_string());
        };
        let mut found = self
            .tasks
            .iter()
            .filter(|t| !prefix.is_empty() && t.id.to_string().starts_with(&prefix));
        let (Some(t), None) = (found.next(), found.next()) else {
            return None;
        };
        t.recorded_session().or_else(|| Some(t.id.to_string()))
    }

    /// Owned tasks still running.
    pub fn running(&self) -> usize {
        // The session this launcher grew from is not stopped by a quit
        // (it goes back to its own terminal): never asked about.
        self.tasks
            .iter()
            .filter(|t| t.owned.is_some() && t.is_live() && !t.adopted)
            .count()
    }

    /// True once every owned task's finish is recorded.
    pub fn all_finished(&self) -> bool {
        self.tasks
            .iter()
            .filter(|t| !t.kept)
            .filter_map(|t| t.owned.as_ref())
            .all(|o| o.finish_recorded())
    }

    /// Stops every owned task with signals (tests; a quit hands a native
    /// harness its keys first, see [`App::stop_all_and_quit`]).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn stop_all(&mut self) {
        for t in &mut self.tasks {
            if let Some(o) = &mut t.owned {
                o.stop();
            }
        }
    }

    /// True when quit stopped task `id` while it was running.
    pub fn stopped_by_quit(&self, id: Uuid) -> bool {
        self.stopped_by_quit.contains(&id)
    }

    /// Resizes every owned task's PTY: tiled tasks to their pane, the rest
    /// to the focused pane's size (which is also what new PTYs open at).
    pub fn resize_panes(&mut self, l: &layout_mod::ViewLayout) {
        let visible = self.visible_tiles();
        let focused = visible
            .iter()
            .position(|(i, _)| *i == self.focus)
            .and_then(|k| l.pane_inner(k))
            .or_else(|| l.pane_inner(0));
        if let Some(r) = focused {
            self.pane = (r.height, r.width);
        }
        let mut sizes: Vec<(Uuid, (u16, u16))> = Vec::new();
        for (k, (_, id)) in visible.iter().enumerate() {
            if let (Some(id), Some(r)) = (id, l.pane_inner(k)) {
                sizes.push((*id, (r.height, r.width)));
            }
        }
        let default = self.pane;
        for t in &mut self.tasks {
            let (rows, cols) = sizes
                .iter()
                .find(|(id, _)| *id == t.id)
                .map_or(default, |(_, s)| *s);
            if let (Some(o), Some(s)) = (&mut t.owned, &t.screen)
                && o.exit_code().is_none()
            {
                o.resize(rows, cols, s);
            }
            if let (Some(o), Some(s)) = (&mut t.attach, &t.screen)
                && o.exit_code().is_none()
            {
                o.resize(rows, cols, s);
            }
        }
    }

    /// Reads new audit events for tasks that can still change. True when
    /// anything arrived.
    pub fn poll_audits(&mut self) -> bool {
        let mut any = false;
        for t in &mut self.tasks {
            let changing = t.owned.is_some() || matches!(t.state, TaskState::Elsewhere);
            if changing && t.poll_audit() {
                any = true;
            }
        }
        any |= self.follow_clears();
        any |= self.follow_app();
        any
    }

    /// The app started or stopped answering since the last look: the
    /// launcher's own state, and what it tells the tiles it starts, follow.
    fn follow_app(&mut self) -> bool {
        let link = self.ctx.app_link();
        // The launcher shows no per-switch line; the queue is only drained.
        let _ = link.take_events();
        let now = link.is_connected();
        let changed = now != self.connected;
        self.connected = now;
        changed
    }

    /// Tiles whose harness ran `/clear` follow it to the task it began
    /// (see [`ViewTask::awaits_follow`]): the new id takes the old one's
    /// place in the tiles, the selection and the home tile, and the old
    /// task is left to be found as its own finished record. True when one
    /// moved.
    fn follow_clears(&mut self) -> bool {
        let dir = self.ctx.audit.dir().to_path_buf();
        let now = SystemTime::now();
        let mut moved = Vec::new();
        for t in &mut self.tasks {
            if !t.awaits_follow() {
                continue;
            }
            let since = t.finished_at.map_or(now, SystemTime::from);
            if now.duration_since(since).unwrap_or_default() > model::FOLLOW_WINDOW {
                continue;
            }
            if let Some(f) = model::continued_by(&dir, t.id, t.owner_pid, since) {
                let old = t.id;
                t.follow(f.id, f.path);
                t.poll_audit();
                moved.push((old, t.id));
            }
        }
        for (old, new) in &moved {
            let (old, new) = (*old, *new);
            // The new task found meanwhile as running elsewhere: the
            // tile's record is the one kept.
            let mut kept = false;
            self.tasks.retain(|t| {
                if t.id != new {
                    return true;
                }
                let tile = t.owned.is_some() || t.attach.is_some();
                let keep = tile && !kept;
                kept |= keep;
                keep
            });
            for slot in self.tiles.iter_mut().filter(|s| **s == Some(old)) {
                *slot = Some(new);
            }
            for id in [
                &mut self.selected,
                &mut self.home_task,
                &mut self.last_inspected,
            ] {
                if *id == Some(old) {
                    *id = Some(new);
                }
            }
            if let Some((id, _)) = &mut self.column_row
                && *id == old
            {
                *id = new;
            }
            if let Some(v) = self.card_scroll.remove(&old) {
                self.card_scroll.insert(new, v);
            }
            self.rejected.remove(&old);
        }
        if !moved.is_empty() {
            self.mark_dirty();
        }
        !moved.is_empty()
    }

    /// Moves owned tasks between running, idle and finished. A task whose
    /// reader or waiter thread panicked is marked finished with a notice.
    pub fn refresh_owned(&mut self) -> bool {
        let mut any = false;
        let mut failed = false;
        let mut ended = false;
        for t in &mut self.tasks {
            // A pulled-in screen that detached, or whose harness ended:
            // the tile shows the agent's card again.
            if t.attach.as_ref().is_some_and(|a| a.exit_code().is_some()) {
                t.attach = None;
                t.screen = None;
                any = true;
                ended = true;
            }
            let was_live = t.is_live();
            let changed = t.refresh_owned();
            ended |= was_live && !t.is_live();
            if changed && was_live && t.owned.as_ref().is_some_and(|o| o.failed()) {
                failed = true;
            }
            any |= changed;
            // A quiet pane whose last lines are a harness prompt is
            // waiting for the user.
            let waiting = match (&t.state, &t.screen) {
                (TaskState::Idle { .. }, Some(screen)) => {
                    model::prompt_line(&lock(screen).screen().contents())
                }
                _ => None,
            };
            if waiting != t.waiting {
                t.waiting = waiting;
                any = true;
            }
        }
        // A task that ends keeps its pane where it is; terminal mode on it
        // ends with it.
        if ended {
            self.settle_typing();
            self.watch_git();
        }
        if failed {
            let detail = crate::term::take_thread_panic()
                .map(|m| format!(": {m}"))
                .unwrap_or_default();
            self.message = Some(format!("engine reader failed{detail}"));
        }
        any
    }

    /// Picks up tasks other govrun processes started, and settles tasks
    /// running elsewhere that went quiet.
    pub fn discover(&mut self) {
        let files = model::list_audit_files(self.ctx.audit.dir());
        let mut changed = false;
        for (rank, f) in files.iter().enumerate() {
            let dir = self.socket_dir.clone();
            // A harness whose launcher closed but that kept running on
            // another screen still answers on its socket: running
            // elsewhere, not orphaned.
            let listening = |t: &ViewTask| {
                !t.finish_recorded
                    && dir
                        .as_deref()
                        .is_some_and(|d| govrun_engines::screens::exists(d, t.id))
            };
            if let Some(t) = self.tasks.iter_mut().find(|t| t.id == f.id) {
                let was_elsewhere = matches!(t.state, TaskState::Elsewhere);
                if was_elsewhere {
                    t.classify(f.mtime);
                }
                if (was_elsewhere || t.orphaned) && t.owned.is_none() && listening(t) {
                    t.orphaned = false;
                    t.state = TaskState::Elsewhere;
                }
                continue;
            }
            if rank >= RAIL_CAP || self.rejected.get(&f.id) == Some(&(f.size, f.mtime)) {
                continue;
            }
            match model::load_task(f) {
                // Cleared off the rail with `c`, and not written since.
                Some(t)
                    if matches!(t.state, TaskState::Finished { .. })
                        && self.cleared_at.is_some_and(|c| f.mtime <= c) =>
                {
                    self.rejected.insert(f.id, (f.size, f.mtime));
                }
                Some(mut t) => {
                    if t.orphaned && listening(&t) {
                        t.orphaned = false;
                        t.state = TaskState::Elsewhere;
                    }
                    if t.orphaned && t.owner_pid.is_some() && !crate::term::log_mentions(t.id) {
                        crate::term::log_line(
                            &[t.id],
                            &format!(
                                "found orphaned: launcher pid {} is gone and no finish is recorded",
                                t.owner_pid.unwrap_or_default()
                            ),
                        );
                    }
                    self.rejected.remove(&f.id);
                    self.tasks.push(t);
                    changed = true;
                }
                None => {
                    self.rejected.insert(f.id, (f.size, f.mtime));
                }
            }
        }
        // The quiet time of tasks running elsewhere keeps counting.
        changed |= self
            .tasks
            .iter()
            .any(|t| matches!(t.state, TaskState::Elsewhere));
        // An empty tile takes a running agent, never a previous
        // session's (DONE is picked with a click).
        if self.selected.is_none() && self.form.is_none() {
            let first = self
                .order()
                .into_iter()
                .find(|&i| self.tasks[i].is_live() || self.tasks[i].is_elsewhere())
                .map(|i| self.tasks[i].id);
            if first.is_some() {
                self.show_in_focus(first);
            }
        }
        self.watch_git();
        if changed {
            self.mark_dirty();
        }
    }

    /// The rail's shape: each agent in rail order with its section and
    /// whether DONE is open. When it changes, cards moved rows.
    pub fn rail_signature(&self) -> Vec<(Uuid, u8)> {
        let open = self.history_expanded();
        let mut sig: Vec<(Uuid, u8)> = self
            .order()
            .into_iter()
            .map(|i| {
                let t = &self.tasks[i];
                let section = match t.state {
                    TaskState::Running { .. } | TaskState::Idle { .. } => 0,
                    TaskState::Elsewhere => 1,
                    TaskState::Finished { .. } => 2,
                };
                (t.id, section)
            })
            .collect();
        sig.push((Uuid::nil(), u8::from(open)));
        sig
    }

    /// True when the rail's DONE section shows its cards: as `h` set it,
    /// else collapsed while any agent runs (in this window or another) and
    /// expanded when the rail would otherwise be empty.
    pub fn history_expanded(&self) -> bool {
        self.history_open
            .unwrap_or_else(|| !self.tasks.iter().any(|t| t.is_live() || t.is_elsewhere()))
    }

    /// The agents `j`/`k` walk, in rail order: those running (here or in
    /// another window), then the finished ones only while DONE is
    /// expanded. A previous session's agent is never picked into a tile
    /// from a collapsed DONE.
    fn walk_order(&self) -> Vec<usize> {
        let open = self.history_expanded();
        self.order()
            .into_iter()
            .filter(|&i| {
                let t = &self.tasks[i];
                t.is_live() || t.is_elsewhere() || open
            })
            .collect()
    }

    fn move_selection(&mut self, down: bool) {
        let order = self.walk_order();
        if order.is_empty() {
            return;
        }
        let pos = self
            .selected
            .and_then(|id| order.iter().position(|&i| self.tasks[i].id == id));
        let next = match (pos, down) {
            (None, _) => 0,
            (Some(p), true) => (p + 1).min(order.len() - 1),
            (Some(p), false) => p.saturating_sub(1),
        };
        let id = self.tasks[order[next]].id;
        self.pick(id);
    }

    fn request_quit(&mut self) {
        let running = self.running();
        if running == 0 {
            self.close_adopted();
            self.quit = true;
        } else if self.quit_armed.is_some() {
            self.stop_all_and_quit();
        } else {
            self.quit_armed = Some(running);
        }
    }

    /// Ctrl-C at `now`, wherever the input focus is. The second within
    /// [`DOUBLE_CTRL_C`] quits, stopping this window's agents as a
    /// confirmed `q` does. The first says so in the footer
    /// ([`CTRL_C_HINT`]) and, while typing into an agent, still goes to
    /// that agent, so a focused pane keeps its Ctrl-C.
    pub fn ctrl_c_at(&mut self, key: &KeyEvent, now: Instant) {
        if self
            .last_ctrl_c
            .is_some_and(|t| now.saturating_duration_since(t) < DOUBLE_CTRL_C)
        {
            self.last_ctrl_c = None;
            self.quit_by_ctrl_c = true;
            self.stop_all_and_quit();
            return;
        }
        self.last_ctrl_c = Some(now);
        if self.typing
            && self.form.is_none()
            && !self.help_open
            && let Some(bytes) = key_to_bytes(key, self.modes().0)
        {
            if let Some(id) = self.selected {
                self.scroll_pane(id, None);
            }
            self.send(&bytes);
        }
    }

    /// True when the first Ctrl-C went into the focused tile and that tile
    /// shows [`CTRL_C_HINT`] itself: typing into the native harness (its
    /// session, or its setup card), which prints the same words on its
    /// own screen. The footer then keeps its line, so the hint is never
    /// on the screen twice.
    pub fn tile_shows_ctrl_c_hint(&self) -> bool {
        self.typing
            && self.form.is_none()
            && !self.help_open
            && self.selected.is_some_and(|id| self.is_native(id))
    }

    /// True while the first Ctrl-C's window is open at `now` (the footer
    /// shows [`CTRL_C_HINT`], unless [`App::tile_shows_ctrl_c_hint`]).
    pub fn ctrl_c_pending(&self, now: Instant) -> bool {
        self.last_ctrl_c
            .is_some_and(|t| now.saturating_duration_since(t) < DOUBLE_CTRL_C)
    }

    /// Closes the first Ctrl-C's window once it has passed, so the hint
    /// goes away. True when it did (a repaint is due).
    pub fn expire_ctrl_c(&mut self, now: Instant) -> bool {
        if self.last_ctrl_c.is_some() && !self.ctrl_c_pending(now) {
            self.last_ctrl_c = None;
            return true;
        }
        false
    }

    /// Stops every agent this window runs and quits. A native harness
    /// gets the quit as its own keys, Ctrl-C twice, and ends itself the
    /// way the harness alone does: `completed` and exit 0 while no turn
    /// runs, `stopped by you` and 130 when one was cut; its finish row
    /// says which. Another engine is stopped with signals and recorded
    /// `stopped by you`. A harness that has not ended after
    /// [`QUIT_KEYS_WAIT`] is stopped like the others (see
    /// [`App::escalate_quit`]).
    fn stop_all_and_quit(&mut self) {
        let shared = self.shared_harnesses();
        if !shared.is_empty() {
            self.keep_ask = Some(shared);
            self.mark_dirty();
            return;
        }
        self.quit_stopping_all();
    }

    /// The harnesses launched here, still running, that other terminals
    /// show too (asked afresh where a socket answers).
    fn shared_harnesses(&mut self) -> Vec<Uuid> {
        let dir = self.socket_dir.clone();
        let mut out = Vec::new();
        for t in &mut self.tasks {
            if t.kept
                || t.adopted
                || t.owned.is_none()
                || !t.is_live()
                || t.engine != govrun_core::EngineId::Native
            {
                continue;
            }
            if let Some(d) = &dir
                && let Some(sizes) = govrun_engines::screens::query_screens(d, t.id)
            {
                t.screens = sizes.len();
            }
            if t.screens > 1 {
                out.push(t.id);
            }
        }
        out
    }

    /// The answer to [`keep_question`]: `Some(true)` keeps those agents
    /// running on their other screens, `Some(false)` stops them with the
    /// rest, `None` goes back to the view.
    fn answer_keep(&mut self, keep: Option<bool>) {
        let Some(ids) = self.keep_ask.take() else {
            return;
        };
        match keep {
            None => {
                self.quit_by_ctrl_c = false;
                self.quit_armed = None;
            }
            Some(keep) => {
                if keep {
                    for t in &mut self.tasks {
                        if ids.contains(&t.id) {
                            t.kept = true;
                            // The harness records its own finish now.
                            crate::owned::forget_pending(t.id);
                        }
                    }
                }
                self.quit_stopping_all();
            }
        }
        self.mark_dirty();
    }

    /// Quits, stopping every agent launched here but the ones kept.
    fn quit_stopping_all(&mut self) {
        self.stopped_by_quit = self
            .tasks
            .iter()
            .filter(|t| t.owned.is_some() && t.is_live() && !t.kept)
            .map(|t| t.id)
            .collect();
        let native: HashSet<Uuid> = self
            .tasks
            .iter()
            .filter(|t| t.engine == govrun_core::EngineId::Native)
            .map(|t| t.id)
            .collect();
        for t in &mut self.tasks {
            if !t.is_live() || t.kept {
                continue;
            }
            let Some(o) = &mut t.owned else {
                continue;
            };
            // The session this launcher grew from: see `close_adopted`.
            if t.adopted {
                o.stop();
                continue;
            }
            if native.contains(&t.id) {
                t.quit_keys_sent.store(true, Ordering::Release);
                for _ in 0..2 {
                    o.write(CTRL_C_BYTES);
                    #[cfg(test)]
                    self.sent.push(CTRL_C_BYTES.to_vec());
                }
            } else {
                t.stopped_by_user = true;
                crate::owned::record_stopped(t.id);
                o.stop();
            }
        }
        self.quit = true;
    }

    /// True when this launcher may let go of the terminal for
    /// `/launcher off`: it grew from a harness whose session is its home
    /// tile, and no other session runs here or is attached here.
    pub fn release_ok(&self) -> bool {
        let Some(home) = self.home_task else {
            return false;
        };
        self.tasks.iter().any(|t| t.id == home && t.adopted)
            && !self
                .tasks
                .iter()
                .any(|t| t.id != home && ((t.owned.is_some() && t.is_live()) || t.attach.is_some()))
    }

    /// Answers the `/launcher off` requests waiting from the session this
    /// launcher grew from: yes when [`App::release_ok`] (its tile closes,
    /// the session goes on in the harness's own terminal, the launcher
    /// quits as `q` quits it), else no and the harness says why. True when
    /// one was answered.
    pub fn poll_release(&mut self) -> bool {
        let mut asked = Vec::new();
        if let Some(rx) = &self.ctx.release {
            while let Ok(reply) = rx.try_recv() {
                asked.push(reply);
            }
        }
        let any = !asked.is_empty();
        for reply in asked {
            let ok = !self.quit && self.release_ok();
            if reply.send(ok).is_ok() && ok {
                self.close_adopted();
                self.quit = true;
            }
        }
        any
    }

    /// The session this launcher grew from: its screen here closes and the
    /// session goes on in the harness's own terminal.
    fn close_adopted(&mut self) {
        for t in &mut self.tasks {
            if t.adopted
                && t.is_live()
                && let Some(o) = &mut t.owned
            {
                o.stop();
            }
        }
    }

    /// While quitting: a native harness that got its Ctrl-C twice and is
    /// still running after the wait is stopped like any other engine and
    /// recorded `stopped by you`. True when one was.
    pub fn escalate_quit(&mut self) -> bool {
        let mut any = false;
        for t in &mut self.tasks {
            if !t.quit_keys_sent.load(Ordering::Acquire) || t.stopped_by_user || !t.is_live() {
                continue;
            }
            if let Some(o) = &mut t.owned {
                t.stopped_by_user = true;
                crate::owned::record_stopped(t.id);
                o.stop();
                any = true;
            }
        }
        any
    }

    /// True once the view handed its quit to task `id` as Ctrl-C twice.
    pub fn quit_keys_sent_to(&self, id: Uuid) -> bool {
        self.tasks
            .iter()
            .any(|t| t.id == id && t.quit_keys_sent.load(Ordering::Acquire))
    }

    /// A key in GovRun mode: plain keys drive the view and never reach an
    /// agent.
    fn govrun_key(&mut self, key: &KeyEvent) {
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return;
        }
        // `[` and `]`: the column narrower or wider while it has the
        // keys, else the rail.
        if let KeyCode::Char(c @ ('[' | ']')) = key.code {
            let rule = if self.column_focus().is_some() {
                Rule::Column
            } else {
                Rule::Rail
            };
            self.nudge(rule, c == ']');
            self.quit_armed = None;
            return;
        }
        if self.column_key(key) {
            self.quit_armed = None;
            return;
        }
        match key.code {
            KeyCode::Tab => self.tab_key(true),
            KeyCode::BackTab => self.tab_key(false),
            KeyCode::Char('n') => self.open_form(),
            // j/k walk the rail and re-bind the focused tile; the arrows
            // only move focus between tiles.
            KeyCode::Char('j') => self.move_selection(true),
            KeyCode::Char('k') => self.move_selection(false),
            KeyCode::Left | KeyCode::Right | KeyCode::Up | KeyCode::Down => {
                self.move_focus(key.code)
            }
            KeyCode::Enter => self.enter_terminal(),
            KeyCode::Char('w') => self.watch_key(),
            KeyCode::Char('g') => self.governance_key(),
            KeyCode::Char('i') => self.inspector_collapsed = !self.inspector_collapsed,
            KeyCode::Char('s') => self.split(),
            KeyCode::Char('z') => self.zoom = !self.zoom,
            KeyCode::Char('x') => self.stop_focused(),
            KeyCode::Char('?') => self.help_open = !self.help_open,
            KeyCode::Char('h') => self.history_open = Some(!self.history_expanded()),
            KeyCode::Char('c') => self.clear_rail(),
            KeyCode::Char('t') => {
                if let Some(id) = self.selected {
                    self.open_in_terminal(id);
                }
            }
            KeyCode::Char('a') => {
                if let Some(id) = self.selected {
                    self.pull_in(id);
                }
            }
            KeyCode::Char('r') => {
                if let Some(id) = self.selected {
                    self.resume_here(id);
                }
            }
            KeyCode::Char('q') => {
                self.request_quit();
                return;
            }
            // A letter with no binding on a mirrored tile would type
            // nowhere: say where to type instead of dropping it.
            KeyCode::Char(_) if self.focused_tile_is_elsewhere() => {
                self.message = Some(ELSEWHERE_HINT.to_string());
            }
            _ => {}
        }
        self.quit_armed = None;
    }

    /// `x`: stops the focused agent, or closes its pane when nothing runs
    /// there. A native harness gets Ctrl-C twice, as a quit hands it, and
    /// ends itself: `completed` and exit 0 while idle, `stopped by you`
    /// and 130 when a turn was cut (its finish row says which, with the
    /// code); one still running after [`QUIT_KEYS_WAIT`] is stopped with
    /// signals ([`App::escalate_stops`]). Another engine is stopped with
    /// signals and recorded `stopped by you`.
    fn stop_focused(&mut self) {
        // A pulled-in screen: `x` detaches it; the harness keeps running
        // in its own window.
        if let Some(t) = self.selected_task_mut()
            && let Some(mut a) = t.attach.take()
        {
            a.stop();
            t.screen = None;
            let name = govrun_tui::sanitize(&t.name);
            self.message = Some(format!("detached from {name} · it keeps running"));
            self.settle_typing();
            return;
        }
        let live = self.selected_task().is_some_and(|t| t.is_live());
        if live {
            let native = self.selected.is_some_and(|id| self.is_native(id));
            let mut keys_sent = false;
            if let Some(t) = self.selected_task_mut()
                && let Some(o) = &mut t.owned
            {
                if native {
                    if !t.quit_keys_sent.swap(true, Ordering::AcqRel) {
                        t.keys_sent_at = Some(Instant::now());
                        for _ in 0..2 {
                            o.write(CTRL_C_BYTES);
                        }
                        keys_sent = true;
                    }
                } else {
                    t.stopped_by_user = true;
                    crate::owned::record_stopped(t.id);
                    o.stop();
                }
            }
            #[cfg(test)]
            if keys_sent {
                self.sent
                    .extend([CTRL_C_BYTES.to_vec(), CTRL_C_BYTES.to_vec()]);
            }
            #[cfg(not(test))]
            let _ = keys_sent;
        } else {
            self.close_focused_tile();
        }
    }

    /// A native harness `x` handed Ctrl-C twice that is still running
    /// [`QUIT_KEYS_WAIT`] later (at `now`) is stopped like any other
    /// engine and recorded `stopped by you`. True when one was.
    pub fn escalate_stops(&mut self, now: Instant) -> bool {
        let mut any = false;
        for t in &mut self.tasks {
            let due = t
                .keys_sent_at
                .is_some_and(|at| now.saturating_duration_since(at) >= QUIT_KEYS_WAIT);
            if !due || t.stopped_by_user || !t.is_live() {
                continue;
            }
            if let Some(o) = &mut t.owned {
                t.stopped_by_user = true;
                crate::owned::record_stopped(t.id);
                o.stop();
                any = true;
            }
        }
        any
    }

    fn form_key(&mut self, key: &KeyEvent) -> FormAction {
        let Some(form) = &mut self.form else {
            return FormAction::None;
        };
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => return FormAction::Close,
            KeyCode::Enter => return FormAction::Launch,
            KeyCode::Tab | KeyCode::Down => form.step_field(true),
            KeyCode::BackTab | KeyCode::Up => form.step_field(false),
            // The arrows change the engine only on the engine row; in a
            // text field they do nothing, so a typo fix never changes the
            // engine.
            KeyCode::Left if form.field == 0 && form.engine_row() => form.cycle_engine(false),
            KeyCode::Right if form.field == 0 && form.engine_row() => form.cycle_engine(true),
            KeyCode::Char(' ') if form.field == 0 && form.engine_row() => form.cycle_engine(true),
            KeyCode::Backspace => {
                if let Some(t) = form.text() {
                    t.pop();
                }
            }
            KeyCode::Char('u') if ctrl => {
                if let Some(t) = form.text() {
                    t.clear();
                }
            }
            // Where it starts: a tile here, or a new terminal window.
            KeyCode::Char('t') if ctrl => form.window = !form.window,
            KeyCode::Char(c) if !ctrl => {
                // Typing on the engine row starts the model.
                if form.field == 0 {
                    form.field = 1;
                }
                if let Some(t) = form.text() {
                    t.push(c);
                }
            }
            _ => {}
        }
        form.error = None;
        FormAction::None
    }

    fn submit_form(&mut self) {
        let Some(form) = &self.form else { return };
        let detected = match form.choose() {
            Ok(d) => d,
            Err(e) => {
                if let Some(f) = &mut self.form {
                    f.error = Some(e);
                }
                return;
            }
        };
        let model = match form.model.trim() {
            "" if detected.id == govrun_core::EngineId::Native => {
                govrun_core::NATIVE_DEFAULT_MODEL.to_string()
            }
            m => m.to_string(),
        };
        // The name the form showed as its default goes with the launch,
        // so the agent is named after the prompt it was given.
        let name = form.launch_name(&self.ctx.cwd, self.names_here());
        if form.window {
            let prompt = form.prompt.trim().to_string();
            let explicit_model = !form.model.trim().is_empty();
            return self.start_in_window(
                detected.id,
                explicit_model.then_some(model),
                &name,
                &prompt,
            );
        }
        let spec = LaunchSpec {
            detected,
            model,
            prompt: Some(form.prompt.trim().to_string()),
            name: Some(name),
            args: Vec::new(),
            setup: false,
        };
        match self.launch(spec) {
            // The new agent is focused in GovRun mode: its output shows,
            // and Enter types into it.
            Ok(_) => self.form = None,
            Err(e) => {
                if let Some(f) = &mut self.form {
                    f.error = Some(e);
                }
            }
        }
    }

    /// Sends bytes to the selected agent when it runs here. Never blocks:
    /// when the engine is not reading, the bytes are dropped and a notice
    /// shows.
    fn send(&mut self, bytes: &[u8]) {
        #[cfg(test)]
        self.sent.push(bytes.to_vec());
        if let Some(t) = self.selected_task()
            && t.shows_screen()
            && let Some(o) = t.input_pty()
            && !o.write(bytes)
        {
            self.message = Some("engine not reading input; keystroke dropped".to_string());
        }
    }

    /// Terminal-side modes of the selected task's screen: application
    /// cursor keys and bracketed paste.
    fn modes(&self) -> (bool, bool) {
        self.selected_task()
            .and_then(|t| t.screen.as_ref())
            .map(|s| {
                let p = lock(s);
                (
                    p.screen().application_cursor(),
                    p.screen().bracketed_paste(),
                )
            })
            .unwrap_or((false, false))
    }

    /// Handles one terminal input event.
    pub fn on_event(&mut self, ev: TermEvent) {
        match ev {
            TermEvent::Key(key) => {
                if key.kind == KeyEventKind::Release {
                    return;
                }
                // A key lets a held block's face go.
                self.reactions
                    .retain(|_, r| r.state != govrun_mascot::WardenState::Blocked);
                self.message = None;
                if self.keep_ask.is_some() {
                    match key.code {
                        KeyCode::Char('y') | KeyCode::Char('Y') => self.answer_keep(Some(true)),
                        KeyCode::Char('n') | KeyCode::Char('N') => self.answer_keep(Some(false)),
                        KeyCode::Char('c') if is_ctrl_c(&key) => self.answer_keep(Some(false)),
                        KeyCode::Esc => self.answer_keep(None),
                        _ => {}
                    }
                } else if is_ctrl_c(&key) {
                    // A held key's repeats never count as the second.
                    if key.kind != KeyEventKind::Repeat {
                        self.quit_armed = None;
                        self.ctrl_c_at(&key, Instant::now());
                    }
                } else if self.help_open {
                    // Esc or ? closes the overlay; q quits from it.
                    match key.code {
                        KeyCode::Esc | KeyCode::Char('?') => {
                            self.help_open = false;
                            self.help_scroll = 0;
                        }
                        KeyCode::Down | KeyCode::Char('j') => self.help_scroll += 1,
                        KeyCode::Up | KeyCode::Char('k') => {
                            self.help_scroll = self.help_scroll.saturating_sub(1)
                        }
                        KeyCode::Char('q') => {
                            self.help_open = false;
                            self.request_quit();
                        }
                        _ => {}
                    }
                } else if self.form.is_some() {
                    self.quit_armed = None;
                    match self.form_key(&key) {
                        FormAction::Close => self.form = None,
                        FormAction::Launch => self.submit_form(),
                        FormAction::None => {}
                    }
                } else if self.typing {
                    // Terminal mode: every key is the agent's, except the
                    // one that comes back.
                    if is_back_key(&key) {
                        self.typing = false;
                    } else if let Some(bytes) = key_to_bytes(&key, self.modes().0) {
                        if let Some(id) = self.selected {
                            self.scroll_pane(id, None);
                        }
                        self.send(&bytes);
                    }
                } else if is_back_key(&key) {
                    // Ctrl-G toggles both ways: from the rail it goes back
                    // into the focused agent, as Enter does.
                    self.quit_armed = None;
                    self.enter_terminal();
                } else {
                    self.govrun_key(&key);
                }
            }
            TermEvent::Paste(text) => {
                if let Some(form) = &mut self.form {
                    if let Some(t) = form.text() {
                        t.push_str(&text.replace(['\r', '\n'], " "));
                    }
                } else if self.typing {
                    let bracketed = self.modes().1;
                    self.send(&paste_to_bytes(&text, bracketed));
                } else {
                    self.message = Some(match self.typing_target() {
                        Some(n) => format!(
                            "paste dropped · Enter to type into {}, then paste",
                            govrun_tui::sanitize(&n)
                        ),
                        None => "paste dropped · no agent to type into here".to_string(),
                    });
                }
            }
            TermEvent::Mouse(m) => {
                self.on_mouse(m);
                return;
            }
            TermEvent::Resize(cols, rows) => {
                self.cols = cols;
                self.set_terminal_rows(rows);
                // The targets moved: a drag in flight is dropped.
                self.drag = None;
            }
            _ => {}
        }
        self.mark_dirty();
    }

    /// The target under column `x`, row `y` in the last frame.
    pub fn hit(&self, x: u16, y: u16) -> Option<Target> {
        self.hits.at(x, y)
    }

    /// Handles one mouse event: clicks act, the pointer highlights, the
    /// wheel scrolls. In terminal mode, clicks and the wheel inside the
    /// focused pane go to the agent when it asked for mouse reports.
    pub fn on_mouse(&mut self, ev: MouseEvent) {
        let target = self.hit(ev.column, ev.row);
        if self.drag_mouse(&ev, target) {
            return;
        }
        let in_focused = self.typing && target == Some(Target::Pane(self.focus));
        match ev.kind {
            MouseEventKind::Moved | MouseEventKind::Drag(_) => {
                let on_focused = target == Some(Target::Pane(self.focus));
                if on_focused && matches!(ev.kind, MouseEventKind::Drag(_)) && self.mouse_forwarded
                {
                    self.forward_mouse(&ev);
                    return;
                }
                let hover = target.filter(|t| {
                    matches!(
                        t,
                        Target::RailCard(_)
                            | Target::DoneToggle
                            | Target::Tab(_)
                            | Target::HiddenTab(_)
                            | Target::NewTab
                            | Target::NewAgent(_)
                            | Target::Footer(_)
                            | Target::Pane(_)
                            | Target::RailRule
                            | Target::ColumnRule
                    )
                });
                if hover != self.hover {
                    self.hover = hover;
                    self.mark_dirty();
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if in_focused && !self.help_open {
                    self.mouse_forwarded = self.forward_mouse(&ev);
                } else {
                    self.message = None;
                    // A rule pressed: a resize, or its default again on
                    // a double-click.
                    if let Some(rule) = rule_of(target)
                        && !self.help_open
                    {
                        self.press_rule(rule, ev.column, Instant::now());
                        self.mark_dirty();
                        return;
                    }
                    // A card pressed may be dragged next.
                    if let Some(Target::RailCard(id)) = target
                        && !self.help_open
                        && self.form.is_none()
                    {
                        self.drag = Some(Drag::Pressed(id));
                    }
                    self.click(target);
                    // A click in a pane focuses it and reaches its agent
                    // (when it asked for mouse reports), in GovRun mode.
                    if !self.help_open
                        && self.form.is_none()
                        && matches!(target, Some(Target::Pane(i)) if i == self.focus)
                    {
                        self.mouse_forwarded = self.forward_mouse(&ev);
                    }
                    self.mark_dirty();
                }
            }
            MouseEventKind::Down(_) => {
                if in_focused {
                    self.mouse_forwarded = self.forward_mouse(&ev);
                }
            }
            MouseEventKind::Up(_) => {
                if self.mouse_forwarded {
                    self.forward_mouse(&ev);
                    self.mouse_forwarded = false;
                }
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let up = ev.kind == MouseEventKind::ScrollUp;
                self.wheel(target, up, &ev);
                self.mark_dirty();
            }
            _ => {}
        }
    }

    /// The drag of a rail card: a drag with the left button carries it
    /// (the card highlights, the target under it too), the release drops
    /// it. True when the event was the drag's.
    fn drag_mouse(&mut self, ev: &MouseEvent, target: Option<Target>) -> bool {
        let Some(drag) = self.drag else {
            return false;
        };
        if let Drag::Rule {
            which,
            from_x,
            from_w,
        } = drag
        {
            return self.rule_drag(ev, which, from_x, from_w);
        }
        let Some(id) = drag.id() else {
            return false;
        };
        match ev.kind {
            MouseEventKind::Drag(MouseButton::Left) => {
                let next = Drag::Dragging { id, over: target };
                if self.drag != Some(next) {
                    self.drag = Some(next);
                    self.mark_dirty();
                }
                true
            }
            MouseEventKind::Up(_) => {
                self.drag = None;
                if let Drag::Dragging { id, over } = drag {
                    match drop_action(over) {
                        DropAction::NewTerminal => self.open_in_terminal(id),
                        DropAction::PullIn => self.pull_in(id),
                        DropAction::Cancel => {}
                    }
                    self.mark_dirty();
                    return true;
                }
                false
            }
            MouseEventKind::Moved => false,
            _ => {
                self.drag = None;
                self.mark_dirty();
                false
            }
        }
    }

    /// The frame's layout at the current size (`None` when too small).
    fn current_layout(&self) -> Option<layout_mod::ViewLayout> {
        let rows = if self.rows >= layout_mod::MIN_ROWS {
            self.rows
        } else {
            40
        };
        layout_mod::compute(
            ratatui::layout::Rect::new(0, 0, self.cols, rows),
            self.layout_opts_at(self.cols),
        )
    }

    /// The width `rule`'s side is drawn at now: the rail (its preference
    /// resolved where it is hidden or slim), the column (`None`: none).
    fn side_width(&self, rule: Rule) -> Option<u16> {
        let l = self.current_layout()?;
        match rule {
            Rule::Rail if l.rail.width > layout_mod::RAIL_WIDTH_SLIM => Some(l.rail.width),
            Rule::Rail => {
                let shown = self.column_shown(self.cols);
                Some(layout_mod::resolve_widths(self.cols, self.widths, shown).0)
            }
            Rule::Column => l.column.map(|c| c.width),
        }
    }

    /// Sets `rule`'s side to `w` columns (clamped, then as the layout
    /// resolves it at this size); `None`, or the width the terminal gives
    /// by default, keeps the default.
    fn set_side(&mut self, rule: Rule, w: Option<u16>) {
        let cols = self.cols;
        match rule {
            Rule::Rail => self.widths.rail = w.map(layout_mod::clamp_rail),
            Rule::Column => self.widths.column = w.map(layout_mod::clamp_column),
        }
        // What is drawn is what is kept: a preference the panes made give
        // way is kept at the width it was drawn at.
        if w.is_some()
            && let Some(drawn) = self.side_width(rule)
        {
            match rule {
                Rule::Rail => self.widths.rail = Some(drawn),
                Rule::Column => self.widths.column = Some(drawn),
            }
        }
        let default_rail = layout_mod::rail_width(cols);
        let default_column = layout_mod::column_width(cols);
        if self.widths.rail == Some(default_rail) {
            self.widths.rail = None;
        }
        if self.widths.column.is_some() && self.widths.column == default_column {
            self.widths.column = None;
        }
        self.mark_dirty();
    }

    /// A left-press on `rule` at column `x`: starts a resize, or (the
    /// second press within [`DOUBLE_CLICK`]) puts that side back to its
    /// default width.
    fn press_rule(&mut self, rule: Rule, x: u16, now: Instant) {
        let double = self
            .rule_pressed
            .is_some_and(|(r, at)| r == rule && now.saturating_duration_since(at) <= DOUBLE_CLICK);
        if double {
            self.rule_pressed = None;
            self.drag = None;
            self.set_side(rule, None);
            self.widths_changed = Some(Instant::now());
            return;
        }
        self.rule_pressed = Some((rule, now));
        let Some(from_w) = self.side_width(rule) else {
            return;
        };
        self.drag = Some(Drag::Rule {
            which: rule,
            from_x: x,
            from_w,
        });
    }

    /// A rule's drag: each move sets the side from the pointer, the
    /// release keeps it (one [`App::take_width_change`]). True: the
    /// event was the drag's.
    fn rule_drag(&mut self, ev: &MouseEvent, rule: Rule, from_x: u16, from_w: u16) -> bool {
        match ev.kind {
            MouseEventKind::Drag(MouseButton::Left) => {
                let moved = i32::from(ev.column) - i32::from(from_x);
                let w = match rule {
                    Rule::Rail => i32::from(from_w) + moved,
                    Rule::Column => i32::from(from_w) - moved,
                };
                let w = u16::try_from(w.max(0)).unwrap_or(0);
                self.set_side(rule, Some(w));
                true
            }
            MouseEventKind::Up(_) => {
                self.drag = None;
                if self.side_width(rule) != Some(from_w) {
                    self.widths_changed = Some(Instant::now());
                    // A drag is not the first press of a double-click.
                    self.rule_pressed = None;
                }
                self.mark_dirty();
                true
            }
            MouseEventKind::Moved => true,
            _ => {
                self.drag = None;
                self.mark_dirty();
                false
            }
        }
    }

    /// `[` (narrower) or `]` (wider): `rule`'s side by [`NUDGE_COLS`].
    fn nudge(&mut self, rule: Rule, wider: bool) {
        let Some(w) = self.side_width(rule) else {
            return;
        };
        let w = if wider {
            w.saturating_add(NUDGE_COLS)
        } else {
            w.saturating_sub(NUDGE_COLS)
        };
        self.set_side(rule, Some(w));
        self.widths_changed = Some(Instant::now());
        let (side, now) = match rule {
            Rule::Rail => ("rail", self.side_width(Rule::Rail)),
            Rule::Column => ("column", self.side_width(Rule::Column)),
        };
        if let Some(now) = now {
            self.message = Some(format!(
                "{side} {now} columns · [ ] or drag its edge · double-click resets"
            ));
        }
    }

    /// The widths once the user changed them (a drag released, `[`, `]`,
    /// a double-click), `None` for a side at its default; then `None`
    /// until they change again. The launcher saves them in the config.
    pub fn take_width_change(&mut self) -> Option<(Option<u16>, Option<u16>)> {
        self.widths_changed
            .take()
            .map(|_| (self.widths.rail, self.widths.column))
    }

    /// [`App::take_width_change`] once [`WIDTHS_SAVE_AFTER`] has passed
    /// since the last change at `now`: quick `[` `]` presses are saved
    /// once, after the last.
    pub fn take_width_change_at(&mut self, now: Instant) -> Option<(Option<u16>, Option<u16>)> {
        let due = self
            .widths_changed
            .is_some_and(|at| now.saturating_duration_since(at) >= WIDTHS_SAVE_AFTER);
        if due { self.take_width_change() } else { None }
    }

    /// True when session `id` has a socket another terminal can attach to.
    fn socket_of(&self, id: Uuid) -> bool {
        self.socket_dir
            .as_deref()
            .is_some_and(|d| govrun_engines::screens::exists(d, id))
    }

    /// `t`: agent `id` in a new terminal window: a running harness as one
    /// more screen (`govrun attach`), a finished govrun session resumed
    /// there (`govrun --plain --resume`). The message says which window
    /// opened, or names the command to paste when none could.
    pub fn open_in_terminal(&mut self, id: Uuid) {
        let Some(t) = self.tasks.iter().find(|t| t.id == id) else {
            return;
        };
        let bin = self.ctx.govrun_bin.display().to_string();
        let short = short_id(id);
        let native = t.engine == govrun_core::EngineId::Native;
        let running = t.is_live() || t.is_elsewhere();
        let name = govrun_tui::sanitize(&t.name);
        let cwd = if t.cwd.as_os_str().is_empty() {
            self.ctx.cwd.clone()
        } else {
            t.cwd.clone()
        };
        let (cmd, done) = if running && self.socket_of(id) {
            (vec![bin, "attach".to_string(), short], "attached")
        } else if running {
            self.message = Some(if native {
                "this session has no socket · it cannot open in another terminal".to_string()
            } else {
                "only govrun sessions open in another terminal".to_string()
            });
            return;
        } else if native && !t.setup {
            (
                vec![bin, "--plain".to_string(), "--resume".to_string(), short],
                "resumed",
            )
        } else {
            self.message = Some("only a govrun session resumes in a new terminal".to_string());
            return;
        };
        self.message = Some(self.open_window(&cmd, &cwd, &format!("{name} {done}")));
    }

    /// `r`: a finished govrun session resumed in a tile here
    /// (`govrun harness --resume <id>`).
    pub fn resume_here(&mut self, id: Uuid) {
        let Some((spec, open)) = self
            .tasks
            .iter()
            .find(|t| t.id == id)
            .and_then(|t| resume_spec(t).map(|s| (s, self.session_is_open(t))))
        else {
            self.message = Some("only a finished govrun session resumes here".to_string());
            return;
        };
        // Open in a harness window (its log is locked): a second writer
        // is refused, so this screen attaches to the running session.
        if open {
            if self.socket_of(id) {
                self.attach_tile(id, "attached, open in another window");
            } else {
                self.message = Some(
                    "this session is open in another window · it has no socket to attach to"
                        .to_string(),
                );
            }
            return;
        }
        match self.launch(spec) {
            Ok(new) => self.pick(new),
            Err(e) => self.message = Some(format!("could not resume: {e}")),
        }
        self.mark_dirty();
    }

    /// True when session `t`'s log is held by a running govrun (its
    /// `.govrun/sessions/<id>.jsonl.lock` is locked), so the session is
    /// open in another window. A session never opened has no lock file;
    /// nothing is created here.
    pub fn session_is_open(&self, t: &ViewTask) -> bool {
        let cwd = if t.cwd.as_os_str().is_empty() {
            &self.ctx.cwd
        } else {
            &t.cwd
        };
        let lock = cwd
            .join(".govrun")
            .join("sessions")
            .join(format!("{}.jsonl.lock", t.id));
        lock.is_file() && matches!(govrun_audit::try_lock_file(&lock), Ok(None))
    }

    /// Opens `cmd` in a new terminal window in `cwd`: the message to show.
    fn open_window(&self, cmd: &[String], cwd: &std::path::Path, what: &str) -> String {
        match self.windows.open(cmd, cwd) {
            Ok(o) => format!("{what} in a new {} window", o.via()),
            Err(_) => {
                // As the user would type it: `govrun`, not the full path.
                let typed: Vec<String> = std::iter::once("govrun".to_string())
                    .chain(cmd.iter().skip(1).cloned())
                    .collect();
                format!(
                    "no terminal window could be opened · run: {}",
                    govrun_engines::window::paste_line(&typed)
                )
            }
        }
    }

    /// The form's new-window choice: `govrun --plain` in a new terminal
    /// window, with the model and name the form gave; it joins the rail
    /// on its own (another window), and `a` pulls it in as a tile.
    fn start_in_window(
        &mut self,
        engine: govrun_core::EngineId,
        model: Option<String>,
        name: &str,
        prompt: &str,
    ) {
        if engine != govrun_core::EngineId::Native {
            if let Some(f) = &mut self.form {
                f.error = Some("only govrun starts in a new terminal window".to_string());
            }
            return;
        }
        let mut cmd = vec![
            self.ctx.govrun_bin.display().to_string(),
            "--plain".to_string(),
        ];
        if self.ctx.enforce {
            cmd.push("--enforce".to_string());
        }
        // `--flag=value`: a value starting with `-` stays a value.
        if let Some(m) = model {
            cmd.push(format!("--model={m}"));
        }
        cmd.push(format!("--name={name}"));
        if !prompt.is_empty() {
            cmd.extend(["--".to_string(), prompt.to_string()]);
        }
        let cwd = self.ctx.cwd.clone();
        let name = govrun_tui::sanitize(name);
        self.message = Some(self.open_window(&cmd, &cwd, &format!("{name} started")));
        self.form = None;
    }

    /// The session of the harness this launcher grew from (plain `govrun`,
    /// `n n` or `/launcher`, in the same terminal) as the focused tile:
    /// `govrun attach` in the tile's PTY, as [`App::pull_in`] does, with
    /// the session's one-time token, so the tile is its first screen
    /// (answers, settings, quitting). The tile is this view's own, so `x`,
    /// `q` and Ctrl-C twice hand it Ctrl-C twice as they hand any native
    /// harness; nothing is recorded, the harness records its own task and
    /// prints its own exit lines.
    pub fn adopt(&mut self, a: &crate::Adopt) -> Result<Uuid, String> {
        let id = a.task;
        // Found already as a task running elsewhere: the same record.
        let found = self
            .tasks
            .iter()
            .position(|t| t.id == id)
            .map(|i| self.tasks.remove(i));
        let mut task =
            found.unwrap_or_else(|| ViewTask::from_audit(id, self.ctx.audit.task_file(id)));
        let launch = govrun_engines::Launch {
            argv: vec![
                self.ctx.govrun_bin.display().to_string(),
                "attach".to_string(),
                id.to_string(),
            ],
            env: adopt_env(std::env::vars()),
            visibility: govrun_core::Visibility::Full,
            notices: Vec::new(),
        };
        #[cfg(test)]
        {
            self.last_launch = Some(launch.clone());
        }
        let spawned = OwnedPty::spawn_reading(
            id,
            self.ctx.audit.clone(),
            &launch,
            &self.ctx.cwd,
            self.pane.0,
            self.pane.1,
            self.dirty.clone(),
            |_, _| {},
        );
        // The harness records its own task: never this view.
        crate::owned::forget_pending(id);
        let (owned, screen) = spawned?;
        if task.cwd.as_os_str().is_empty() {
            task.cwd = self.ctx.cwd.clone();
        }
        task.branch = self.branch.clone();
        task.engine = govrun_core::EngineId::Native;
        task.visibility = govrun_core::Visibility::Full;
        // The mode word from the first frame: the harness grew this
        // launcher with its own `--enforce`, so the launcher's switch is
        // the session's until the session records its own.
        if task.enforced.is_none() {
            task.enforced = Some(self.ctx.enforce);
            task.enforced_preset = true;
        }
        task.adopted = true;
        task.orphaned = false;
        task.owned = Some(owned);
        task.screen = Some(screen);
        task.state = TaskState::Running {
            since: std::time::Instant::now(),
        };
        task.seq = self.next_seq;
        self.next_seq += 1;
        task.poll_audit();
        self.tasks.push(task);
        self.place_new(id);
        self.watch_git();
        self.mark_dirty();
        Ok(id)
    }

    /// `a`: agent `id`, a harness running in another window, pulled into
    /// a tile here as one more screen (`govrun attach` in the tile's PTY).
    /// Nothing is recorded: the task is the harness's own.
    pub fn pull_in(&mut self, id: Uuid) {
        let Some(t) = self.tasks.iter().find(|t| t.id == id) else {
            return;
        };
        if t.owned.is_some() || t.attach.is_some() {
            self.pick(id);
            return;
        }
        if !t.is_elsewhere() || !self.socket_of(id) {
            self.message = Some(
                "only a govrun session running in another window can be pulled in".to_string(),
            );
            return;
        }
        self.attach_tile(id, "is a screen here too");
    }

    /// `govrun attach` for session `id` in a tile here; `what` follows the
    /// session's name in the message.
    fn attach_tile(&mut self, id: Uuid, what: &str) {
        let Some(t) = self.tasks.iter().find(|t| t.id == id) else {
            return;
        };
        let name = govrun_tui::sanitize(&t.name);
        let cwd = if t.cwd.as_os_str().is_empty() {
            self.ctx.cwd.clone()
        } else {
            t.cwd.clone()
        };
        let launch = govrun_engines::Launch {
            argv: vec![
                self.ctx.govrun_bin.display().to_string(),
                "attach".to_string(),
                short_id(id),
            ],
            env: attach_env(std::env::vars()),
            visibility: govrun_core::Visibility::Full,
            notices: Vec::new(),
        };
        #[cfg(test)]
        {
            self.last_launch = Some(launch.clone());
        }
        let spawned = OwnedPty::spawn_reading(
            id,
            self.ctx.audit.clone(),
            &launch,
            &cwd,
            self.pane.0,
            self.pane.1,
            self.dirty.clone(),
            |_, _| {},
        );
        // The harness records its own task: never this view.
        crate::owned::forget_pending(id);
        match spawned {
            Ok((pty, screen)) => {
                if let Some(t) = self.tasks.iter_mut().find(|t| t.id == id) {
                    t.attach = Some(pty);
                    t.screen = Some(screen);
                }
                self.pick(id);
                self.message = Some(format!("{name} {what} · x detaches it"));
            }
            Err(e) => self.message = Some(format!("could not attach to {name}: {e}")),
        }
        self.mark_dirty();
    }

    /// Asks the focused agent's harness how many screens show it, for the
    /// governance column (`screens: 2`).
    pub fn refresh_screens(&mut self) {
        let Some(dir) = self.socket_dir.clone() else {
            return;
        };
        let Some(id) = self.selected.or(self.last_inspected) else {
            return;
        };
        if let Some(t) = self.tasks.iter_mut().find(|t| t.id == id) {
            let running = t.is_live() || t.is_elsewhere();
            t.screens = if running && govrun_engines::screens::exists(&dir, id) {
                govrun_engines::screens::query_screens(&dir, id).map_or(0, |s| s.len())
            } else {
                0
            };
        }
    }

    /// A left click on `target` (terminal mode's own pane excepted).
    pub(crate) fn click(&mut self, target: Option<Target>) {
        if self.help_open {
            self.help_open = false;
            return;
        }
        if self.form.is_some() {
            match target {
                Some(Target::FormField(i)) => {
                    if let Some(f) = &mut self.form {
                        f.field = i;
                    }
                }
                Some(Target::EngineChip(i)) => {
                    if let Some(f) = &mut self.form {
                        f.engine_idx = i.min(f.choices.len() - 1);
                        f.field = 0;
                        f.error = None;
                    }
                }
                Some(Target::Footer(FooterKey::Key('q'))) => self.request_quit(),
                _ => {}
            }
            return;
        }
        match target {
            Some(Target::RailCard(id)) => {
                self.typing = false;
                self.pick(id);
            }
            Some(Target::DoneToggle) => {
                self.typing = false;
                self.history_open = Some(!self.history_expanded());
            }
            Some(Target::Rail) => self.typing = false,
            Some(Target::Tab(i)) => {
                self.typing = false;
                self.focus_tile(i);
            }
            Some(Target::HiddenTab(id)) => {
                self.typing = false;
                self.pick(id);
            }
            Some(Target::NewTab) => {
                self.typing = false;
                self.open_form();
            }
            Some(Target::NewAgent(engine)) => {
                self.typing = false;
                self.open_form_on(engine);
            }
            // Focus only: terminal mode is Enter's (the click itself is
            // forwarded to the agent by `on_mouse`).
            Some(Target::Pane(i)) => {
                self.focus_tile(i);
                // A click inside a live agent gives it the keys, as
                // Enter does: its input box is right there.
                if self.focused_live().is_some() {
                    self.type_into_focused();
                }
            }
            Some(Target::Footer(FooterKey::Key(c))) => {
                self.govrun_key(&KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
            }
            Some(Target::Footer(FooterKey::Back)) => self.typing = false,
            _ => {}
        }
    }

    /// Selects agent `id` from the rail: focuses the pane that shows it,
    /// or shows it in the focused pane.
    fn pick(&mut self, id: Uuid) {
        match self.tiles.iter().position(|t| *t == Some(id)) {
            Some(i) => self.focus_tile(i),
            None => self.show_in_focus(Some(id)),
        }
    }

    /// One wheel notch over `target`.
    fn wheel(&mut self, target: Option<Target>, up: bool, ev: &MouseEvent) {
        match target {
            Some(Target::Rail | Target::RailCard(_) | Target::DoneToggle | Target::NewAgent(_)) => {
                let (now, max) = self.rail_start;
                let next = if up {
                    now.saturating_sub(WHEEL_ROWS)
                } else {
                    (now + WHEEL_ROWS).min(max)
                };
                self.rail_scroll = Some(next);
            }
            Some(Target::Column) => {
                self.column_scroll = if up {
                    self.column_scroll.saturating_sub(WHEEL_ROWS)
                } else {
                    self.column_scroll + WHEEL_ROWS
                };
            }
            Some(Target::Watch) => {
                self.watch_scroll = if up {
                    self.watch_scroll + WHEEL_ROWS
                } else {
                    self.watch_scroll.saturating_sub(WHEEL_ROWS)
                };
            }
            Some(Target::Pane(i)) => {
                if self.typing && i == self.focus && self.forward_mouse(ev) {
                    return;
                }
                if let Some(id) = self.tiles.get(i).copied().flatten() {
                    self.scroll_pane(id, Some(up));
                }
            }
            _ => {}
        }
    }

    /// The bytes mouse event `ev` becomes for the focused agent: `None`
    /// when it is outside the agent's screen, or the agent never asked for
    /// mouse reports (then the view keeps the event).
    pub fn mouse_bytes_for(&self, ev: &MouseEvent) -> Option<Vec<u8>> {
        use vt100::{MouseProtocolEncoding, MouseProtocolMode};
        let t = self.focused_live()?;
        let inner = self
            .pane_rects
            .iter()
            .find(|(i, _)| *i == self.focus)
            .map(|(_, r)| *r)?;
        let outside = ev.column < inner.x
            || ev.row < inner.y
            || ev.column >= inner.right()
            || ev.row >= inner.bottom();
        // A drag or release past the tile's edge still reaches the agent,
        // at the edge (its selection scrolls there).
        let held = matches!(ev.kind, MouseEventKind::Drag(_) | MouseEventKind::Up(_));
        if outside && !held {
            return None;
        }
        let (col, row) = (
            ev.column.clamp(inner.x, inner.right().saturating_sub(1)),
            ev.row.clamp(inner.y, inner.bottom().saturating_sub(1)),
        );
        let p = lock(t.screen.as_ref()?);
        let mode = p.screen().mouse_protocol_mode();
        if mode == MouseProtocolMode::None
            || (mode == MouseProtocolMode::Press && matches!(ev.kind, MouseEventKind::Up(_)))
        {
            return None;
        }
        let motion = matches!(
            mode,
            MouseProtocolMode::ButtonMotion | MouseProtocolMode::AnyMotion
        );
        let enc = match p.screen().mouse_protocol_encoding() {
            MouseProtocolEncoding::Sgr => MouseEncoding::Sgr,
            _ => MouseEncoding::Default,
        };
        mouse_to_bytes(ev, col - inner.x, row - inner.y, motion, enc)
    }

    /// Forwards `ev` to the focused agent. True when it was sent.
    fn forward_mouse(&mut self, ev: &MouseEvent) -> bool {
        match self.mouse_bytes_for(ev) {
            Some(bytes) => {
                self.send(&bytes);
                true
            }
            None => false,
        }
    }

    /// The lines printed after the view closes, in one format on every
    /// path (`q`, Ctrl-C twice, the harness's own `/quit`): per agent it
    /// launched, [`agent_lines`].
    pub fn closing_lines(&self) -> Vec<String> {
        // The harness this launcher grew from prints its own lines.
        let mut owned: Vec<&ViewTask> = self
            .tasks
            .iter()
            .filter(|t| t.owned.is_some() && !t.adopted)
            .collect();
        owned.sort_by_key(|t| t.seq);
        owned
            .into_iter()
            .flat_map(|t| {
                // A setup card that never led to a session: one line, no
                // agent line and no audit path (nothing was recorded).
                if never_started(t) {
                    vec![SETUP_NOTHING_STARTED.to_string()]
                } else if t.kept {
                    vec![kept_line(t)]
                } else {
                    agent_lines(t)
                }
            })
            .collect()
    }

    /// The waiting indicator's clock for this frame: the app tick, dots
    /// still when the mascot is off or still (`GOVRUN_MASCOT`).
    pub fn wait(&self) -> crate::render::Wait {
        crate::render::Wait {
            tick: self.wait_tick,
            style: govrun_tui::WaitStyle {
                color: self.palette.color(),
                ascii: govrun_tui::waiting::ascii_terminal(),
                still: !self.mascot_animate,
            },
            now: chrono::Utc::now(),
        }
    }

    /// True while any agent of the rail has a call in flight.
    pub fn anything_in_flight(&self) -> bool {
        self.tasks
            .iter()
            .any(|t| crate::render::in_flight(t).is_some())
    }

    /// Moves the waiting clock to `elapsed` since the view opened (12
    /// ticks a second). True when a repaint is due: something is in flight
    /// and the dots' frame changed (motion on), or a whole second passed
    /// (the time beside the dots, in still mode too). Idle, the clock
    /// stands and nothing is redrawn. The agents are looked at only when
    /// the tick moved, so at most 12 times a second.
    pub fn advance_wait_tick(&mut self, elapsed: Duration) -> bool {
        let tick = (elapsed.as_millis() / (1000 / 12)) as u32;
        if tick == self.wait_tick {
            return false;
        }
        let per = govrun_tui::waiting::TICKS_PER_FRAME;
        let frame = self.mascot_animate && tick / per != self.wait_tick / per;
        let second = tick / 12 != self.wait_tick / 12;
        let launcher_face = self.form.is_some()
            && self.tiles.len() == 1
            && self.tiles[0].is_none()
            && self.mascot_animate
            && !self.reduced_motion
            && crate::render::launcher_face_frame(tick, true)
                != crate::render::launcher_face_frame(self.wait_tick, true);
        // The Warden: at most one frame per TICKS_PER_FRAME, and only
        // while it moves (a call in flight or a reaction that is not a
        // held block), with the column on screen. Idle, only its blink.
        let wper = govrun_mascot::TICKS_PER_FRAME;
        let warden_frame =
            self.column_drawn && !self.reduced_motion && tick / wper != self.wait_tick / wper;
        let blink = self.column_drawn
            && self.mascot_animate
            && !self.reduced_motion
            && crate::render::launcher_face_frame(tick, true)
                != crate::render::launcher_face_frame(self.wait_tick, true);
        self.wait_tick = tick;
        // An arrival settling repaints on every tick until it has settled.
        let settling = self.note_arrivals();
        let moving = self
            .reactions
            .values()
            .any(|r| r.state != govrun_mascot::WardenState::Blocked);
        let warden = warden_frame && (self.anything_in_flight() || moving);
        ((frame || second) && self.anything_in_flight())
            || settling
            || warden
            || launcher_face
            || blink
    }

    /// Counts each agent's call rows (only when its audit grew) and marks
    /// new ones arriving at this tick. An agent seen for the first time
    /// arrives settled: its history never flashes. True while a row is
    /// arriving or settles on this tick, so the frame is redrawn.
    pub fn note_arrivals(&mut self) -> bool {
        // A reaction starting or ending is drawn at once (with reduced
        // motion too, so `blocked · rule` never lingers).
        let warden_changed = self.note_warden();
        let tick = self.wait_tick;
        let mut settling = false;
        // Agents no longer listed take their counts with them.
        let live: std::collections::HashSet<Uuid> = self.tasks.iter().map(|t| t.id).collect();
        self.arrivals.retain(|id, _| live.contains(id));
        for t in &self.tasks {
            let n = t.events.len();
            let seen = self.arrivals.get(&t.id).copied();
            let a = match seen {
                Some(a) if a.events == n => a,
                Some(mut a) => {
                    let calls = govrun_core::calls(&t.events).len();
                    if calls > a.calls {
                        // Rows still arriving keep their start.
                        let open =
                            a.at.is_some_and(|at| tick < at + crate::render::ARRIVAL_TICKS);
                        a.from = if open { a.from.min(a.calls) } else { a.calls };
                        a.at = Some(tick);
                    }
                    a.calls = calls;
                    a.events = n;
                    a
                }
                None => {
                    let calls = govrun_core::calls(&t.events).len();
                    Arrival {
                        events: n,
                        calls,
                        from: calls,
                        at: None,
                    }
                }
            };
            settling |=
                a.at.is_some_and(|at| tick <= at + crate::render::ARRIVAL_TICKS);
            self.arrivals.insert(t.id, a);
        }
        settling || warden_changed
    }

    /// Reads each agent's new events for the Warden: one reaction per
    /// ask, block, flag and answered ask recorded after the view opened,
    /// once per event id (an agent's history, a resumed or replayed
    /// session and a rewound re-read never react). A reaction never cuts
    /// a higher one short: it queues after it. Returns true when a
    /// reaction started or ended (a redraw is due).
    pub fn note_warden(&mut self) -> bool {
        use govrun_mascot::WardenState;
        let tick = self.wait_tick;
        let live: std::collections::HashSet<Uuid> = self.tasks.iter().map(|t| t.id).collect();
        self.warden_seen.retain(|id, _| live.contains(id));
        self.reactions_queued.retain(|id, _| live.contains(id));
        let before: Vec<(Uuid, WardenState, u32)> = self
            .reactions
            .iter()
            .map(|(id, r)| (*id, r.state, r.at))
            .collect();
        self.reactions.retain(|id, r| {
            live.contains(id) && tick < r.at.saturating_add(reaction_ticks(r.state))
        });
        // The next queued reaction starts when the one playing ended.
        for (id, q) in &mut self.reactions_queued {
            if !self.reactions.contains_key(id)
                && let Some(mut next) = q.pop_front()
            {
                next.at = tick;
                self.reactions.insert(*id, next);
            }
        }
        self.reactions_queued.retain(|_, q| !q.is_empty());
        for t in &self.tasks {
            let n = t.events.len();
            // A rewound (shorter) audit is scanned again; the ids keep
            // what already played from playing twice.
            let from = self.warden_seen.get(&t.id).copied().unwrap_or(0);
            let from = if from > n { 0 } else { from };
            if from == n {
                continue;
            }
            let enforced = crate::model::enforcement_word(t) == "enforced";
            for e in &t.events[from..] {
                if e.at < self.opened_at || self.warden_reacted.contains(&e.id) {
                    continue;
                }
                let reaction = match &e.kind {
                    EventKind::Verdict {
                        verdict: govrun_core::VerdictKind::Ask,
                        tool,
                        ..
                    } => Some((WardenState::Ask, tool.clone())),
                    EventKind::Verdict {
                        verdict: govrun_core::VerdictKind::Deny,
                        rule,
                        reason,
                        tool,
                    } if enforced && reason.as_deref() != Some(govrun_core::INTERRUPTED_REASON) => {
                        let source = rule
                            .as_deref()
                            .filter(|r| !r.trim().is_empty())
                            .unwrap_or(tool);
                        Some((WardenState::Blocked, source.to_string()))
                    }
                    // Setting rows the gate writes as flags play nothing.
                    EventKind::Flag { rule, severity, .. } if is_detector_flag(rule, *severity) => {
                        Some((WardenState::Flagged, rule.clone()))
                    }
                    // A task that completed: the done face, never over
                    // another reaction.
                    EventKind::TaskFinished {
                        exit_code, reason, ..
                    } if reason.unwrap_or_else(|| {
                        govrun_core::FinishReason::from_exit_code(*exit_code)
                    }) == govrun_core::FinishReason::Completed
                        && !self.reactions.contains_key(&t.id) =>
                    {
                        Some((WardenState::Done, String::new()))
                    }
                    // An answered ask plays nothing (the relaxed frame is
                    // retired): the face returns to the derived state.
                    _ => None,
                };
                let Some((state, detail)) = reaction else {
                    continue;
                };
                self.warden_reacted.insert(e.id);
                #[cfg(test)]
                self.reactions_played.push((t.id, state));
                // An ask holds as the derived state while it is pending;
                // the timed reactions are kept here.
                if state == WardenState::Ask {
                    continue;
                }
                let new = Reaction {
                    state,
                    at: tick,
                    detail,
                };
                match self.reactions.get(&t.id) {
                    Some(playing) if reaction_rank(playing.state) > reaction_rank(state) => {
                        self.reactions_queued
                            .entry(t.id)
                            .or_default()
                            .push_back(new);
                    }
                    _ => {
                        self.reactions.insert(t.id, new);
                    }
                }
            }
            self.warden_seen.insert(t.id, n);
        }
        let after: Vec<(Uuid, WardenState, u32)> = self
            .reactions
            .iter()
            .map(|(id, r)| (*id, r.state, r.at))
            .collect();
        before.len() != after.len() || before.iter().any(|b| !after.contains(b))
    }

    /// The column's marks for agent `id`: the rows still arriving and the
    /// focused row.
    pub fn column_marks(&self, id: Uuid) -> crate::render::ColumnMarks {
        let arriving_from = self
            .arrivals
            .get(&id)
            .filter(|a| {
                a.at.is_some_and(|at| self.wait_tick < at + crate::render::ARRIVAL_TICKS)
            })
            .map(|a| a.from);
        crate::render::ColumnMarks {
            arriving_from,
            focused: self.column_row.filter(|(on, _)| *on == id).map(|(_, r)| r),
        }
    }

    /// The column's focused row, while it is on the inspected agent (a
    /// focus left on another agent never answers for this one).
    pub fn column_focus(&self) -> Option<usize> {
        let (id, row) = self.column_row?;
        (self.inspected_task()?.id == id).then_some(row)
    }

    /// `Tab`: gives the governance column the keys, on the newest ask
    /// still open (else the newest row), or takes them back.
    /// `Tab` / `Shift-Tab` in GovRun mode. With two or more tiles they
    /// walk the tiles, wrapping (`↑`/`↓` still move by position); after
    /// the last tile `Tab` gives the governance column the keys, and `Tab`
    /// there comes back to the first tile. With one tile `Tab` gives the
    /// column the keys as before.
    fn tab_key(&mut self, forward: bool) {
        let n = self.tiles.len();
        if n < 2 {
            if forward {
                self.column_focus_key();
            }
            return;
        }
        let column_has_rows = self
            .inspected_task()
            .is_some_and(|t| !crate::render::column_call_rows(t).is_empty());
        if forward && self.focus + 1 == n && self.column_drawn && column_has_rows {
            self.column_focus_key();
            return;
        }
        let next = if forward {
            (self.focus + 1) % n
        } else {
            (self.focus + n - 1) % n
        };
        self.focus_tile(next);
        self.zoom = false;
    }

    fn column_focus_key(&mut self) {
        if self.column_row.take().is_some() {
            return;
        }
        // No column on screen (too narrow, or `g` hid it): nothing to
        // give the keys to.
        if !self.column_drawn {
            self.message = Some("no governance column at this width · g shows it".to_string());
            return;
        }
        let Some(t) = self.inspected_task() else {
            return;
        };
        let id = t.id;
        let rows = crate::render::column_call_rows(t);
        self.column_row = rows
            .iter()
            .rposition(|r| r.keys)
            .or_else(|| rows.len().checked_sub(1))
            .map(|r| (id, r));
    }

    /// A key while the column has the keys: `j`/`k` (or the arrows) walk
    /// its rows, `y`/`n`/`a` answer the focused ask the way its tile's
    /// strip does (the same keys reach the harness), `Esc` or `Tab` hands
    /// the keys back. True when the column took the key.
    fn column_key(&mut self, key: &KeyEvent) -> bool {
        if self.column_row.is_none() {
            return false;
        }
        // The focus belongs to one agent: another agent inspected now
        // (a rebind, a click, another tile) drops it, never answers.
        let Some(row) = self.column_focus() else {
            self.column_row = None;
            return false;
        };
        let Some(t) = self.inspected_task() else {
            self.column_row = None;
            return false;
        };
        let id = t.id;
        let rows = crate::render::column_call_rows(t);
        let last = rows.len().saturating_sub(1);
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => self.column_row = Some((id, (row + 1).min(last))),
            KeyCode::Char('k') | KeyCode::Up => self.column_row = Some((id, row.saturating_sub(1))),
            KeyCode::Esc => self.column_row = None,
            // Tab hands the keys back; with tiles to walk, to the first.
            KeyCode::Tab => {
                self.column_row = None;
                if self.tiles.len() > 1 {
                    self.focus_tile(0);
                    self.zoom = false;
                }
            }
            // The keys answer the harness's current ask: it asks one at a
            // time, the newest open one, so only that row takes them.
            KeyCode::Char(c @ ('y' | 'n' | 'a')) => {
                let newest = rows.iter().rposition(|r| r.keys);
                if newest == Some(row) {
                    self.send_to(id, c.to_string().as_bytes());
                } else if rows.get(row).is_some_and(|r| r.keys) {
                    self.message = Some("answer the newest ask first".to_string());
                } else {
                    self.message = Some("no ask on this row".to_string());
                }
            }
            _ => return false,
        }
        self.mark_dirty();
        true
    }

    /// Sends bytes to agent `id` when it runs here (as [`App::send`] does
    /// for the selected one).
    fn send_to(&mut self, id: Uuid, bytes: &[u8]) {
        #[cfg(test)]
        self.sent.push(bytes.to_vec());
        if let Some(t) = self.tasks.iter().find(|t| t.id == id)
            && t.is_live()
            && let Some(o) = &t.owned
            && !o.write(bytes)
        {
            self.message = Some("engine not reading input; keystroke dropped".to_string());
        }
    }

    /// The exit code of the task `id`, once it exited.
    pub fn exit_code_of(&self, id: Uuid) -> Option<i32> {
        self.tasks
            .iter()
            .find(|t| t.id == id)
            .and_then(|t| t.owned.as_ref())
            .and_then(|o| o.exit_code())
    }
}

/// The tile beside tile `from` in the direction of arrow `key`, among
/// `rects` (by tile index): the nearest one that lies wholly on that side
/// and overlaps it across the other axis. `None` at an edge.
pub fn neighbour(rects: &[ratatui::layout::Rect], from: usize, key: KeyCode) -> Option<usize> {
    let a = *rects.get(from)?;
    let overlaps_v = |b: &ratatui::layout::Rect| b.y < a.bottom() && a.y < b.bottom();
    let overlaps_h = |b: &ratatui::layout::Rect| b.x < a.right() && a.x < b.right();
    rects
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != from)
        .filter_map(|(i, b)| {
            let gap = match key {
                KeyCode::Right if b.x >= a.right() && overlaps_v(b) => b.x - a.right(),
                KeyCode::Left if b.right() <= a.x && overlaps_v(b) => a.x - b.right(),
                KeyCode::Down if b.y >= a.bottom() && overlaps_h(b) => b.y - a.bottom(),
                KeyCode::Up if b.bottom() <= a.y && overlaps_h(b) => a.y - b.bottom(),
                _ => return None,
            };
            let skew = match key {
                KeyCode::Left | KeyCode::Right => b.y.abs_diff(a.y),
                _ => b.x.abs_diff(a.x),
            };
            Some(((gap, skew), i))
        })
        .min()
        .map(|(_, i)| i)
}

/// A default name that no agent of this view (see [`App::names_here`])
/// already has: `base`, else `base 2`, `base 3`, and so on.
pub fn unique_name<'a>(base: &str, taken: impl Iterator<Item = &'a str>) -> String {
    let taken: HashSet<&str> = taken.collect();
    if !taken.contains(base) {
        return base.to_string();
    }
    (2..)
        .map(|n| format!("{base} {n}"))
        .find(|n| !taken.contains(n.as_str()))
        .unwrap_or_else(|| base.to_string())
}

/// An agent's closing line, through [`govrun_core::exit_line`] like every
/// other path (the harness alone, `--plain`): `agent <name> (<short id>)
/// · <status> · <counts> · <spend>`, where the counts are the governance
/// column's first line ([`audit_counts`]) and the spend is the audit's
/// total in micro-dollars (`$0.0012`, `$0.00`).
pub fn closing_line(t: &ViewTask) -> String {
    let word = if t.stopped_by_user {
        "stopped by you".to_string()
    } else {
        model::state_word(t)
    };
    // A harness that failed says why: `failed · <first line of the
    // error>`, from what it printed on its way out.
    let word = match failure_text(t) {
        Some(why) => format!("{word} · {why}"),
        None => word,
    };
    govrun_core::exit_line_costed(
        &govrun_tui::sanitize(&t.name),
        &t.id.to_string(),
        &word,
        &audit_counts(t),
        Some(spend_micro_usd(t.spend_usd)),
        t.events
            .iter()
            .any(|e| matches!(e.kind, govrun_core::EventKind::UsageMissing { .. })),
    )
}

/// The closing line of a harness kept running on its other screens:
/// `repo (1a2b3c4d) · keeps running on another screen · govrun attach
/// 1a2b3c4d`.
pub fn kept_line(t: &ViewTask) -> String {
    let short = short_id(t.id);
    format!(
        "{} ({short}) · keeps running on another screen · govrun attach {short}",
        govrun_tui::sanitize(&t.name)
    )
}

/// The effort in native-harness flags `args`: the last `--effort=<v>` or
/// `--effort <v>`; `None` when absent or empty (the footer shows `–`).
pub fn effort_arg(args: &[String]) -> Option<String> {
    let mut found = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if let Some(v) = a.strip_prefix("--effort=") {
            found = Some(v.to_string());
        } else if a == "--effort" {
            // A flag after it means no value was given: unset, and the
            // flag is read as a flag.
            found = Some(match it.clone().next() {
                Some(v) if !v.starts_with('-') => it.next().cloned().unwrap_or_default(),
                _ => String::new(),
            });
        }
    }
    found.filter(|v| !v.trim().is_empty())
}

/// What the native harness prints before it exits on an error:
/// `govrun harness: <error>`.
pub const HARNESS_ERROR_PREFIX: &str = "govrun harness:";

/// How long a failed harness's finish waits for its last output to be
/// read before it takes the error line.
const FAILURE_READ_WAIT: Duration = Duration::from_millis(500);

/// The widest a failure's reason reads on the exit line.
pub const FAILURE_COLS: usize = 80;

/// The first line of `error` as one line: whitespace folded, secrets
/// redacted, control characters replaced, cut to [`FAILURE_COLS`].
///
/// Cut the way the harness alone cuts it (`govrun_native::failure_error`:
/// 79 columns and `…`), so the exit line and the audit read alike on every
/// path.
pub fn failure_line(error: &str) -> String {
    use unicode_width::UnicodeWidthChar;
    let first = error.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    let folded = first.split_whitespace().collect::<Vec<_>>().join(" ");
    let (redacted, _) = govrun_core::secrets::redact(&folded);
    let line = govrun_tui::sanitize(&redacted);
    if unicode_width::UnicodeWidthStr::width(line.as_str()) <= FAILURE_COLS {
        return line;
    }
    let mut out = String::new();
    let mut w = 0;
    for c in line.chars() {
        let cw = c.width().unwrap_or(0);
        if w + cw > FAILURE_COLS - 1 {
            break;
        }
        out.push(c);
        w += cw;
    }
    out.push('…');
    out
}

/// Why a task this view ran failed, when it failed and its harness said
/// so on its screen (the last [`HARNESS_ERROR_PREFIX`] line), through
/// [`failure_line`]. `None` for any other end.
pub fn failure_text(t: &ViewTask) -> Option<String> {
    if t.is_live()
        || t.stopped_by_user
        || t.finish_reason != Some(govrun_core::FinishReason::Failed)
    {
        return None;
    }
    let screen = t.screen.as_ref()?;
    failure_on_screen(&lock(screen).screen().contents())
}

/// The last [`HARNESS_ERROR_PREFIX`] line of a screen's `contents` (rows
/// the pane wrapped already joined into one line), through
/// [`failure_line`]. The whole text is redacted before it is split or
/// cut, so a key the pane wrapped is never shown in part.
pub fn failure_on_screen(contents: &str) -> Option<String> {
    let (redacted, _) = govrun_core::secrets::redact(contents);
    redacted
        .lines()
        .rev()
        .find_map(|l| l.trim().strip_prefix(HARNESS_ERROR_PREFIX))
        .map(failure_line)
        .filter(|l| !l.is_empty())
}

/// A spend in dollars (the audit's float) as whole micro-dollars; nothing
/// for a negative or non-finite value.
fn spend_micro_usd(usd: f64) -> u64 {
    if !usd.is_finite() || usd <= 0.0 {
        return 0;
    }
    (usd * 1_000_000.0).round() as u64
}

/// An agent's two exit lines: [`closing_line`], then the audit path
/// through [`govrun_core::audit_line`] (`  audit <path>`).
pub fn agent_lines(t: &ViewTask) -> Vec<String> {
    vec![
        closing_line(t),
        govrun_core::audit_line(govrun_tui::sanitize(&t.audit_path.display().to_string())),
    ]
}

/// An agent's calls as the governance column's first line counts them
/// ([`crate::render::counter_phrase`]): `N checked · M blocked` enforced,
/// `N recorded` observed (`· M would block` when M > 0), so the exit line
/// and the column never differ.
pub fn audit_counts(t: &ViewTask) -> String {
    crate::render::counter_phrase(t)
}

/// What the setup card's saved line starts with, on the harness's screen
/// once the card saved a choice without its key.
const SAVED_LINE_START: &str = "saved to ";

/// The one line printed when the setup card was left without saving
/// (Esc, or Ctrl-C twice): nothing ran, nothing was recorded.
pub const SETUP_NOTHING_STARTED: &str = "setup · nothing started";

/// True for a setup launch whose card never led to a session: the
/// harness recorded no task under its id (no model), so the view has no
/// agent line for it.
fn never_started(t: &ViewTask) -> bool {
    t.setup && t.model.trim().is_empty()
}

/// Puts native-harness flags `args` into its `argv`, before the `--` that
/// opens the prompt (at the end when there is none).
pub fn harness_args(argv: &mut Vec<String>, args: &[String]) {
    let at = argv.iter().position(|a| a == "--").unwrap_or(argv.len());
    argv.splice(at..at, args.iter().cloned());
}

/// Flags of a harness `argv` whose value is the next token.
const VALUE_FLAGS: &[&str] = &["--task", "--name", "--model", "-m", "--effort", "--resume"];

/// Drops the model from a launcher-built harness `argv` (run before the
/// user's own flags go in): `--model=<m>`, and a `--model <m>` or `-m <m>`
/// pair, before `--`. A token that is another flag's value (`--name
/// --model`) stays; the prompt after `--` is untouched.
pub fn strip_model_args(argv: &mut Vec<String>) {
    let mut i = 0;
    // The token before was a kept flag that takes a value: this is it.
    let mut value = false;
    while i < argv.len() && argv[i] != "--" {
        if value {
            value = false;
            i += 1;
        } else if argv[i].starts_with("--model=") {
            argv.remove(i);
        } else if argv[i] == "--model" || argv[i] == "-m" {
            let end = (i + 2).min(argv.len());
            argv.drain(i..end);
        } else {
            value = VALUE_FLAGS.contains(&argv[i].as_str());
            i += 1;
        }
    }
}

/// Makes a native-harness `argv` run as its own screen (no `--child`):
/// the harness then opens its setup card when no model can run, records
/// the task itself, and prints the card's saved line on its way out. The
/// task id stays, so a session the card leads to lands in the view's
/// record.
pub fn setup_args(argv: &mut Vec<String>) {
    let dash = argv.iter().position(|a| a == "--").unwrap_or(argv.len());
    let mut i = 0;
    while i < dash.min(argv.len()) {
        if argv[i] == "--child" {
            argv.remove(i);
            break;
        }
        i += 1;
    }
}

/// Two Ctrl-C within this window quit the launcher, as they exit the
/// harness.
pub const DOUBLE_CTRL_C: Duration = Duration::from_secs(2);

/// The byte a Ctrl-C key sends (ETX), handed to a native harness twice
/// when the view quits.
pub const CTRL_C_BYTES: &[u8] = b"\x03";

/// How long a quit waits for a native harness to end on its Ctrl-C
/// twice before stopping it with signals.
pub const QUIT_KEYS_WAIT: Duration = Duration::from_secs(3);

/// What the footer says after the first Ctrl-C: the harness's words.
pub const CTRL_C_HINT: &str = "Ctrl-C again within 2 s exits";

/// True for Ctrl-C (a key press, any case).
fn is_ctrl_c(key: &KeyEvent) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL)
        && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C'))
}

/// Where `c` records when the rail was last cleared.
fn ctx_cleared_path(data_dir: &std::path::Path) -> std::path::PathBuf {
    data_dir.join("view-rail-cleared")
}

/// The last clear time, as seconds since the epoch in the file; `None`
/// when never cleared or unreadable.
fn read_cleared(path: &std::path::Path) -> Option<SystemTime> {
    let secs: u64 = std::fs::read_to_string(path).ok()?.trim().parse().ok()?;
    Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs))
}

/// Records the clear time, best effort: a failed write only means the
/// cleared tasks come back after a restart.
fn write_cleared(path: &std::path::Path, at: SystemTime) {
    // Rounded up, so a file written in the same second stays cleared.
    let secs = at
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() + 1);
    let _ = std::fs::write(path, secs.to_string());
}

/// The checked-out branch of `cwd`, read from `.git/HEAD` once.
pub fn git_branch(cwd: &std::path::Path) -> Option<String> {
    let mut dir = Some(cwd);
    while let Some(d) = dir {
        let head = d.join(".git").join("HEAD");
        if let Ok(text) = std::fs::read_to_string(&head) {
            let text = text.trim();
            return Some(match text.strip_prefix("ref: refs/heads/") {
                Some(b) => b.to_string(),
                None => text.chars().take(8).collect(),
            });
        }
        dir = d.parent();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEvent;
    use std::path::PathBuf;
    use std::time::Instant;

    fn key(code: KeyCode) -> TermEvent {
        TermEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn ctrl_g() -> TermEvent {
        TermEvent::Key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL))
    }

    fn live(seq: u64) -> ViewTask {
        let mut t = ViewTask::from_audit(Uuid::new_v4(), PathBuf::from("/tmp/x.jsonl"));
        t.state = TaskState::Running {
            since: Instant::now(),
        };
        t.seq = seq;
        t
    }

    /// A live agent with a screen, focused in the only pane.
    fn with_live_screen(app: &mut App) -> Uuid {
        let mut t = live(0);
        t.name = "fix login".into();
        t.screen = Some(Arc::new(std::sync::Mutex::new(vt100::Parser::new(
            10, 40, 0,
        ))));
        let id = t.id;
        app.tasks.push(t);
        app.tiles = vec![Some(id)];
        app.focus = 0;
        app.selected = Some(id);
        id
    }

    fn detected(id: govrun_core::EngineId) -> Detected {
        Detected {
            id,
            path: PathBuf::from("/bin/x"),
            version: None,
        }
    }

    #[test]
    fn the_launcher_follows_the_app_coming_and_going() {
        // A link that looks only when asked: the first look finds an app (a
        // client for a refused loopback port), later looks find it silent.
        let mut ctx = crate::test_support::context();
        ctx.link = Some(govrun_app::AppLink::with_parts(
            govrun_app::Connection::NotConnected,
            || {
                govrun_app::Connection::Connected(govrun_app::AppClient::with_api_key(
                    "http://127.0.0.1:1",
                    None,
                ))
            },
            || true,
            std::time::Duration::from_secs(3600),
        ));
        let link = ctx.app_link();
        let mut app = App::new(ctx, (20, 60));
        assert!(!app.connected);
        let until = Instant::now() + std::time::Duration::from_secs(10);
        link.retry_now();
        while !app.connected {
            assert!(Instant::now() < until, "never followed the app");
            app.poll_audits();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        // Two silent checks in a row: the launcher drops to detection off.
        let checks = link.checks();
        link.retry_now();
        let wait = Instant::now() + std::time::Duration::from_secs(5);
        while link.checks() < checks + 1 {
            assert!(Instant::now() < wait, "the second look never ran");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        link.retry_now();
        while app.connected {
            assert!(Instant::now() < until, "never followed the loss");
            app.poll_audits();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        link.stop();
    }

    #[test]
    fn tiles_keep_their_places_and_the_strip_follows_the_rail() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        let (mut a, mut b, mut c) = (live(0), live(1), live(2));
        a.name = "alpha".into();
        b.name = "bravo".into();
        c.name = "charlie".into();
        let (ida, idb, idc) = (a.id, b.id, c.id);
        app.tasks.extend([a, b, c]);
        app.tiles = vec![Some(idc)];
        app.focus = 0;
        app.selected = Some(idc);
        // `s` fills the next quadrant with the first untiled agent (rail
        // order); the tiles already there never move.
        app.on_event(key(KeyCode::Char('s')));
        assert_eq!(app.tiles, vec![Some(idc), Some(ida)]);
        app.on_event(key(KeyCode::Char('s')));
        assert_eq!(app.tiles, vec![Some(idc), Some(ida), Some(idb)]);
        app.on_event(key(KeyCode::Left));
        app.on_event(key(KeyCode::Up));
        assert_eq!(app.tiles, vec![Some(idc), Some(ida), Some(idb)]);
        // The tab strip lists them in rail order whatever the tiles' order.
        let (line, tabs) = crate::render::tab_strip(&app, 100, app.palette);
        let s: String = line.spans.iter().map(|s| s.content.to_string()).collect();
        let pos = |n: &str| s.find(n).unwrap();
        assert!(
            pos("alpha") < pos("bravo") && pos("bravo") < pos("charlie"),
            "{s}"
        );
        assert_eq!(tabs[0].2, crate::hit::Target::Tab(1), "a's tile is 1");
        assert_eq!(tabs[1].2, crate::hit::Target::Tab(2));
        assert_eq!(tabs[2].2, crate::hit::Target::Tab(0));
    }

    #[test]
    fn s_never_makes_an_empty_tile() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        let a = live(0);
        let ida = a.id;
        app.tasks.push(a);
        app.tiles = vec![Some(ida)];
        app.selected = Some(ida);
        app.on_event(key(KeyCode::Char('s')));
        assert_eq!(app.tiles, vec![Some(ida)], "no empty tile");
        assert!(app.form.is_none(), "no form either");
        assert_eq!(
            crate::render::footer_line(&app, 120)
                .spans
                .iter()
                .map(|s| s.content.to_string())
                .collect::<String>()
                .trim(),
            "every agent is already shown · n starts one"
        );
    }

    #[test]
    fn help_opens_with_question_and_esc_closes_it() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        app.on_event(key(KeyCode::Char('?')));
        assert!(app.help_open);
        app.on_event(key(KeyCode::Char('j')));
        assert!(app.help_open, "other keys leave it open");
        app.on_event(key(KeyCode::Esc));
        assert!(!app.help_open);
        app.on_event(key(KeyCode::Char('h')));
        assert_eq!(
            app.history_open,
            Some(false),
            "empty rail: expanded, so h collapses"
        );
    }

    #[test]
    fn the_form_opens_on_govrun_and_arrows_change_the_engine() {
        use govrun_core::EngineId;
        let mut app = App::new(crate::test_support::context(), (20, 60));
        // Detected out of order: the chips follow EngineId::ORDER.
        app.ctx.detected = vec![detected(EngineId::OpenCode), detected(EngineId::ClaudeCode)];
        app.open_form();
        let labels: Vec<&str> = app
            .form
            .as_ref()
            .unwrap()
            .choices
            .iter()
            .map(Choice::label)
            .collect();
        assert_eq!(labels, ["govrun", "claude-code", "opencode", "auto"]);
        let form = app.form.as_ref().unwrap();
        assert_eq!((form.field, form.engine_idx), (0, 0), "govrun is chosen");
        app.on_event(key(KeyCode::Right));
        assert_eq!(app.form.as_ref().unwrap().choice().label(), "claude-code");
        app.on_event(key(KeyCode::Left));
        app.on_event(key(KeyCode::Left));
        assert_eq!(app.form.as_ref().unwrap().choice().label(), "auto", "wraps");
        app.on_event(key(KeyCode::Right));
        assert_eq!(app.form.as_ref().unwrap().engine_idx, 0, "wraps to govrun");
    }

    #[test]
    fn launching_govrun_runs_the_native_harness_with_the_default_model() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        app.open_form();
        assert_eq!(app.form.as_ref().unwrap().engine_note(), None);
        app.on_event(key(KeyCode::Enter));
        assert!(
            app.form.is_none(),
            "launched: {:?}",
            app.form.map(|f| f.error)
        );
        assert_eq!(app.tasks.len(), 1);
        let t = &app.tasks[0];
        assert_eq!(t.engine, govrun_core::EngineId::Native);
        assert_eq!(t.model, govrun_core::NATIVE_DEFAULT_MODEL);
        assert_eq!(t.enforced, Some(false), "observed without --enforce");
        app.stop_all();
    }

    /// A native tile's start names its session: a new one after its task,
    /// a resumed one after the session it resumes, so a resumed tile shows
    /// its session id.
    #[test]
    fn a_native_tile_records_its_session_new_or_resumed() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        let recorded = |app: &App, id: Uuid| {
            app.ctx
                .audit
                .read_task(id)
                .unwrap()
                .into_iter()
                .find_map(|e| match e.kind {
                    EventKind::TaskStarted { session, .. } => Some(session),
                    _ => None,
                })
                .flatten()
        };
        let spec = || {
            let mut t = ViewTask::from_audit(Uuid::new_v4(), PathBuf::from("/tmp/x.jsonl"));
            t.engine = govrun_core::EngineId::Native;
            t.state = TaskState::Finished {
                exit_code: Some(0),
                at: chrono::Utc::now(),
            };
            let mut s = resume_spec(&t).unwrap();
            s.args.clear();
            s
        };
        let fresh = app.launch(spec()).unwrap();
        assert_eq!(recorded(&app, fresh), Some(fresh.to_string()));
        // A finished session, itself a resume of `sess-abc`: resumed here.
        let mut done = ViewTask::from_audit(Uuid::new_v4(), PathBuf::from("/tmp/x.jsonl"));
        done.engine = govrun_core::EngineId::Native;
        done.name = "fix login".into();
        done.state = TaskState::Finished {
            exit_code: Some(0),
            at: chrono::Utc::now(),
        };
        done.apply(govrun_core::Event {
            prev: None,
            id: Uuid::new_v4(),
            task_id: done.id,
            at: chrono::Utc::now(),
            kind: EventKind::TaskStarted {
                engine: govrun_core::EngineId::Native,
                model: "m".into(),
                cwd: "/w".into(),
                pid: Some(1),
                enforced: None,
                rules: None,
                name: None,
                session: Some("sess-abc".into()),
                continues: None,
            },
        });
        let done_id = done.id;
        app.tasks.push(done);
        app.resume_here(done_id);
        let resumed = app.selected.unwrap();
        assert_ne!(resumed, done_id);
        assert_eq!(recorded(&app, resumed), Some("sess-abc".to_string()));
        // A resume of a session not known here names none.
        let mut unknown = spec();
        unknown.args = vec!["--resume".into(), "ffffffff".into()];
        let id = app.launch(unknown).unwrap();
        assert_eq!(recorded(&app, id), None);
        app.stop_all();
    }

    #[test]
    fn n_opens_a_new_tile_when_there_is_room_else_replaces_the_focused_agent() {
        let mut app = App::new(crate::test_support::context(), (40, 160));
        app.set_terminal_size(160, 40);
        app.tasks.push(live(0));
        let first = app.tasks[0].id;
        app.tiles = vec![Some(first)];
        app.focus_first_for_test();
        let second = Uuid::new_v4();
        app.place_new(second);
        assert_eq!(app.tiles, vec![Some(first), Some(second)], "a new tile");
        assert_eq!(app.selected, Some(second));

        // No room (every pane in use): the focused tile takes it.
        let full: Vec<Option<Uuid>> = (0..MAX_PANES).map(|_| Some(Uuid::new_v4())).collect();
        app.tiles = full.clone();
        app.focus_first_for_test();
        let third = Uuid::new_v4();
        app.place_new(third);
        assert_eq!(app.tiles.len(), MAX_PANES);
        assert_eq!(app.tiles[0], Some(third), "replaces the focused agent");
        assert_eq!(app.tiles[1..], full[1..]);
    }

    #[test]
    fn c_clears_finished_agents_off_the_rail_and_keeps_them_off() {
        let ctx = crate::test_support::context();
        let data_dir = ctx.data_dir.clone();
        let mut app = App::new(ctx, (20, 60));
        app.tasks.push(live(0));
        let mut done = ViewTask::from_audit(Uuid::new_v4(), PathBuf::from("/tmp/y.jsonl"));
        done.state = TaskState::Finished {
            exit_code: Some(0),
            at: chrono::Utc::now(),
        };
        let done_id = done.id;
        app.tasks.push(done);
        app.tiles = vec![Some(done_id)];
        app.selected = Some(done_id);
        app.on_event(key(KeyCode::Char('c')));
        assert_eq!(app.tasks.len(), 1, "the running agent stays");
        assert!(app.tasks[0].is_live());
        assert!(!app.tiles.contains(&Some(done_id)));
        assert_ne!(app.selected, Some(done_id));
        let msg = app.message.clone().unwrap_or_default();
        assert!(
            msg.contains("cleared 1 finished agent") && msg.contains("audit kept (govrun agents)"),
            "{msg}"
        );
        // Recorded for the next start, and nothing left to clear now.
        let again = App::new(crate::test_support::context_in(&data_dir), (20, 60));
        assert!(again.cleared_at.is_some());
        app.on_event(key(KeyCode::Char('c')));
        assert!(
            app.message
                .unwrap_or_default()
                .starts_with("nothing to clear")
        );
    }

    #[test]
    fn model_prefixes_name_their_engine() {
        use govrun_core::EngineId;
        assert_eq!(
            model_engine("opencode/big-pickle"),
            Some(EngineId::OpenCode)
        );
        assert_eq!(model_engine("claude-sonnet-5"), Some(EngineId::ClaudeCode));
        assert_eq!(model_engine("Claude"), Some(EngineId::ClaudeCode));
        assert_eq!(model_engine("gemini-2.5-pro"), Some(EngineId::Gemini));
        for m in ["gpt-5.5", "o1", "o3-mini", "o4-mini", "codex-mini"] {
            assert_eq!(model_engine(m), Some(EngineId::Codex), "{m}");
        }
        assert_eq!(model_engine("gpt5"), None);
        assert_eq!(model_engine("llama3"), None);
        assert_eq!(model_engine("opencode"), None, "the provider form only");
        assert!(
            MODEL_PREFIXES.iter().all(|(_, e)| *e != EngineId::Native),
            "nothing auto-picks the native harness yet"
        );
        assert_eq!(model_engine("govrun"), None);
    }

    #[test]
    fn auto_picks_from_the_model_and_a_mismatch_warns() {
        use govrun_core::EngineId;
        let mut form = Form::new(vec![
            detected(EngineId::ClaudeCode),
            detected(EngineId::Codex),
            detected(EngineId::OpenCode),
        ]);
        let auto = form.choices.len() - 1;
        form.engine_idx = auto;
        assert_eq!(form.engine_note(), None, "no model, nothing to say");
        form.model = "opencode/big-pickle".into();
        assert_eq!(form.choose().unwrap().id, EngineId::OpenCode);
        assert_eq!(
            form.engine_note(),
            Some(("engine auto → OpenCode".to_string(), false))
        );
        form.model = "gpt-5.5".into();
        assert_eq!(form.choose().unwrap().id, EngineId::Codex);
        // An explicit engine that contradicts the model warns, and still
        // launches the engine chosen.
        form.model = "opencode/big-pickle".into();
        form.engine_idx = 1;
        assert_eq!(
            form.engine_note(),
            Some((
                "model looks like OpenCode, engine is Claude Code · Enter launches anyway"
                    .to_string(),
                true
            ))
        );
        assert_eq!(form.choose().unwrap().id, EngineId::ClaudeCode);
        form.engine_idx = 3;
        assert_eq!(form.engine_note(), None, "they agree");
        form.model = "some-local-model".into();
        form.engine_idx = 1;
        assert_eq!(
            form.engine_note(),
            None,
            "an unknown model is not a mismatch"
        );
    }

    #[test]
    fn inspector_keys_select_tabs_show_and_hide_the_watch() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        assert_eq!(app.inspector_tab, InspectorTab::Governance);
        assert_eq!(app.layout_opts().inspector, Inspector::Governance);
        let cmd = |app: &mut App, c: char| app.on_event(key(KeyCode::Char(c)));
        cmd(&mut app, 'w');
        assert_eq!(
            (app.inspector_tab, app.inspector_collapsed),
            (InspectorTab::Watch, false)
        );
        // The watch keeps its height whatever it holds: no 8/16 cycle.
        assert_eq!(app.layout_opts().inspector, Inspector::Watch(WATCH_ROWS));
        cmd(&mut app, 'w');
        assert!(app.inspector_collapsed, "w again hides it");
        assert_eq!(app.watch_rows, WATCH_ROWS);
        cmd(&mut app, 'w');
        assert_eq!(app.layout_opts().inspector, Inspector::Watch(WATCH_ROWS));
        cmd(&mut app, 'g');
        assert_eq!(app.layout_opts().inspector, Inspector::Governance);
        cmd(&mut app, 'i');
        assert_eq!(app.layout_opts().inspector, Inspector::Collapsed);
        cmd(&mut app, 'i');
        assert_eq!(app.layout_opts().inspector, Inspector::Governance);
        // The height follows the terminal only.
        app.set_terminal_size(80, 24);
        assert_eq!(app.watch_rows, layout_mod::WATCH_ROWS_MIN);
        app.set_terminal_size(120, 40);
        assert_eq!(app.watch_rows, WATCH_ROWS);
    }

    #[test]
    fn tab_walks_engine_model_prompt_name() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        app.open_form();
        assert_eq!(
            app.form.as_ref().unwrap().field,
            0,
            "opens on the engine row"
        );
        app.on_event(key(KeyCode::Right));
        app.on_event(key(KeyCode::Tab));
        app.on_event(key(KeyCode::Char('x')));
        app.on_event(key(KeyCode::Tab));
        app.on_event(key(KeyCode::Char('p')));
        app.on_event(key(KeyCode::Tab));
        app.on_event(key(KeyCode::Char('n')));
        let form = app.form.as_ref().unwrap();
        assert_eq!(
            (
                form.model.as_str(),
                form.prompt.as_str(),
                form.name.as_str()
            ),
            ("x", "p", "n")
        );
        app.on_event(key(KeyCode::Tab));
        assert_eq!(app.form.as_ref().unwrap().field, 0, "and round again");
        app.on_event(key(KeyCode::BackTab));
        assert_eq!(app.form.as_ref().unwrap().field, 3);
    }

    #[test]
    fn arrows_in_a_text_field_leave_the_engine_alone() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        app.ctx.detected = vec![detected(govrun_core::EngineId::OpenCode)];
        app.open_form();
        {
            let form = app.form.as_mut().unwrap();
            form.field = 2;
            form.prompt = "abc".into();
        }
        app.on_event(key(KeyCode::Left));
        app.on_event(key(KeyCode::Char('x')));
        let form = app.form.as_ref().unwrap();
        assert_eq!(form.prompt, "abcx");
        assert_eq!(form.engine_idx, 0, "engine unchanged");
        assert_eq!(form.field, 2);
    }

    #[test]
    fn typing_on_the_engine_row_starts_the_model() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        app.open_form();
        app.on_event(key(KeyCode::Char('c')));
        assert_eq!(app.form.as_ref().unwrap().model, "c");
    }

    #[test]
    fn focus_stops_at_the_edges() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        app.tiles = vec![None, None];
        app.focus = 0;
        app.on_event(key(KeyCode::Left));
        assert_eq!(app.focus, 0, "no wrap to the right pane");
        app.on_event(key(KeyCode::Right));
        assert_eq!(app.focus, 1);
        app.on_event(key(KeyCode::Right));
        assert_eq!(app.focus, 1, "no wrap to the left pane");
    }

    /// An app with `n` live agents, each tiled, at 160x50.
    fn tiled(n: usize) -> (App, Vec<Uuid>) {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        app.set_terminal_size(160, 50);
        let mut ids = Vec::new();
        for i in 0..n {
            let mut t = live(i as u64);
            t.name = format!("agent {i}");
            ids.push(t.id);
            app.tasks.push(t);
        }
        app.tiles = ids.iter().map(|id| Some(*id)).collect();
        app.focus = 0;
        app.selected = Some(ids[0]);
        (app, ids)
    }

    fn no_twins(app: &App) {
        let shown: Vec<Uuid> = app.tiles.iter().flatten().copied().collect();
        let set: HashSet<Uuid> = shown.iter().copied().collect();
        assert_eq!(
            set.len(),
            shown.len(),
            "two tiles show one agent: {:?}",
            app.tiles
        );
    }

    #[test]
    fn arrows_move_focus_between_tiles_and_never_rebind_them() {
        let (mut app, ids) = tiled(4);
        let before = app.tiles.clone();
        // 2x2 at 160x50: 0 1 / 2 3.
        app.on_event(key(KeyCode::Down));
        assert_eq!(app.focus, 2);
        app.on_event(key(KeyCode::Down));
        assert_eq!(app.focus, 2, "no wrap at the bottom");
        app.on_event(key(KeyCode::Right));
        assert_eq!(app.focus, 3);
        app.on_event(key(KeyCode::Up));
        assert_eq!(app.focus, 1);
        app.on_event(key(KeyCode::Right));
        assert_eq!(app.focus, 1, "no wrap at the right edge");
        app.on_event(key(KeyCode::Left));
        assert_eq!(app.focus, 0);
        assert_eq!(app.tiles, before, "arrows never change what a tile shows");
        assert_eq!(app.selected, Some(ids[0]));
    }

    #[test]
    fn tab_and_shift_tab_walk_the_tiles_and_wrap() {
        let (mut app, ids) = tiled(3);
        let before = app.tiles.clone();
        // A column on screen with no call rows has no keys to take: Tab
        // wraps to the first tile.
        app.column_drawn = true;
        let mut seen = Vec::new();
        for _ in 0..4 {
            app.on_event(key(KeyCode::Tab));
            seen.push(app.focus);
        }
        assert_eq!(seen, [1, 2, 0, 1]);
        app.on_event(key(KeyCode::BackTab));
        assert_eq!(app.focus, 0);
        app.on_event(key(KeyCode::BackTab));
        assert_eq!(app.focus, 2, "Shift-Tab wraps to the last tile");
        assert_eq!(app.selected, Some(ids[2]));
        assert_eq!(app.tiles, before, "Tab never changes what a tile shows");
        assert_eq!(app.column_row, None);
    }

    #[test]
    fn j_and_k_rebind_the_focused_tile_or_focus_the_tile_that_shows_the_agent() {
        let (mut app, ids) = tiled(2);
        let mut third = live(2);
        third.name = "agent 2".into();
        let c = third.id;
        app.tasks.push(third);
        // j onto agent 1, already in tile 1: that tile is focused.
        app.on_event(key(KeyCode::Char('j')));
        assert_eq!((app.focus, app.selected), (1, Some(ids[1])));
        // j onto agent 2, in no tile: the focused tile shows it.
        app.on_event(key(KeyCode::Char('j')));
        assert_eq!(app.selected, Some(c));
        assert!(app.tiles.contains(&Some(c)));
        no_twins(&app);
        app.on_event(key(KeyCode::Char('k')));
        no_twins(&app);
    }

    #[test]
    fn two_tiles_never_show_the_same_agent() {
        let (mut app, _) = tiled(3);
        let mut extra = live(3);
        extra.name = "agent 3".into();
        app.tasks.push(extra);
        app.tiles.truncate(2);
        let keys = [
            KeyCode::Char('j'),
            KeyCode::Down,
            KeyCode::Char('k'),
            KeyCode::Right,
            KeyCode::Char('j'),
            KeyCode::Char('s'),
            KeyCode::Up,
            KeyCode::Char('j'),
            KeyCode::Left,
            KeyCode::Char('k'),
            KeyCode::Char('s'),
            KeyCode::Char('j'),
            KeyCode::Char('j'),
        ];
        for k in keys.iter().cycle().take(60) {
            app.form = None;
            app.on_event(key(*k));
            no_twins(&app);
        }
        // Picking a tiled agent from the rail focuses its tile.
        let id = app.tiles[0].unwrap();
        app.focus = app.tiles.len() - 1;
        app.pick(id);
        assert_eq!(app.focus, 0);
        no_twins(&app);
    }

    #[test]
    fn a_split_never_makes_a_tile_too_small_to_draw_in() {
        // 120x40 with the governance column: two stacked tiles fit; a
        // third would be 27 columns wide, so the column collapses on its
        // own and the grid gets the width.
        let (mut app, _) = tiled(3);
        app.set_terminal_size(120, 40);
        app.tiles.truncate(2);
        assert!(app.column_shown(120));
        app.on_event(key(KeyCode::Char('s')));
        assert_eq!(app.tiles.len(), 3);
        assert!(!app.column_shown(120));
        // Off with `g` and on again: the same grid.
        app.on_event(key(KeyCode::Char('g')));
        assert!(!app.column_on);
        assert_eq!(app.column_note(), None);
        // Turning the column back on keeps the grid: the column would
        // leave the tiles under 56 columns, so it stays collapsed and the
        // footer says why. No tile is ever under 40 columns.
        app.on_event(key(KeyCode::Char('g')));
        assert_eq!(app.tiles.len(), 3);
        assert!(app.column_on && !app.column_shown(120));
        assert_eq!(
            app.column_note(),
            Some("column hidden · tiles need the width")
        );
        assert!(
            app.tile_rects_for(3)
                .iter()
                .all(|r| r.width >= layout_mod::MIN_TILE_COLS)
        );
        // A shrinking terminal closes tiles too; one always stays.
        app.set_terminal_size(80, 24);
        assert!(app.room_for_tiles(app.tiles.len()));
        no_twins(&app);
    }

    #[test]
    fn w_beside_the_column_shows_and_hides_the_watch() {
        let (mut app, _) = tiled(1);
        assert!(app.column_shown(160));
        // Gone by default: the column carries the calls, so no summary
        // row repeats them under the tile.
        assert_eq!(app.layout_opts().inspector, Inspector::Hidden);
        app.on_event(key(KeyCode::Char('w')));
        assert!(
            app.watch_on && !app.inspector_collapsed,
            "w shows the watch"
        );
        assert!(matches!(app.layout_opts().inspector, Inspector::Watch(_)));
        app.on_event(key(KeyCode::Char('w')));
        assert!(!app.watch_on, "w hides it again");
        assert_eq!(app.layout_opts().inspector, Inspector::Hidden);
        let foot = crate::render::footer_line(&app, 160);
        let s: String = foot.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(!s.contains("w watch"), "six hints: {s}");
    }

    #[test]
    fn default_names_get_a_number_when_taken() {
        let taken = ["list files", "list files 2", "fix it"];
        assert_eq!(
            unique_name("list files", taken.iter().copied()),
            "list files 3"
        );
        assert_eq!(unique_name("fix it", taken.iter().copied()), "fix it 2");
        assert_eq!(unique_name("new one", taken.iter().copied()), "new one");
    }

    #[test]
    fn q_inside_help_quits_and_closing_lines_restore_first() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        app.on_event(key(KeyCode::Char('?')));
        assert!(app.help_open);
        app.on_event(key(KeyCode::Char('q')));
        assert!(!app.help_open);
        assert!(app.quit, "no agents running: q quits from the overlay");
        assert!(app.closing_lines().is_empty(), "nothing launched: no lines");
        let mut t = live(0);
        t.stopped_by_user = true;
        t.name = "lister".into();
        t.enforced = Some(false);
        let id = t.id.to_string();
        let ev = |kind| govrun_core::Event {
            prev: None,
            id: Uuid::new_v4(),
            task_id: t.id,
            at: chrono::Utc::now(),
            kind,
        };
        let (start, done) = (
            ev(EventKind::ToolCallStarted {
                tool: "bash".into(),
                summary: "ls".into(),
                subject: String::new(),
            }),
            ev(EventKind::ToolCall {
                tool: "bash".into(),
                command: Some("ls".into()),
                paths: vec![],
                exit_code: Some(0),
                bytes_returned: 1,
                error: None,
            }),
        );
        let would = |tool: &str| {
            ev(EventKind::Verdict {
                tool: tool.into(),
                verdict: govrun_core::VerdictKind::Deny,
                rule: Some("would block · rule".into()),
                reason: None,
            })
        };
        let (s2, s3) = (
            ev(EventKind::ToolCallStarted {
                tool: "rm".into(),
                summary: "rm a".into(),
                subject: String::new(),
            }),
            ev(EventKind::ToolCallStarted {
                tool: "mv".into(),
                summary: "mv a".into(),
                subject: String::new(),
            }),
        );
        let (w2, w3) = (would("rm"), would("mv"));
        t.apply(start);
        t.apply(done);
        assert_eq!(
            closing_line(&t),
            format!(
                "agent lister ({}) · stopped by you · 1 recorded · $0.00",
                &id[..8]
            )
        );
        assert_eq!(agent_lines(&t)[1], "  audit /tmp/x.jsonl");
        // An observed agent cannot block: its denies would have.
        for e in [s2, w2, s3, w3] {
            t.apply(e);
        }
        assert_eq!(
            closing_line(&t),
            format!(
                "agent lister ({}) · stopped by you · 3 recorded · 2 would block · $0.00",
                &id[..8]
            )
        );
        let mut t = live(0);
        t.stopped_by_user = true;
        t.name = "lister".into();
        t.enforced = Some(false);
        let id = t.id.to_string();
        let ev = |kind| govrun_core::Event {
            prev: None,
            id: Uuid::new_v4(),
            task_id: t.id,
            at: chrono::Utc::now(),
            kind,
        };
        let deny = |tool: &str| {
            ev(EventKind::Verdict {
                tool: tool.into(),
                verdict: govrun_core::VerdictKind::Deny,
                rule: Some("rule".into()),
                reason: None,
            })
        };
        for e in [
            ev(EventKind::ToolCallStarted {
                tool: "bash".into(),
                summary: "ls".into(),
                subject: String::new(),
            }),
            ev(EventKind::ToolCall {
                tool: "bash".into(),
                command: Some("ls".into()),
                paths: vec![],
                exit_code: Some(0),
                bytes_returned: 1,
                error: None,
            }),
            ev(EventKind::ToolCallStarted {
                tool: "rm".into(),
                summary: "rm a".into(),
                subject: String::new(),
            }),
            deny("rm"),
            ev(EventKind::ToolCallStarted {
                tool: "mv".into(),
                summary: "mv a".into(),
                subject: String::new(),
            }),
            deny("mv"),
        ] {
            t.apply(e);
        }
        assert_eq!(
            closing_line(&t),
            format!(
                "agent lister ({}) · stopped by you · 3 recorded · 2 would block · $0.00",
                &id[..8]
            ),
            "observed: its denies would have blocked"
        );
        t.enforced = Some(true);
        t.spend_usd = 0.0012;
        assert_eq!(
            closing_line(&t),
            format!(
                "agent lister ({}) · stopped by you · 3 checked · 2 blocked · $0.0012",
                &id[..8]
            )
        );
        // The counts are the column's first line, whatever the path.
        assert_eq!(audit_counts(&t), crate::render::counter_phrase(&t));
    }

    #[test]
    fn j_walks_running_agents_and_done_only_when_expanded() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        let run = live(0);
        let run_id = run.id;
        app.tasks.push(run);
        let mut done = ViewTask::from_audit(Uuid::new_v4(), PathBuf::from("/tmp/y.jsonl"));
        done.state = TaskState::Finished {
            exit_code: Some(0),
            at: chrono::Utc::now(),
        };
        let done_id = done.id;
        app.tasks.push(done);
        assert!(!app.history_expanded(), "collapsed while an agent runs");
        app.on_event(key(KeyCode::Char('j')));
        app.on_event(key(KeyCode::Char('j')));
        assert!(!app.history_expanded(), "j never opens Done");
        assert_eq!(
            app.tiles,
            vec![Some(run_id)],
            "a previous agent never fills a tile"
        );
        app.on_event(key(KeyCode::Char('h')));
        assert!(app.history_expanded());
        app.on_event(key(KeyCode::Char('j')));
        assert_eq!(app.selected, Some(done_id), "expanded, Done is walked");
        app.on_event(key(KeyCode::Char('h')));
        assert!(!app.history_expanded());
    }

    #[test]
    fn short_terminals_keep_a_small_watch() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        app.set_terminal_rows(24);
        assert_eq!(app.watch_rows, layout_mod::WATCH_ROWS_MIN);
    }

    #[test]
    fn govrun_mode_n_opens_the_form_and_q_quits() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        with_live_screen(&mut app);
        assert!(!app.typing, "GovRun mode by default");
        app.on_event(key(KeyCode::Char('n')));
        assert!(app.form.is_some());
        assert!(app.sent.is_empty(), "a GovRun key never reaches the agent");
        app.on_event(key(KeyCode::Esc));
        assert!(app.form.is_none(), "Esc closes the form");
        app.on_event(key(KeyCode::Char('x')));
        app.tasks.clear();
        app.tiles = vec![None];
        app.on_event(key(KeyCode::Char('q')));
        assert!(app.quit, "nothing running: q quits");
    }

    #[test]
    fn q_quits_at_once_when_no_agent_runs_here() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        app.tasks.push(live(0));
        app.tasks[0].owned = None;
        // `running` counts this window's agents only; none are owned here,
        // so q quits at once.
        app.on_event(key(KeyCode::Char('q')));
        assert!(app.quit);
    }

    #[test]
    fn terminal_mode_sends_every_key_and_ctrl_g_comes_back() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        with_live_screen(&mut app);
        app.on_event(key(KeyCode::Enter));
        assert!(app.typing, "Enter types into the focused agent");
        app.on_event(key(KeyCode::Char('n')));
        app.on_event(key(KeyCode::Char('q')));
        app.on_event(key(KeyCode::Esc));
        app.on_event(TermEvent::Key(KeyEvent::new(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
        )));
        assert_eq!(
            app.sent,
            vec![b"n".to_vec(), b"q".to_vec(), vec![0x1b], vec![0x03]],
            "n, q, Esc and Ctrl-C all reach the agent"
        );
        assert!(app.form.is_none() && !app.quit);
        app.on_event(ctrl_g());
        assert!(!app.typing, "Ctrl-G alone comes back");
        assert_eq!(app.sent.len(), 4, "Ctrl-G itself is not sent");
        app.on_event(key(KeyCode::Char('n')));
        assert!(app.form.is_some(), "GovRun keys again");
    }

    const ELSEWHERE_MSG: &str = super::ELSEWHERE_HINT;

    fn elsewhere_app() -> App {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        let mut other = live(0);
        other.state = TaskState::Elsewhere;
        let id = other.id;
        app.tasks.push(other);
        app.tiles = vec![Some(id)];
        app
    }

    #[test]
    fn enter_on_a_mirrored_tile_says_where_to_type() {
        let mut app = elsewhere_app();
        app.on_event(key(KeyCode::Enter));
        assert!(!app.typing);
        assert_eq!(app.message.as_deref(), Some(ELSEWHERE_MSG));
    }

    #[test]
    fn an_unbound_letter_on_a_mirrored_tile_says_where_to_type() {
        let mut app = elsewhere_app();
        app.on_event(key(KeyCode::Char('e')));
        assert_eq!(app.message.as_deref(), Some(ELSEWHERE_MSG));
        // A bound letter keeps working.
        app.message = None;
        app.on_event(key(KeyCode::Char('z')));
        assert!(app.zoom);
        assert!(app.message.is_none());
        // The same letter in a live tile's typing mode is forwarded.
        let mut live_app = App::new(crate::test_support::context(), (20, 60));
        with_live_screen(&mut live_app);
        live_app.on_event(key(KeyCode::Enter));
        live_app.on_event(key(KeyCode::Char('e')));
        assert_eq!(live_app.sent, vec![b"e".to_vec()]);
        assert!(live_app.message.is_none());
    }

    #[test]
    fn enter_types_only_into_a_live_agent_in_the_focused_pane() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        app.on_event(key(KeyCode::Enter));
        assert!(!app.typing);
        assert_eq!(
            app.message.as_deref(),
            Some("no agent in this pane · n starts one")
        );
        let mut other = live(0);
        other.state = TaskState::Elsewhere;
        let id = other.id;
        app.tasks.push(other);
        app.tiles = vec![Some(id)];
        app.on_event(key(KeyCode::Enter));
        assert!(!app.typing);
        assert!(app.message.unwrap().contains("another window"));
    }

    #[test]
    fn terminal_mode_ends_with_its_agent() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        with_live_screen(&mut app);
        app.on_event(key(KeyCode::Enter));
        assert!(app.typing);
        app.tasks[0].state = TaskState::Finished {
            exit_code: Some(0),
            at: chrono::Utc::now(),
        };
        app.settle_typing();
        assert!(!app.typing);
    }

    #[test]
    fn a_launch_from_the_form_names_the_agent() {
        assert_eq!(
            govrun_core::default_agent_name(Some("fix the flaky login test now"), "/w/shop"),
            "fix the flaky login"
        );
        assert_eq!(govrun_core::default_agent_name(Some(""), "/w/shop"), "shop");
        assert_eq!(
            govrun_core::given_agent_name(Some("  ")),
            None,
            "an empty name field takes the default"
        );
    }

    fn ctrl_c() -> TermEvent {
        TermEvent::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL))
    }

    #[test]
    fn ctrl_c_twice_within_two_seconds_quits_the_launcher() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        app.on_event(ctrl_c());
        assert!(!app.quit, "one Ctrl-C only warns");
        assert!(app.ctrl_c_pending(Instant::now()));
        let footer = crate::render::footer_line(&app, 80);
        let footer: String = footer.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(footer.contains("Ctrl-C again within 2 s exits"), "{footer}");
        app.on_event(ctrl_c());
        assert!(app.quit, "the second within 2 s quits");

        // Two more than 2 s apart: the first window has closed.
        let mut app = App::new(crate::test_support::context(), (20, 60));
        let k = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        let t0 = Instant::now();
        app.ctrl_c_at(&k, t0);
        assert!(
            app.expire_ctrl_c(t0 + Duration::from_millis(2_100)),
            "the hint goes"
        );
        assert!(!app.ctrl_c_pending(t0 + Duration::from_millis(2_100)));
        app.ctrl_c_at(&k, t0 + Duration::from_millis(2_100));
        assert!(!app.quit, "a new first Ctrl-C");
        app.ctrl_c_at(&k, t0 + Duration::from_millis(3_900));
        assert!(app.quit);
    }

    #[test]
    fn ctrl_c_twice_quits_from_the_form_and_the_help_overlay_too() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        app.open_form();
        app.on_event(ctrl_c());
        assert!(app.form.is_some() && !app.quit);
        app.on_event(ctrl_c());
        assert!(app.quit);
        let mut app = App::new(crate::test_support::context(), (20, 60));
        app.help_open = true;
        app.on_event(ctrl_c());
        app.on_event(ctrl_c());
        assert!(app.quit);
    }

    #[test]
    fn the_first_ctrl_c_still_reaches_a_typing_agent() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        with_live_screen(&mut app);
        app.on_event(key(KeyCode::Enter));
        assert!(app.typing);
        app.on_event(ctrl_c());
        assert_eq!(app.sent, vec![vec![0x03]], "the agent gets the first");
        assert!(!app.quit && app.typing);
        app.on_event(key(KeyCode::Char('y')));
        app.on_event(ctrl_c());
        assert!(app.quit, "a second within 2 s quits the launcher");
        assert_eq!(
            app.sent,
            vec![vec![0x03], b"y".to_vec()],
            "the quitting Ctrl-C is the launcher's"
        );
    }

    #[test]
    fn the_form_default_name_follows_the_prompt_as_it_is_typed() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        let dir = crate::model::basename(&app.ctx.cwd);
        app.open_form();
        let shown = |app: &App| {
            app.form
                .as_ref()
                .unwrap()
                .default_name(&app.ctx.cwd, app.names_here())
        };
        assert_eq!(shown(&app), dir, "no prompt: the directory");
        // Earlier sessions under the same HOME (not launched here) take
        // no name: the default stays the directory, as `--plain` names it.
        let mut earlier = live(9);
        earlier.name = dir.clone();
        earlier.state = TaskState::Finished {
            exit_code: Some(0),
            at: chrono::Utc::now(),
        };
        app.tasks.push(earlier);
        let mut elsewhere = live(10);
        elsewhere.name = dir.clone();
        app.tasks.push(elsewhere);
        assert_eq!(shown(&app), dir, "other sessions' names are not taken");
        app.tasks.clear();
        // Tab to the prompt and type it a key at a time.
        app.on_event(key(KeyCode::Tab));
        app.on_event(key(KeyCode::Tab));
        let mut typed = String::new();
        for c in "fix the flaky login test now".chars() {
            app.on_event(key(KeyCode::Char(c)));
            typed.push(c);
            assert_eq!(
                shown(&app),
                govrun_core::default_agent_name(Some(&typed), "/unused"),
                "after {typed:?}"
            );
        }
        assert_eq!(shown(&app), "fix the flaky login", "the first four words");
        app.on_event(key(KeyCode::Enter));
        assert!(app.form.is_none(), "launched");
        assert_eq!(
            app.tasks[0].name, "fix the flaky login",
            "not the directory"
        );
        // The same prompt again: unique.
        app.open_form();
        app.form.as_mut().unwrap().prompt = "fix the flaky login test now".into();
        assert_eq!(shown(&app), "fix the flaky login 2");
        // A typed name wins; an emptied prompt falls back to the directory.
        let form = app.form.as_mut().unwrap();
        form.prompt.clear();
        assert_eq!(shown(&app), dir);
        let form = app.form.as_mut().unwrap();
        form.name = "  docs pass ".into();
        assert_eq!(
            form.launch_name(std::path::Path::new("/w/shop"), std::iter::empty()),
            "docs pass"
        );
        app.stop_all();
    }

    #[test]
    fn with_the_other_engines_off_tab_walks_model_prompt_name_only() {
        let mut ctx = crate::test_support::context();
        ctx.other_engines = false;
        let mut app = App::new(ctx, (20, 60));
        app.open_form();
        let form = app.form.as_ref().unwrap();
        assert!(!form.engine_row());
        assert_eq!((form.first_field(), form.field), (1, 1));
        app.on_event(key(KeyCode::Left));
        app.on_event(key(KeyCode::Tab));
        assert_eq!(app.form.as_ref().unwrap().field, 2);
        app.on_event(key(KeyCode::Tab));
        assert_eq!(app.form.as_ref().unwrap().field, 3);
        app.on_event(key(KeyCode::Tab));
        assert_eq!(app.form.as_ref().unwrap().field, 1, "never the engine row");
        app.on_event(key(KeyCode::BackTab));
        assert_eq!(app.form.as_ref().unwrap().field, 3);
        assert_eq!(app.form.as_ref().unwrap().choice().label(), "govrun");
        // With the engines on, the row is back and the arrows work.
        app.ctx.other_engines = true;
        app.ctx.detected = vec![detected(govrun_core::EngineId::Codex)];
        app.open_form();
        assert_eq!(app.form.as_ref().unwrap().field, 0);
        app.on_event(key(KeyCode::Right));
        assert_eq!(app.form.as_ref().unwrap().choice().label(), "codex");
    }

    #[test]
    fn a_setup_launch_drops_child_and_prints_the_saved_line_once() {
        let mut argv: Vec<String> = [
            "/bin/govrun",
            "harness",
            "--child",
            "--task",
            "abc",
            "--model=claude-sonnet-5",
            "--",
            "--child",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        setup_args(&mut argv);
        assert_eq!(
            argv,
            [
                "/bin/govrun",
                "harness",
                "--task",
                "abc",
                "--model=claude-sonnet-5",
                "--",
                "--child"
            ],
            "the harness runs as its own screen; the prompt is untouched"
        );
        // The card saved without its key: the harness printed the line on
        // its screen and ended; the view prints that line alone.
        let mut app = App::new(crate::test_support::context(), (20, 60));
        app.ctx.opened = Opened::Harness;
        let mut t = live(0);
        t.setup = true;
        t.engine = govrun_core::EngineId::Native;
        let parser = std::sync::Arc::new(std::sync::Mutex::new(vt100::Parser::new(10, 120, 0)));
        parser.lock().unwrap().process(
            b"saved to .govrun/policy.toml \xc2\xb7 set ANTHROPIC_API_KEY in your shell, then run govrun again\r\n",
        );
        t.screen = Some(parser);
        let id = t.id;
        app.tasks.push(t);
        app.tiles = vec![Some(id)];
        app.home_task = Some(id);
        assert_eq!(app.setup_saved_line(), None, "still running");
        app.tasks[0].state = TaskState::Finished {
            exit_code: Some(0),
            at: chrono::Utc::now(),
        };
        let line = "saved to .govrun/policy.toml · set ANTHROPIC_API_KEY in your shell, then run govrun again";
        assert_eq!(app.setup_saved_line().as_deref(), Some(line));
        assert_eq!(app.harness_exit_lines(), vec![line.to_string()]);
        assert!(
            !app.closing_lines().iter().any(|l| l.starts_with("agent ")),
            "a setup task has no agent line: {:?}",
            app.closing_lines()
        );
        // The card left without saving (Esc, or Ctrl-C twice: the harness
        // exits 0 or 130 and the view takes its code): nothing ran and
        // nothing was recorded, so one line saying so, no agent line and
        // no audit path.
        app.tasks[0].screen = Some(std::sync::Arc::new(std::sync::Mutex::new(
            vt100::Parser::new(10, 120, 0),
        )));
        assert_eq!(app.setup_saved_line(), None);
        assert_eq!(
            app.harness_exit_lines(),
            vec![SETUP_NOTHING_STARTED.to_string()],
            "the card left: one line"
        );
        assert_eq!(SETUP_NOTHING_STARTED, "setup · nothing started");
        // (The task here is not owned, so `closing_lines`, which lists
        // the agents this view launched, has nothing; the launched card
        // is covered in the crate's tests.)
        assert!(app.closing_lines().is_empty());
        // The session the card led to (the harness recorded a task under
        // the same id, with a model) is an ordinary agent: the usual two.
        app.tasks[0].model = "claude-sonnet-5".into();
        let lines = app.harness_exit_lines();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].starts_with("agent "), "{lines:?}");
        assert!(lines[1].starts_with("  audit "), "{lines:?}");
    }

    /// A live task running `script` in a shell.
    #[cfg(unix)]
    fn spawn_live(app: &mut App, engine: govrun_core::EngineId, script: &str) -> Uuid {
        let launch = govrun_engines::Launch {
            argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
            env: vec![("PATH".into(), "/usr/bin:/bin".into())],
            visibility: govrun_core::Visibility::Process,
            notices: Vec::new(),
        };
        let mut t = live(app.tasks.len() as u64);
        t.engine = engine;
        t.name = format!("{engine:?}");
        let (owned, screen) = OwnedPty::spawn(
            t.id,
            app.ctx.audit.clone(),
            &launch,
            &std::env::temp_dir(),
            10,
            40,
            app.dirty.clone(),
            |_| {},
        )
        .expect("spawn");
        t.owned = Some(owned);
        t.screen = Some(screen);
        let id = t.id;
        app.tasks.push(t);
        id
    }

    #[cfg(unix)]
    #[test]
    fn a_quit_hands_a_native_harness_its_keys_and_stops_other_engines() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        app.ctx.opened = Opened::Harness;
        // Shells that ignore Ctrl-C's signal, so the quit's keys can be
        // observed before anything ends.
        let native = spawn_live(
            &mut app,
            govrun_core::EngineId::Native,
            "trap '' INT; echo listening; sleep 30",
        );
        let other = spawn_live(
            &mut app,
            govrun_core::EngineId::Codex,
            "trap '' INT; echo listening; sleep 30",
        );
        // The keys go once both shells ignore them.
        for id in [native, other] {
            let until = Instant::now() + Duration::from_secs(20);
            let listens = |app: &App| {
                app.tasks.iter().any(|t| {
                    t.id == id
                        && t.screen
                            .as_ref()
                            .is_some_and(|s| lock(s).screen().contents().contains("listening"))
                })
            };
            while !listens(&app) && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        app.tiles = vec![Some(native)];
        app.selected = Some(native);
        app.home_task = Some(native);
        let finished = |app: &App, id: Uuid| -> Option<govrun_core::FinishReason> {
            let evs = app.ctx.audit.read_task(id).unwrap_or_default();
            govrun_core::FinishReason::of(&evs)
        };
        app.on_event(ctrl_c());
        app.on_event(ctrl_c());
        assert!(app.quit && app.quit_by_ctrl_c);
        // The harness got Ctrl-C twice and nothing was recorded for it:
        // it ends itself (`completed` and 0 while idle, `stopped by you`
        // and 130 when a turn was cut) and its finish row says which.
        assert!(app.quit_keys_sent_to(native));
        assert_eq!(
            app.sent
                .iter()
                .filter(|b| b.as_slice() == CTRL_C_BYTES)
                .count(),
            2
        );
        let n = app.tasks.iter().find(|t| t.id == native).unwrap();
        assert!(!n.stopped_by_user);
        assert_eq!(finished(&app, native), None);
        assert_eq!(crate::exit_code_for(&app, Some(native)), crate::CTRL_C_EXIT);
        // The other engine is stopped with signals and recorded at once.
        let o = app.tasks.iter().find(|t| t.id == other).unwrap();
        assert!(o.stopped_by_user && !app.quit_keys_sent_to(other));
        assert_eq!(
            finished(&app, other),
            Some(govrun_core::FinishReason::StoppedByYou)
        );
        // The wait ran out: the harness is stopped like the others.
        assert!(app.escalate_quit());
        let n = app.tasks.iter().find(|t| t.id == native).unwrap();
        assert!(n.stopped_by_user);
        assert_eq!(
            finished(&app, native),
            Some(govrun_core::FinishReason::StoppedByYou)
        );
        assert!(!app.escalate_quit(), "once");
        assert_eq!(crate::exit_code_for(&app, Some(native)), crate::CTRL_C_EXIT);
        assert_eq!(QUIT_KEYS_WAIT, Duration::from_secs(3));
        app.stop_all();
    }

    #[cfg(unix)]
    #[test]
    fn after_its_keys_the_view_takes_the_harnesss_own_exit_code() {
        // The harness ends on the keys (here: a shell that exits 0 on the
        // interrupt, as an idle harness does): its code is the view's.
        let mut app = App::new(crate::test_support::context(), (20, 60));
        app.ctx.opened = Opened::Harness;
        let native = spawn_live(
            &mut app,
            govrun_core::EngineId::Native,
            "trap 'exit 0' INT; echo listening; sleep 30 & wait",
        );
        // The keys go once the shell listens for them.
        let until = Instant::now() + Duration::from_secs(20);
        let listens = |app: &App| {
            app.tasks.iter().any(|t| {
                t.id == native
                    && t.screen
                        .as_ref()
                        .is_some_and(|s| lock(s).screen().contents().contains("listening"))
            })
        };
        while !listens(&app) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        app.tiles = vec![Some(native)];
        app.selected = Some(native);
        app.home_task = Some(native);
        app.on_event(ctrl_c());
        app.on_event(ctrl_c());
        let until = Instant::now() + Duration::from_secs(10);
        while app.exit_code_of(native).is_none() && Instant::now() < until {
            app.refresh_owned();
            std::thread::sleep(Duration::from_millis(20));
        }
        let code = app
            .exit_code_of(native)
            .expect("the shell ended on the keys");
        assert_eq!(crate::exit_code_for(&app, Some(native)), code);
        assert_eq!(code, 0);
    }

    #[test]
    fn the_effort_flag_reads_both_forms_the_last_one_and_empty_as_unset() {
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            effort_arg(&args(&["--effort=high"])).as_deref(),
            Some("high")
        );
        assert_eq!(
            effort_arg(&args(&["--effort", "low"])).as_deref(),
            Some("low")
        );
        assert_eq!(
            effort_arg(&args(&["--effort=low", "--resume=x", "--effort", "max"])).as_deref(),
            Some("max")
        );
        assert_eq!(effort_arg(&args(&["--effort="])), None);
        assert_eq!(effort_arg(&args(&["--effort"])), None);
        assert_eq!(effort_arg(&args(&["--resume=x"])), None);
        assert_eq!(effort_arg(&args(&["--effort", "--model", "x"])), None);
        assert_eq!(
            effort_arg(&args(&["--effort", "--model", "x", "--effort=low"])).as_deref(),
            Some("low")
        );
    }

    #[test]
    fn a_failure_key_wrapped_at_the_pane_width_is_redacted_whole() {
        let key = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGH";
        // A 30-column pane: the key wraps across rows.
        let mut parser = vt100::Parser::new(10, 30, 0);
        parser.process(format!("govrun harness: auth failed for {key}\r\n").as_bytes());
        let contents = parser.screen().contents();
        let why = failure_on_screen(&contents).expect("the error");
        assert!(why.starts_with("auth failed for "), "{why}");
        for part in ["abcdefghij", "0123456789", "ABCDEFGH"] {
            assert!(!why.contains(part), "{why}");
        }
        assert!(why.contains("[redacted:"), "{why}");
    }

    #[test]
    fn the_exit_lines_come_from_the_shared_formatter() {
        let mut t = live(0);
        t.name = "repo".into();
        t.enforced = Some(true);
        t.spend_usd = 0.00116;
        t.stopped_by_user = true;
        let id = t.id.to_string();
        assert_eq!(
            closing_line(&t),
            govrun_core::exit_line(
                "repo",
                &id,
                "stopped by you",
                "0 checked · 0 blocked",
                Some(1_160)
            )
        );
        assert_eq!(
            closing_line(&t),
            format!(
                "agent repo ({}) · stopped by you · 0 checked · 0 blocked · $0.0012",
                &id[..8]
            )
        );
        assert_eq!(agent_lines(&t)[1], govrun_core::audit_line("/tmp/x.jsonl"));
        // An unnamed agent reads `-`; a bad spend reads `$0.00`.
        t.name.clear();
        t.spend_usd = f64::NAN;
        assert_eq!(
            closing_line(&t),
            format!(
                "agent - ({}) · stopped by you · 0 checked · 0 blocked · $0.00",
                &id[..8]
            )
        );
        assert_eq!(spend_micro_usd(-1.0), 0);
        assert_eq!(spend_micro_usd(0.05), 50_000);
    }

    #[test]
    fn the_new_agent_form_starts_on_the_harness_and_detects_the_repo_engine() {
        use govrun_core::EngineId;
        // Detection is a pure function of the workspace path.
        for (marker, is_dir, want) in [
            (".claude", true, Some(EngineId::ClaudeCode)),
            ("CLAUDE.md", false, Some(EngineId::ClaudeCode)),
            (".codex", true, Some(EngineId::Codex)),
            ("AGENTS.md", false, Some(EngineId::Codex)),
            ("README.md", false, None),
        ] {
            let d = tempfile::tempdir().unwrap();
            let path = d.path().join(marker);
            if is_dir {
                std::fs::create_dir(&path).unwrap();
            } else {
                std::fs::write(&path, "x").unwrap();
            }
            assert_eq!(model::repo_engine(d.path()), want, "{marker}");
            // The form starts on the harness every time; the
            // repository's engine is a hint (`found .claude`), not the pick.
            let mut app = App::new(crate::test_support::context_in(d.path()), (20, 60));
            app.ctx.detected = vec![detected(EngineId::Codex), detected(EngineId::ClaudeCode)];
            app.on_event(key(KeyCode::Char('n')));
            assert!(
                matches!(app.form.as_ref().unwrap().choice(), Choice::Native),
                "{marker}"
            );
            assert_eq!(
                model::repo_marker(d.path()).map(|(_, m)| m),
                want.map(|_| marker),
                "{marker}"
            );
            // Not installed: the native harness stays the default.
            let mut app = App::new(crate::test_support::context_in(d.path()), (20, 60));
            app.on_event(key(KeyCode::Char('n')));
            assert!(
                matches!(app.form.as_ref().unwrap().choice(), Choice::Native),
                "{marker}"
            );
        }
        // Both: Claude Code first. A folder named like a file is no marker.
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join(".claude")).unwrap();
        std::fs::write(d.path().join("AGENTS.md"), "x").unwrap();
        assert_eq!(model::repo_engine(d.path()), Some(EngineId::ClaudeCode));
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("AGENTS.md")).unwrap();
        assert_eq!(model::repo_engine(d.path()), None);
    }

    #[test]
    fn strip_model_args_keeps_another_flags_value() {
        let mut argv: Vec<String> = [
            "g",
            "--name",
            "--model",
            "--model=claude",
            "-m",
            "x",
            "--task",
            "-m",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        strip_model_args(&mut argv);
        assert_eq!(argv, ["g", "--name", "--model", "--task", "-m"]);
    }

    #[test]
    fn a_tile_never_starts_when_the_audit_folder_cannot_be_written() {
        let ctx = crate::test_support::context();
        let dir = ctx.audit.dir().to_path_buf();
        let mut app = App::new(ctx, (20, 60));
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::write(&dir, "not a directory\n").unwrap();
        let err = app.launch(crate::harness_spec()).unwrap_err();
        assert_eq!(
            err,
            format!(
                "the audit folder {} cannot be written: not a folder",
                dir.display()
            )
        );
        assert!(app.last_launch.is_none());
        let _ = std::fs::remove_file(&dir);
    }

    // ---- many terminals ------------------------------------------------

    #[cfg(unix)]
    fn short_tmp() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("gr")
            .tempdir_in("/tmp")
            .unwrap()
    }

    /// An app whose sessions listen in a temp folder; `listen` ids get a
    /// socket there (kept alive by the returned listeners).
    #[cfg(unix)]
    fn app_with_sockets(
        listen: &[Uuid],
    ) -> (
        App,
        tempfile::TempDir,
        Vec<govrun_engines::screens::Listener>,
    ) {
        let tmp = short_tmp();
        let dir = tmp.path().join("run");
        let ls = listen
            .iter()
            .map(|id| govrun_engines::screens::Listener::bind(&dir, *id).unwrap())
            .collect();
        let mut app = App::new(crate::test_support::context(), (20, 60));
        app.socket_dir = Some(dir);
        (app, tmp, ls)
    }

    fn elsewhere(name: &str) -> ViewTask {
        let mut t = ViewTask::from_audit(Uuid::new_v4(), PathBuf::from("/tmp/x.jsonl"));
        t.state = TaskState::Elsewhere;
        t.engine = govrun_core::EngineId::Native;
        t.name = name.into();
        t
    }

    fn select(app: &mut App, t: ViewTask) -> Uuid {
        let id = t.id;
        app.tasks.push(t);
        app.tiles = vec![Some(id)];
        app.focus = 0;
        app.selected = Some(id);
        id
    }

    #[cfg(unix)]
    #[test]
    fn a_users_own_model_survives_the_setup_strip() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        let mut spec = crate::harness_spec();
        spec.args = vec!["--model".into(), "x".into()];
        app.launch(spec).unwrap();
        let argv = &app.last_launch.as_ref().unwrap().argv;
        let at = argv.iter().position(|a| a == "--model").expect("kept");
        assert_eq!(argv[at + 1], "x");
        assert!(!argv.iter().any(|a| a.starts_with("--model=")), "{argv:?}");
        app.stop_all();
    }

    #[cfg(unix)]
    #[test]
    fn t_opens_a_running_harness_in_a_new_terminal_as_govrun_attach() {
        let t = elsewhere("docs pass");
        let id = t.id;
        let (mut app, _tmp, _ls) = app_with_sockets(&[id]);
        select(&mut app, t);
        app.on_event(key(KeyCode::Char('t')));
        let short = short_id(id);
        assert_eq!(
            app.windows.requested(),
            vec![vec![
                "/usr/bin/false".to_string(),
                "attach".into(),
                short.clone()
            ]]
        );
        let m = app.message.clone().unwrap();
        assert!(
            m.starts_with("docs pass attached in a new ")
                || m.ends_with(&format!("run: govrun attach {short}")),
            "{m}"
        );
        // Never the full id in argv: the short one only.
        assert!(
            !app.windows.requested()[0]
                .iter()
                .any(|a| a == &id.to_string())
        );
    }

    #[test]
    fn t_names_the_command_to_paste_when_no_terminal_opens() {
        let mut t = live(0);
        t.engine = govrun_core::EngineId::Native;
        t.name = "repo".into();
        t.state = TaskState::Finished {
            exit_code: Some(0),
            at: chrono::Utc::now(),
        };
        let mut app = App::new(crate::test_support::context(), (20, 60));
        app.windows = govrun_engines::window::Spawner::dry_run_unavailable();
        let id = select(&mut app, t);
        app.on_event(key(KeyCode::Char('t')));
        let short = short_id(id);
        assert_eq!(
            app.message.as_deref(),
            Some(
                format!(
                    "no terminal window could be opened · run: govrun --plain --resume {short}"
                )
                .as_str()
            )
        );
    }

    #[test]
    fn t_on_an_agent_without_a_socket_says_why_and_opens_nothing() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        let mut t = live(0);
        t.engine = govrun_core::EngineId::ClaudeCode;
        select(&mut app, t);
        app.on_event(key(KeyCode::Char('t')));
        assert!(app.windows.requested().is_empty());
        assert_eq!(
            app.message.as_deref(),
            Some("only govrun sessions open in another terminal")
        );
        app.on_event(key(KeyCode::Char('a')));
        assert_eq!(
            app.message.as_deref(),
            Some("only a govrun session running in another window can be pulled in")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_pulls_a_harness_in_as_a_tile_running_govrun_attach() {
        let t = elsewhere("fix login");
        let id = t.id;
        let (mut app, _tmp, _ls) = app_with_sockets(&[id]);
        select(&mut app, t);
        app.on_event(key(KeyCode::Char('a')));
        let l = app.last_launch.clone().expect("a launch");
        assert_eq!(l.argv, ["/usr/bin/false", "attach", short_id(id).as_str()]);
        assert!(l.env.iter().all(|(k, _)| !k.contains("KEY")));
        // Nothing of the harness's task is this view's to record.
        assert!(!crate::owned::pending_ids().contains(&id));
    }

    #[cfg(unix)]
    #[test]
    fn r_attaches_when_the_session_is_open_and_resumes_when_it_is_not() {
        let id = Uuid::new_v4();
        let (mut app, tmp, _ls) = app_with_sockets(&[id]);
        let mut t = ViewTask::from_audit(id, PathBuf::from("/tmp/x.jsonl"));
        t.engine = govrun_core::EngineId::Native;
        t.name = "fix login".into();
        t.cwd = tmp.path().to_path_buf();
        t.state = TaskState::Finished {
            exit_code: Some(0),
            at: chrono::Utc::now(),
        };
        select(&mut app, t);
        // A harness window holds the session's log lock.
        let sessions = tmp.path().join(".govrun").join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        let lock = govrun_audit::try_lock_file(&sessions.join(format!("{id}.jsonl.lock")))
            .unwrap()
            .expect("the lock is free");
        assert!(app.session_is_open(&app.tasks[0]));
        app.on_event(key(KeyCode::Char('r')));
        let l = app.last_launch.clone().expect("a launch");
        assert_eq!(l.argv, ["/usr/bin/false", "attach", short_id(id).as_str()]);
        assert!(app.message.as_deref().unwrap().contains("attached"));
        // Not held: resumed, as before.
        drop(lock);
        app.last_launch = None;
        assert!(!app.session_is_open(&app.tasks[0]));
        app.on_event(key(KeyCode::Char('r')));
        let l = app.last_launch.clone().expect("a launch");
        assert!(l.argv.iter().any(|a| a == "--resume"), "{:?}", l.argv);
        app.stop_all();
    }

    #[test]
    fn the_attach_tile_gets_no_keys_from_the_environment() {
        let vars = [
            ("PATH", "/bin"),
            ("ANTHROPIC_API_KEY", "sk-secret"),
            ("OPENAI_API_KEY", "sk-other"),
            ("LC_ALL", "C"),
            ("XDG_RUNTIME_DIR", "/run/user/1"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()));
        let env = attach_env(vars.into_iter());
        let keys: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["PATH", "LC_ALL", "XDG_RUNTIME_DIR"]);
        // The launcher-only switches never reach an attach tile.
        let switched = govrun_core::switches::LAUNCHER_ONLY_ENV
            .iter()
            .map(|k| (k.to_string(), "1".to_string()));
        assert!(attach_env(switched).is_empty());
        for k in [
            crate::HOSTED_ENV,
            crate::HOSTED_HINT_ENV,
            crate::AUTO_APPROVE_ENV,
        ] {
            assert!(govrun_core::switches::LAUNCHER_ONLY_ENV.contains(&k), "{k}");
        }
    }

    #[test]
    fn drops_open_a_terminal_pull_in_or_cancel() {
        assert_eq!(
            drop_action(Some(Target::NewTerminal)),
            DropAction::NewTerminal
        );
        assert_eq!(drop_action(Some(Target::Pane(1))), DropAction::PullIn);
        assert_eq!(drop_action(Some(Target::Tab(0))), DropAction::PullIn);
        assert_eq!(drop_action(Some(Target::Rail)), DropAction::Cancel);
        assert_eq!(drop_action(None), DropAction::Cancel);
    }

    #[cfg_attr(windows, allow(dead_code))]
    fn mouse(kind: MouseEventKind, x: u16, y: u16) -> TermEvent {
        TermEvent::Mouse(MouseEvent {
            kind,
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        })
    }

    fn rows_of(app: &mut App, w: u16, h: u16) -> Vec<String> {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| crate::render::draw(f, app)).unwrap();
        let buf = term.backend().buffer().clone();
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol().to_string()).collect())
            .collect()
    }

    #[cfg(unix)]
    #[test]
    fn dragging_a_card_onto_new_terminal_opens_it_and_elsewhere_cancels() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let t = elsewhere("docs pass");
        let id = t.id;
        let (mut app, _tmp, _ls) = app_with_sockets(&[id]);
        app.tasks.push(t);
        app.tiles = vec![None];
        app.set_terminal_size(140, 40);
        let rows = rows_of(&mut app, 140, 40);
        let target = app.hits.rect_of(Target::NewTerminal).expect("drop target");
        assert!(rows[target.y as usize].contains(crate::render::DROP_TARGET));
        let card = (0..40)
            .find(|&y| app.hit(2, y) == Some(Target::RailCard(id)))
            .expect("a card");
        // Press, drag over the target, release: a new window.
        app.on_event(mouse(MouseEventKind::Down(MouseButton::Left), 2, card));
        assert_eq!(app.drag, Some(Drag::Pressed(id)));
        app.on_event(mouse(MouseEventKind::Drag(MouseButton::Left), 2, target.y));
        assert_eq!(
            app.drag,
            Some(Drag::Dragging {
                id,
                over: Some(Target::NewTerminal)
            })
        );
        app.on_event(mouse(MouseEventKind::Up(MouseButton::Left), 2, target.y));
        assert_eq!(app.drag, None);
        assert_eq!(app.windows.requested().len(), 1);
        // Dropped on the rail itself: nothing happens.
        app.on_event(mouse(MouseEventKind::Down(MouseButton::Left), 2, card));
        app.on_event(mouse(MouseEventKind::Drag(MouseButton::Left), 2, card));
        app.on_event(mouse(MouseEventKind::Up(MouseButton::Left), 2, card));
        assert_eq!(app.drag, None);
        assert_eq!(app.windows.requested().len(), 1);
        // A resize mid-drag cancels it.
        app.on_event(mouse(MouseEventKind::Down(MouseButton::Left), 2, card));
        app.on_event(mouse(MouseEventKind::Drag(MouseButton::Left), 2, target.y));
        app.on_event(TermEvent::Resize(140, 40));
        assert_eq!(app.drag, None);
        app.on_event(mouse(MouseEventKind::Up(MouseButton::Left), 2, target.y));
        assert_eq!(app.windows.requested().len(), 1);
        // A click alone never opens anything.
        app.on_event(mouse(MouseEventKind::Down(MouseButton::Left), 2, card));
        app.on_event(mouse(MouseEventKind::Up(MouseButton::Left), 2, card));
        assert_eq!(app.windows.requested().len(), 1);
    }

    #[cfg(unix)]
    fn shared_harness(app: &mut App) -> Uuid {
        let id = spawn_live(app, govrun_core::EngineId::Native, "sleep 5");
        if let Some(t) = app.tasks.iter_mut().find(|t| t.id == id) {
            t.screens = 2;
        }
        id
    }

    #[cfg(unix)]
    #[test]
    fn a_quit_asks_before_stopping_a_harness_other_screens_show() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        let id = shared_harness(&mut app);
        app.on_event(key(KeyCode::Char('q')));
        app.on_event(key(KeyCode::Char('q')));
        assert_eq!(app.keep_ask, Some(vec![id]));
        assert!(!app.quit);
        let rows = rows_of(&mut app, 120, 30);
        assert!(
            rows.iter()
                .any(|r| r.contains("1 agent has other screens open · keep them running? (y/n)")),
            "{rows:#?}"
        );
        // y: kept, the rest stopped, and nothing sent to it.
        app.on_event(key(KeyCode::Char('y')));
        assert!(app.quit && app.keep_ask.is_none());
        assert!(app.tasks.iter().any(|t| t.id == id && t.kept));
        assert!(app.sent.is_empty());
        assert!(!app.stopped_by_quit(id));
        let lines = app.closing_lines();
        assert!(
            lines[0].ends_with(&format!("govrun attach {}", short_id(id))),
            "{lines:?}"
        );
        app.stop_all();
    }

    #[cfg(unix)]
    #[test]
    fn no_stops_it_and_esc_goes_back() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        shared_harness(&mut app);
        app.on_event(key(KeyCode::Char('q')));
        app.on_event(key(KeyCode::Char('q')));
        app.on_event(key(KeyCode::Esc));
        assert!(app.keep_ask.is_none() && !app.quit);
        app.on_event(key(KeyCode::Char('q')));
        app.on_event(key(KeyCode::Char('q')));
        app.on_event(key(KeyCode::Char('n')));
        assert!(app.quit);
        assert_eq!(app.sent, vec![CTRL_C_BYTES.to_vec(), CTRL_C_BYTES.to_vec()]);
        app.stop_all();
    }

    #[test]
    fn strip_model_args_drops_both_forms_before_the_prompt() {
        let mut argv: Vec<String> = [
            "g",
            "harness",
            "--model=x",
            "--model",
            "y",
            "--task",
            "t",
            "--",
            "--model=z",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        strip_model_args(&mut argv);
        assert_eq!(argv, ["g", "harness", "--task", "t", "--", "--model=z"]);
    }

    #[test]
    fn ctrl_t_in_the_form_starts_govrun_in_a_new_terminal_window() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        app.open_form();
        app.on_event(TermEvent::Key(KeyEvent::new(
            KeyCode::Char('t'),
            KeyModifiers::CONTROL,
        )));
        assert!(app.form.as_ref().is_some_and(|f| f.window));
        let rows = rows_of(&mut app, 120, 40);
        assert!(
            rows.iter().any(|r| r.contains(crate::render::FORM_WINDOW)),
            "{rows:#?}"
        );
        app.on_event(key(KeyCode::Enter));
        assert!(app.form.is_none());
        let asked = app.windows.requested();
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0][..2], [crate::test_support::FALSE_BIN, "--plain"]);
        assert!(asked[0].iter().any(|a| a.starts_with("--name=")));
        // Nothing launched here.
        assert!(app.tasks.is_empty());
    }

    #[test]
    fn the_governance_column_says_how_many_screens_show_the_agent() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        let mut t = elsewhere("docs pass");
        t.screens = 2;
        select(&mut app, t);
        let rows = rows_of(&mut app, 160, 40);
        assert!(rows.iter().any(|r| r.contains("screens: 2")), "{rows:#?}");
    }
    /// An app at `w` x `h` with one agent in its only tile, the column on,
    /// drawn once (the hit map is the frame's).
    fn resizable(w: u16, h: u16, widths: layout_mod::Widths) -> App {
        let mut ctx = crate::test_support::context();
        ctx.rail_width = widths.rail;
        ctx.governance_width = widths.column;
        let mut app = App::new(ctx, (20, 60));
        let t = crate::test_support::governed_task(false);
        let id = t.id;
        app.tasks.push(t);
        app.tiles = vec![Some(id)];
        app.selected = Some(id);
        app.set_terminal_size(w, h);
        rows_of(&mut app, w, h);
        app
    }

    fn rail_drawn(app: &App) -> u16 {
        app.current_layout().unwrap().rail.width
    }

    fn column_drawn_w(app: &App) -> u16 {
        app.current_layout().unwrap().column.unwrap().width
    }

    #[test]
    fn the_column_frame_lines_up_with_the_tile_frames() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        for (w, h) in [(120u16, 40u16), (180, 45)] {
            let mut app = resizable(w, h, layout_mod::Widths::default());
            let rows = rows_of(&mut app, w, h);
            let l = app.current_layout().unwrap();
            let col = l.column.expect("column");
            let stage = l.stages[0];
            let at = |x: u16, y: u16| rows[y as usize].chars().nth(x as usize).unwrap();
            assert_eq!(at(col.x, col.y), '╭', "{rows:#?}");
            assert_eq!(at(stage.x, stage.y), '╭', "{rows:#?}");
            assert_eq!(col.y, stage.y, "{w}x{h}");
            assert_eq!(col.bottom(), l.rail.bottom(), "{w}x{h}");
            assert_eq!(at(col.x, col.bottom() - 1), '╰', "{rows:#?}");
            assert_eq!(at(stage.x, stage.bottom() - 1), '╰', "{rows:#?}");
        }
    }

    #[test]
    fn the_two_rules_are_targets_at_their_edges_and_nothing_else_moved() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut app = resizable(180, 45, layout_mod::Widths::default());
        let l = app.current_layout().unwrap();
        let col = l.column.expect("column");
        let rail = app.hits.rect_of(Target::RailRule).expect("rail rule");
        assert_eq!((rail.x, rail.width), (l.rail.right() - 1, 2));
        assert_eq!((rail.y, rail.height), (l.rail.y, l.rail.height));
        let column = app.hits.rect_of(Target::ColumnRule).expect("column rule");
        assert_eq!((column.x, column.width), (col.x - 1, 2));
        assert_eq!(app.hit(l.rail.right(), 10), Some(Target::RailRule));
        assert_eq!(app.hit(col.x - 1, 10), Some(Target::ColumnRule));
        // Either side of the rules: what was there before.
        assert_eq!(app.hit(l.rail.right() - 2, 30), Some(Target::Rail));
        assert_eq!(app.hit(col.x + 1, 10), Some(Target::Column));
        assert_eq!(app.hit(l.rail.right() + 2, 10), Some(Target::Pane(0)));
        // The defaults are drawn as before.
        assert_eq!((l.rail.width, col.width), (40, 36));
        // Under the pointer the gutter shows the rule glyph.
        app.on_event(mouse(MouseEventKind::Moved, l.rail.right(), 10));
        let rows = rows_of(&mut app, 180, 45);
        let at = |y: usize, x: u16| rows[y].chars().nth(usize::from(x)).unwrap();
        assert_eq!(at(10, l.rail.right()), '│');
        app.on_event(mouse(MouseEventKind::Moved, 90, 10));
        let rows = rows_of(&mut app, 180, 45);
        assert_eq!(rows[10].chars().nth(usize::from(l.rail.right())), Some(' '));
    }

    #[test]
    fn dragging_the_rail_rule_resizes_it_once_and_a_double_click_resets() {
        let mut app = resizable(180, 45, layout_mod::Widths::default());
        let x = app.current_layout().unwrap().rail.right();
        app.on_event(mouse(MouseEventKind::Down(MouseButton::Left), x, 10));
        assert!(matches!(
            app.drag,
            Some(Drag::Rule {
                which: Rule::Rail,
                ..
            })
        ));
        app.on_event(mouse(MouseEventKind::Drag(MouseButton::Left), x - 6, 10));
        app.on_event(mouse(MouseEventKind::Drag(MouseButton::Left), x - 10, 11));
        assert_eq!(rail_drawn(&app), 30);
        assert_eq!(app.take_width_change(), None, "never on every drag event");
        app.on_event(mouse(MouseEventKind::Up(MouseButton::Left), x - 10, 11));
        assert_eq!(app.drag, None);
        assert_eq!(app.take_width_change(), Some((Some(30), None)));
        assert_eq!(app.take_width_change(), None, "one change per release");
        assert_eq!(app.rail_at(180), layout_mod::Rail::Full);
        // Past its range the rail stops at the widest it may be.
        rows_of(&mut app, 180, 45);
        let x = app.current_layout().unwrap().rail.right();
        app.rule_pressed = None;
        app.on_event(mouse(MouseEventKind::Down(MouseButton::Left), x, 10));
        app.on_event(mouse(MouseEventKind::Drag(MouseButton::Left), x + 80, 10));
        app.on_event(mouse(MouseEventKind::Up(MouseButton::Left), x + 80, 10));
        assert_eq!(rail_drawn(&app), layout_mod::RAIL_PREF_MAX);
        assert_eq!(app.take_width_change(), Some((Some(60), None)));
        // A double-click: the default again, saved as no key.
        rows_of(&mut app, 180, 45);
        let x = app.current_layout().unwrap().rail.right();
        app.on_event(mouse(MouseEventKind::Down(MouseButton::Left), x, 10));
        app.on_event(mouse(MouseEventKind::Up(MouseButton::Left), x, 10));
        app.on_event(mouse(MouseEventKind::Down(MouseButton::Left), x, 10));
        app.on_event(mouse(MouseEventKind::Up(MouseButton::Left), x, 10));
        assert_eq!(rail_drawn(&app), 40);
        assert_eq!(app.take_width_change(), Some((None, None)));
    }

    #[test]
    fn dragging_the_column_rule_resizes_the_column_and_a_double_click_resets() {
        let mut app = resizable(180, 45, layout_mod::Widths::default());
        let x = app.current_layout().unwrap().column.unwrap().x - 1;
        app.on_event(mouse(MouseEventKind::Down(MouseButton::Left), x, 10));
        app.on_event(mouse(MouseEventKind::Drag(MouseButton::Left), x - 12, 10));
        app.on_event(mouse(MouseEventKind::Up(MouseButton::Left), x - 12, 10));
        assert_eq!(column_drawn_w(&app), 48);
        assert_eq!(app.take_width_change(), Some((None, Some(48))));
        rows_of(&mut app, 180, 45);
        let x = app.current_layout().unwrap().column.unwrap().x - 1;
        app.on_event(mouse(MouseEventKind::Down(MouseButton::Left), x, 10));
        app.on_event(mouse(MouseEventKind::Down(MouseButton::Left), x, 10));
        assert_eq!(column_drawn_w(&app), 36);
        assert_eq!(app.take_width_change(), Some((None, None)));
    }

    #[test]
    fn brackets_resize_the_rail_or_the_column_and_a_tile_gets_them_when_typing() {
        let mut app = resizable(180, 45, layout_mod::Widths::default());
        // GovRun mode: the rail.
        app.on_event(key(KeyCode::Char('[')));
        assert_eq!(rail_drawn(&app), 38);
        assert_eq!(app.take_width_change(), Some((Some(38), None)));
        app.on_event(key(KeyCode::Char(']')));
        app.on_event(key(KeyCode::Char(']')));
        assert_eq!(rail_drawn(&app), 42);
        assert_eq!(app.take_width_change(), Some((Some(42), None)));
        // The column has the keys: the column.
        let id = app.selected.unwrap();
        app.column_row = Some((id, 0));
        app.on_event(key(KeyCode::Char(']')));
        assert_eq!(column_drawn_w(&app), 38);
        assert_eq!(rail_drawn(&app), 42);
        assert_eq!(app.take_width_change(), Some((Some(42), Some(38))));
        app.on_event(key(KeyCode::Char('[')));
        assert_eq!(column_drawn_w(&app), 36);
        assert_eq!(app.take_width_change(), Some((Some(42), None)));
        // A tile with the keys: the tile gets `[`, nothing resizes.
        app.column_row = None;
        app.typing = true;
        app.sent.clear();
        app.on_event(key(KeyCode::Char('[')));
        assert_eq!(rail_drawn(&app), 42);
        assert_eq!(app.take_width_change(), None);
        assert!(
            app.sent.iter().any(|b| b == b"["),
            "the tile got the key: {:?}",
            app.sent
        );
    }

    #[test]
    fn widths_from_the_config_are_drawn_and_clamped() {
        let w = layout_mod::Widths {
            rail: Some(24),
            column: Some(48),
            native: false,
        };
        let app = resizable(180, 45, w);
        assert_eq!((rail_drawn(&app), column_drawn_w(&app)), (24, 48));
        let w = layout_mod::Widths {
            rail: Some(200),
            column: Some(1),
            native: false,
        };
        let app = resizable(180, 45, w);
        assert_eq!((rail_drawn(&app), column_drawn_w(&app)), (60, 24));
    }
    #[cfg(unix)]
    #[test]
    fn launcher_off_lets_go_only_with_no_other_session_here() {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut ctx = crate::test_support::context();
        ctx.release = Some(rx);
        let mut app = App::new(ctx, (20, 60));
        let ask = |tx: &std::sync::mpsc::Sender<std::sync::mpsc::Sender<bool>>| {
            let (answer, answered) = std::sync::mpsc::channel();
            tx.send(answer).unwrap();
            answered
        };
        // Nothing asked: nothing answered.
        assert!(!app.poll_release());
        // Not grown from a harness (no adopted home tile): no.
        let answered = ask(&tx);
        assert!(app.poll_release());
        assert_eq!(answered.try_recv(), Ok(false));
        // The adopted session plus another agent running here: no, and
        // the launcher stays.
        let mut home = live(0);
        home.adopted = true;
        let home_id = home.id;
        app.tasks.push(home);
        app.home_task = Some(home_id);
        let other = spawn_live(&mut app, govrun_core::EngineId::Native, "sleep 30");
        let answered = ask(&tx);
        app.poll_release();
        assert_eq!(answered.try_recv(), Ok(false));
        assert!(!app.quit);
        // A session pulled in from another window (attached here): no.
        if let Some(t) = app.tasks.iter_mut().find(|t| t.id == other) {
            t.attach = t.owned.take();
        }
        assert!(!app.release_ok());
        let answered = ask(&tx);
        app.poll_release();
        assert_eq!(answered.try_recv(), Ok(false));
        assert!(!app.quit);
        if let Some(t) = app.tasks.iter_mut().find(|t| t.id == other) {
            t.owned = t.attach.take();
        }
        // That agent gone: yes, and the launcher quits as `q` does.
        if let Some(t) = app.tasks.iter_mut().find(|t| t.id == other) {
            if let Some(o) = &mut t.owned {
                o.stop();
            }
            t.owned = None;
        }
        assert!(app.release_ok());
        let answered = ask(&tx);
        app.poll_release();
        assert_eq!(answered.try_recv(), Ok(true));
        assert!(app.quit);
        // Once quitting, a second ask is a no.
        let answered = ask(&tx);
        app.poll_release();
        assert_eq!(answered.try_recv(), Ok(false));
    }

    /// `/clear` in the grown launcher's tile: the harness ends its task as
    /// `cleared` and begins one that continues it, from the same process.
    /// The tile follows: same place, same screen, the new id everywhere
    /// the old one was; the old task goes to DONE as its own record.
    #[cfg(unix)]
    #[test]
    fn a_tile_follows_its_session_through_a_clear() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        let old = spawn_live(&mut app, govrun_core::EngineId::Native, "sleep 30");
        let audit = app.ctx.audit.clone();
        if let Some(t) = app.tasks.iter_mut().find(|t| t.id == old) {
            t.adopted = true;
            t.name = "fix login".into();
            t.audit_path = audit.task_file(old);
        }
        app.home_task = Some(old);
        app.tiles = vec![Some(old)];
        app.selected = Some(old);
        let ev = |task: Uuid, kind: EventKind| govrun_core::Event {
            prev: None,
            id: Uuid::new_v4(),
            task_id: task,
            at: chrono::Utc::now(),
            kind,
        };
        let started = |pid: u32, continues: Option<Uuid>| EventKind::TaskStarted {
            engine: govrun_core::EngineId::Native,
            model: "m".into(),
            cwd: "/w".into(),
            pid: Some(pid),
            enforced: Some(false),
            rules: None,
            name: Some("fix login".into()),
            session: None,
            continues,
        };
        audit.append(&ev(old, started(4242, None))).unwrap();
        app.poll_audits();
        audit
            .append(&ev(
                old,
                EventKind::TaskFinished {
                    exit_code: Some(0),
                    reason: Some(govrun_core::FinishReason::Cleared),
                    cost_usd: 0.0,
                    files_changed: 0,
                    flags: 0,
                    error: None,
                },
            ))
            .unwrap();
        // Before the new task is recorded the tile waits on the old one.
        app.poll_audits();
        assert_eq!(app.tiles, vec![Some(old)]);
        // Another process's task continuing it is not this tile's.
        let other = Uuid::new_v4();
        audit.append(&ev(other, started(999, Some(old)))).unwrap();
        let new = Uuid::new_v4();
        audit.append(&ev(new, started(4242, Some(old)))).unwrap();
        // Found meanwhile as a task running elsewhere: one record still.
        app.discover();
        app.poll_audits();
        assert_eq!(app.tiles, vec![Some(new)]);
        assert_eq!((app.home_task, app.selected), (Some(new), Some(new)));
        let t = app.tasks.iter().find(|t| t.id == new).unwrap();
        assert!(t.adopted && t.owned.is_some() && t.is_live());
        assert!(!t.finish_recorded, "the new task runs");
        assert_eq!(t.name, "fix login");
        assert_eq!(t.audit_path, audit.task_file(new));
        assert_eq!(app.tasks.iter().filter(|t| t.id == new).count(), 1);
        // `/launcher off` still finds its home tile.
        assert!(app.release_ok());
        // The old task is history now, found as its own finished record.
        app.discover();
        let done = app.tasks.iter().find(|t| t.id == old).unwrap();
        assert!(done.owned.is_none());
        assert_eq!(done.finish_reason, Some(govrun_core::FinishReason::Cleared));
        if let Some(t) = app.tasks.iter_mut().find(|t| t.id == new)
            && let Some(o) = &mut t.owned
        {
            o.stop();
        }
    }

    #[test]
    fn quick_bracket_presses_are_saved_once_after_the_last() {
        let mut app = resizable(180, 45, layout_mod::Widths::default());
        let mut writes = 0;
        for _ in 0..5 {
            app.on_event(key(KeyCode::Char('[')));
            if app.take_width_change_at(Instant::now()).is_some() {
                writes += 1;
            }
        }
        assert_eq!(writes, 0, "nothing saved while the presses come");
        let later = Instant::now() + WIDTHS_SAVE_AFTER;
        assert_eq!(app.take_width_change_at(later), Some((Some(30), None)));
        assert_eq!(app.take_width_change_at(later + WIDTHS_SAVE_AFTER), None);
        // A pending change is still taken whole when the view closes.
        app.on_event(key(KeyCode::Char(']')));
        assert_eq!(app.take_width_change_at(Instant::now()), None);
        assert_eq!(app.take_width_change(), Some((Some(32), None)));
    }
}
