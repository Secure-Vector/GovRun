//! The native harness's pane: header, transcript, approval strip, context
//! line, status line and input box, drawn with ratatui at the full size of
//! its terminal (a launcher tile's PTY, or the whole screen standalone).

use std::cell::RefCell;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use govrun_agent::{AskView, NoteKind, StatusLine};
use govrun_mascot::WardenState;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::observer::{PaneEvent, Totals};
use crate::slash;

/// The smallest pane drawn; below it the pane asks to be widened. A
/// launcher tile at 120x40 is about 50 columns wide, so the pane draws a
/// compact layout from here up to [`FULL_COLS`].
/// The hint over the input when the same kind of ask was allowed before.
pub const REPEAT_ASK_HINT: &str =
    "asked before this session · s allows it for the session, p adds a rule";
pub const MIN_COLS: u16 = 40;
pub const MIN_ROWS: u16 = 12;
/// From this width the context line shows every part.
pub const FULL_COLS: u16 = 90;
/// Lines of an expanded tool result shown before the spill hint.
pub const EXPANDED_MAX_LINES: usize = 40;

/// What `y` on a blocked step says.
pub const APPROVE_BLOCKED: &str =
    "a blocked call runs once a rule allows it: approve it in the app, or edit .govrun/policy.toml";
/// Two Ctrl-C within this window exit.
pub const DOUBLE_CTRL_C: Duration = Duration::from_secs(2);
/// A character this soon after `g` on an empty input is the rest of a
/// word (typed, sent by tmux or pasted): the `g` types and the drawer's
/// toggle is undone. Later the toggle stands.
pub const G_WORD: Duration = Duration::from_millis(300);
/// What the first Ctrl-C says, for [`DOUBLE_CTRL_C`].
pub const CTRL_C_HINT: &str = "Ctrl-C again within 2 s exits";
/// The input box's height, borders included.
const INPUT_ROWS: u16 = 3;

/// What the pane shows about the run that does not change per event.
#[derive(Debug, Clone)]
pub struct PaneInfo {
    pub model: String,
    pub enforced: bool,
    /// Full screen with the wordmark and mascot banner (not a tile).
    pub standalone: bool,
    /// The session id (the task id).
    pub session: String,
    pub color: bool,
    pub mascot: bool,
    /// The welcome bot plays its Idle animation (not `GOVRUN_MASCOT=still`).
    pub animate: bool,
    /// The terminal reports Shift-Enter apart from Enter (keyboard
    /// enhancement is on); else Alt-Enter is the newline key.
    pub shift_enter: bool,
    pub mascot_mode: govrun_mascot::ColorMode,
    pub version: String,
    /// The SecureVector app answered (the header's `● app connected`).
    pub connected: bool,
    /// The app's runtime file exists: it was run on this machine, so the
    /// off note says start it rather than install it.
    pub app_installed: bool,
    /// An app address is configured (`GOVRUN_APP_URL`, `[app]` in the
    /// config, or the app's runtime file): only then does the header say
    /// `standalone · no app` when it did not answer.
    pub app_configured: bool,
    /// Hosted: inside the launcher's tile beside its governance column
    /// (`GOVRUN_HOSTED=1`). The status line keeps one line and the
    /// welcome is compact; the column carries context, cost and calls.
    pub hosted: bool,
    /// In a launcher tile, beside the column or not (`GOVRUN_HOSTED` or
    /// `GOVRUN_HOSTED_HINT`): the tile's border carries the name, so the
    /// header row is dropped.
    pub tile: bool,
    /// The model's context window in tokens (the welcome line).
    pub window: u32,
    /// `.govrun/brief.md` exists (the welcome line).
    pub brief: bool,
    /// The optional launcher is on (the welcome's launcher line).
    pub launcher: bool,
    /// The terminal reports 16 colours: every colour is mapped to the
    /// nearest system colour after drawing.
    pub colors16: bool,
    /// What the terminal shows ([`govrun_tui::term_caps`]): every frame
    /// is passed through [`govrun_tui::apply_caps`], so no 24-bit colour
    /// reaches a 256- or 16-colour terminal. `None` draws as built.
    pub caps: Option<govrun_tui::TermCaps>,
}

/// A tool call's row.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolRow {
    pub call_id: String,
    pub tool: String,
    pub summary: String,
    /// `None` while running; the gate's verdict word once settled.
    pub verdict: Option<String>,
    /// The outcome summary once settled.
    pub outcome: String,
    pub expanded: bool,
    /// Bytes the tool returned (the audit's `bytes_returned`), once
    /// settled.
    pub bytes: u64,
    /// What the call names (`bash · ls`), from its ask: the command where
    /// the gate's summary gives only the shape (`bash · read`).
    pub subject: String,
    /// An ask paused this call: when it ends unanswered (interrupted) it
    /// counts as checked, never as blocked (`not run · interrupted`).
    pub asked: bool,
    /// The decision model scored or answered its ask: the row carries the
    /// `d` tag.
    pub scored: bool,
    /// The call put an image into the context (a read of an image file):
    /// the row carries the muted `img` tag.
    pub image: bool,
    /// Its ask is open (on screen or queued): the row reads `waiting for
    /// you` until it is answered.
    pub waiting: bool,
    /// When the call started (the rolling dots count from it).
    pub started: Option<Instant>,
    /// How long it ran, once settled.
    pub took: Option<Duration>,
    /// Edit and write: the file change (its diff and checkpoint), once
    /// settled.
    pub change: Option<Box<govrun_tools::FileChange>>,
}

/// An ask answered here: what it paused and how it went, for the
/// drawer's APPROVAL INBOX.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub tool: String,
    pub summary: String,
    /// The call it paused, when bound to one (its row gives the command).
    pub call: Option<String>,
    pub allowed: bool,
    /// The decision model scored or answered it (the `d` tag).
    pub scored: bool,
    /// The rule that asked (`policy rule 2: shell`), shown under the
    /// entry when it is opened.
    pub rule: Option<String>,
}

/// One transcript item.
#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    User(String),
    Assistant(String),
    Tool(ToolRow),
    Note(NoteKind, String),
    /// Output of the harness itself (slash commands).
    Info(String),
    /// `/help`'s first screen, laid out at the transcript's width when
    /// drawn (so a drawer opened later narrows it), coloured by column.
    Help {
        collapsed: bool,
    },
    /// A quiet line from the harness: something it skipped.
    Muted(String),
    /// A card: a title and its rows (the compaction plan and receipt).
    Card(String, Vec<String>),
    /// The session receipt (`/receipt`).
    Receipt(Box<crate::receipt::Receipt>),
}

/// One recalled past task (`/precedent`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrecedentRow {
    pub task: String,
    pub date: String,
    pub outcome: String,
    pub tokens: u64,
    /// Files read, with their outline when recorded.
    pub outline: Vec<String>,
    pub blocked: Vec<String>,
}

/// One `/learn` proposal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LearnRow {
    /// Its number for `/learn apply N` (1-based).
    pub number: usize,
    pub kind: String,
    pub text: String,
    pub saving_tokens: u64,
}

/// The session's team, shared with the pane for its sync reads (members,
/// events, stop).
#[derive(Clone)]
pub struct TeamView(pub govrun_team::Team);

/// Whose ask it is and which call it pauses, so it clears only when that
/// call finishes, its member finishes, or it is answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskTag {
    /// `root`, `plan`, `gc`, or a team member's name.
    pub owner: String,
    pub call: Option<String>,
}

/// The owner of an ask or a tool row: a member's name (`explore-1 · bash`),
/// else the top agent.
fn owner_of(tool: &str) -> &str {
    match tool.split_once(" · ") {
        Some((name, _)) => name,
        None => "root",
    }
}

/// The session's MCP servers, shared with the pane for the governance
/// column's Egress rows (read without waiting).
#[derive(Clone)]
pub struct McpView(
    pub std::sync::Arc<std::sync::Mutex<crate::extensions::Extensions>>,
    /// Whether a local server ran at the last read, for a busy slot.
    pub std::sync::Arc<std::sync::atomic::AtomicBool>,
);

impl McpView {
    pub fn new(ext: std::sync::Arc<std::sync::Mutex<crate::extensions::Extensions>>) -> McpView {
        McpView(ext, Default::default())
    }

    /// One row per server: `mcp <name> · <host>` (`stdio` for a program,
    /// `· off` when turned off). Empty while the slot is busy.
    pub fn rows(&self) -> Vec<String> {
        match self.0.try_lock() {
            Ok(e) => crate::extensions::mcp_egress_rows(&e),
            Err(_) => Vec::new(),
        }
    }

    /// Whether a local (stdio) server is running: what it connects to by
    /// itself is not seen. While the slot is busy, the last known answer.
    pub fn local_running(&self) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        match self.0.try_lock() {
            Ok(e) => {
                let on = crate::extensions::mcp_local_running(&e);
                self.1.store(on, Relaxed);
                on
            }
            Err(_) => self.1.load(Relaxed),
        }
    }
}

impl std::fmt::Debug for McpView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("McpView")
    }
}

impl std::fmt::Debug for TeamView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TeamView")
    }
}

/// The session's jobs, shared with the pane for the Timeline's rows.
#[derive(Clone)]
pub struct JobsView(pub govrun_tools::tools::job::Jobs);

impl std::fmt::Debug for JobsView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("JobsView")
    }
}

/// The Timeline's rows for the jobs still running:
/// `job · npm run dev · running 3 m`.
pub fn job_rows(jobs: &govrun_tools::tools::job::Jobs) -> Vec<String> {
    jobs.list()
        .into_iter()
        .filter(|j| j.running)
        .map(|j| {
            format!(
                "job · {} · running {}",
                one_line(&j.command),
                govrun_tools::tools::job::age_word(j.age)
            )
        })
        .collect()
}

/// A member's status glyph.
pub fn member_glyph(s: govrun_team::Status) -> &'static str {
    use govrun_team::Status;
    match s {
        Status::Queued => govrun_tui::glyph("○", "o"),
        Status::Running => " ",
        Status::Waiting => "?",
        Status::Done => govrun_tui::glyph("●", "*"),
        Status::Failed | Status::OverBudget => govrun_tui::glyph("✕", "x"),
        Status::Stopped => govrun_tui::glyph("■", "#"),
    }
}

/// How long each reaction of the small Guardian plays. A block then
/// holds still until the next key; an ask while it waits.
pub const REACT_ASK: Duration = Duration::from_secs(3);
pub const REACT_BLOCKED: Duration = Duration::from_secs(3);
pub const REACT_FLAGGED: Duration = Duration::from_secs(2);
/// The done face after a turn ends: 2 s ([`govrun_mascot::DONE_TICKS`]).
pub const REACT_DONE: Duration = Duration::from_secs(2);
/// A model call's thinking line shows `thinking` this long between the
/// branded lines ...
pub const TAIL_EVERY: Duration = Duration::from_secs(8);
/// ... and each branded line this long.
pub const TAIL_HOLD: Duration = Duration::from_secs(3);

/// A reaction of the small Guardian to one recorded event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reaction {
    pub state: WardenState,
    pub start: Instant,
    pub hold: Duration,
}

/// The hint after a lone `n` on an empty input in the harness alone.
pub const GROW_HINT: &str = "n again adds a session beside this one · keep typing to write";

impl PaneState {
    /// Marks the screen for a redraw (a change made from outside the
    /// pane, an attachment chip).
    pub(crate) fn redraw(&mut self) {
        self.version += 1;
    }
}

/// The offer for a bare image path sent alone.
pub fn attach_offer_hint(name: &str) -> String {
    format!(
        "attach {}? Enter yes · Esc keeps it as text",
        govrun_tui::sanitize(name)
    )
}

/// The hint after Esc declined an attachment offer.
pub const ATTACH_DECLINED_HINT: &str = "kept as text · Enter sends it";

/// The hint while a typed line waits for the running turn.
pub const STEER_HINT: &str = "queued for the next step · Esc takes it back";
/// App ticks per dots step while an ask waits (2 Hz at 12 ticks a second).
pub const ASK_TICK_EVERY: u32 = 6;

/// The hint when a line is queued while an ask is open.
pub const STEER_ASK_HINT: &str = "queued · answer the ask with Enter on an empty line";
/// The footer while an ask waits and the input holds a draft: letters
/// type, so the way to answer is said.
pub const ASK_DRAFT_HINT: &str = "  y or n on an empty line";
/// After an ask closes an overlay to show itself, how long its answer
/// keys are held: a key meant for the overlay never answers it.
pub const ASK_GUARD: Duration = Duration::from_millis(600);

/// The hint when a stopped turn had taken a steered line the model has
/// not answered yet.
pub const STEER_UNSEEN_HINT: &str = "sent · the model sees it on the next turn";

/// What a key asks the driver to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaneAction {
    None,
    /// Run a turn with this input.
    Submit(String),
    /// Run a slash command.
    Slash(String),
    /// Run this command for the user (`!<command>` while idle).
    Run(String),
    /// A key on the proactive rating line: 1, 2 or 3.
    Rate(u8),
    /// Enter on the proactive rating line: skipped.
    RateSkip,
    /// Cancel the running turn.
    Cancel,
    /// Leave: `true` when a double Ctrl-C cut a turn, else completed (a
    /// double Ctrl-C while idle too).
    Exit {
        interrupted: bool,
    },
    /// Put this text (already as the screen shows it) on the clipboard.
    Copy(String),
    /// Ctrl+V: attach the image on the clipboard.
    PasteImage,
    /// Attach this image file (a bare path the user confirmed).
    Attach(std::path::PathBuf),
    /// Answer the pending ask locally.
    Answer {
        ask_id: String,
        allow: bool,
    },
    /// Answer the model's `ask_user` question: a pick, typed text, or a
    /// skip.
    Reply {
        ask_id: String,
        reply: govrun_tools::tools::ask_user::Reply,
    },
    /// Answer the pending ask allow and keep it: for this session (`s`),
    /// or as a rule in the project's policy (`p`, `project`).
    Remember {
        ask_id: String,
        project: bool,
    },
    /// Write the project rule `p` showed for this ask, and answer it.
    ConfirmRule {
        ask_id: String,
    },
    /// A pick in a list the harness acts on (a model to switch to, a
    /// session to resume, a compaction choice, an audit row).
    ListPick {
        kind: crate::list::ListKind,
        key: String,
    },
    /// The "key needed" card kept a pasted key: store it for this
    /// session (memory only) and switch to `model`. The key's `Debug`
    /// never shows it.
    SessionKey {
        var: String,
        model: String,
        key: govrun_core::session_keys::SecretText,
    },
    /// The delegation card saved a choice for the decision model.
    SaveDelegation(govrun_govern::Delegation),
    /// The `/decide` card's question, to ask.
    DecideAsk(crate::slash::DecideArg),
    /// The decision list's pick: a decision model's id, or `None` for
    /// `off`.
    DecisionPick(Option<String>),
    /// The delegation card closed with Esc: nothing changes.
    DelegationKept,
    /// A row action in a list (`x` on a memory fact).
    ListKey {
        kind: crate::list::ListKind,
        key: String,
        ch: char,
    },
    /// Voice: start recording (Space held, or tapped in tap mode).
    VoiceStart,
    /// Voice: stop recording and transcribe.
    VoiceStop,
    /// Voice: Esc or Ctrl-C while recording or transcribing: the audio
    /// is dropped and the input is back as it was.
    VoiceCancel,
    /// Voice: `y` to the model download ask.
    VoiceInstall,
}

/// `/model`'s picker: every catalog model, one selected.
#[derive(Debug, Clone, PartialEq)]
pub struct Picker {
    pub rows: Vec<crate::setup::ModelRow>,
    pub at: usize,
}

impl Picker {
    /// The picker with `current` selected (else the first model this
    /// build runs).
    /// The models this build runs come first, so the arrows move among
    /// them before the ones marked `not in this build`.
    pub fn new(current: &str) -> Picker {
        // Only what this build runs (`govrun models` lists the rest).
        let mut rows = crate::setup::catalog_rows();
        rows.retain(|r| r.runnable);
        let at = rows
            .iter()
            .position(|r| r.id == current && r.runnable)
            .or_else(|| rows.iter().position(|r| r.runnable))
            .unwrap_or(0);
        Picker { rows, at }
    }

    /// Moves one row forward or back over the rows this build runs,
    /// wrapping at either end.
    pub fn wrap_step(&mut self, forward: bool) {
        let runnable: Vec<usize> = (0..self.rows.len())
            .filter(|i| self.rows[*i].runnable)
            .collect();
        if runnable.is_empty() {
            return;
        }
        let at = runnable.iter().position(|i| *i == self.at).unwrap_or(0);
        let n = runnable.len();
        self.at = runnable[if forward {
            (at + 1) % n
        } else {
            (at + n - 1) % n
        }];
    }

    /// Moves the selection by `by` rows, over rows this build can run,
    /// stopping at either end.
    pub fn step(&mut self, by: isize) {
        let n = self.rows.len() as isize;
        let mut at = self.at as isize;
        let mut left = by.unsigned_abs();
        let dir = by.signum();
        while left > 0 {
            let mut next = at + dir;
            while (0..n).contains(&next) && !self.rows[next as usize].runnable {
                next += dir;
            }
            if !(0..n).contains(&next) {
                break;
            }
            at = next;
            left -= 1;
        }
        self.at = at as usize;
    }
}

/// How many decision calls the drawer's DECISIONS keeps.
pub const DECISION_ROWS: usize = 20;

/// How many notices the drawer's Notices section keeps.
pub const NOTICE_KEEP: usize = 50;

/// The end of the line a pasted key's notice has (`<VAR>` before it).
pub const KEY_SET_TAIL: &str = " set for this session · not saved";

/// How long the latest notice shows on the row under the status line.
pub const NOTICE_SHOWN: Duration = Duration::from_secs(6);

/// A line the harness says on its own, outside the conversation (the app
/// link, a copy, a key set for the session): the row under the status
/// line shows the newest for [`NOTICE_SHOWN`], the drawer keeps them.
#[derive(Debug, Clone, PartialEq)]
pub struct Notice {
    pub text: String,
    pub at: Instant,
    /// The wall-clock time it came (`HH:MM`), for the drawer.
    pub stamp: String,
}

/// One destination in the drawer's Egress list: host, port, whether the
/// call only named it, and how many rows recorded it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EgressRow {
    pub host: String,
    pub port: u16,
    pub named: bool,
    pub count: u32,
    /// On this machine (`localhost`, `127.0.0.0/8`, `::1`): listed apart.
    pub local: bool,
}

/// The local destinations (`localhost`, `127.0.0.0/8`, `::1`) the URLs in
/// `text` name, as `(host, port)`: a call's subject (`browser_navigate`'s
/// URL). The audit leaves loopback out of its named rows, so the pane
/// lists these itself, for display only; nothing is decided by them.
pub(crate) fn local_dests(text: &str) -> Vec<(String, u16)> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find("://") {
        let scheme: String = rest[..i]
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<String>()
            .to_ascii_lowercase();
        let after = &rest[i + 3..];
        let end = after
            .find(|c: char| {
                matches!(c, '/' | '\\' | '?' | '#' | '"' | '\'' | '<' | '>') || c.is_whitespace()
            })
            .unwrap_or(after.len());
        let authority = &after[..end];
        let hostport = authority.rsplit('@').next().unwrap_or("");
        let (host, port) = if let Some(v6) = hostport.strip_prefix('[') {
            match v6.split_once(']') {
                Some((h, p)) => (format!("[{h}]"), p.strip_prefix(':')),
                None => (String::new(), None),
            }
        } else {
            match hostport.rsplit_once(':') {
                Some((h, p)) => (h.to_string(), Some(p)),
                None => (hostport.to_string(), None),
            }
        };
        let default = match scheme.as_str() {
            "https" | "wss" => 443,
            _ => 80,
        };
        let port = match port {
            Some(p) => p.parse::<u16>().ok(),
            None => Some(default),
        };
        if let Some(port) = port
            && !host.is_empty()
            && govrun_core::config::is_local_host(&host)
        {
            let pair = (host.to_ascii_lowercase(), port);
            if !out.contains(&pair) {
                out.push(pair);
            }
        }
        rest = &after[end..];
    }
    out
}

/// Most destinations the pane keeps; the oldest seen drop past it.
pub const EGRESS_KEPT: usize = 1000;

/// One decision call as the drawer lists it: `purpose · answer ·
/// confidence · ms`.
#[derive(Debug, Clone, PartialEq)]
pub struct DecisionRow {
    pub purpose: String,
    /// The answers as text (`is_ok yes 0.94`).
    pub answer: String,
    /// The model's confidence when it gave one.
    pub confidence: Option<f32>,
    pub latency_ms: u64,
    /// The call's cost in micro-dollars (0 when unknown).
    pub cost_micro: u64,
}

impl DecisionRow {
    /// The row from a `Decision` audit event; `None` for any other.
    pub fn from_event(kind: &govrun_core::EventKind) -> Option<DecisionRow> {
        let govrun_core::EventKind::Decision {
            purpose,
            answers,
            cost_usd,
            latency_ms,
            ..
        } = kind
        else {
            return None;
        };
        Some(DecisionRow::from_parts(
            purpose,
            answers,
            *cost_usd,
            *latency_ms,
        ))
    }

    /// The row from a call's audited answers and numbers.
    pub fn from_parts(
        purpose: &str,
        answers: &[govrun_core::AuditAnswer],
        cost_usd: f64,
        latency_ms: u64,
    ) -> DecisionRow {
        let answer = answers
            .iter()
            .map(|a| {
                if a.value.is_empty() {
                    format!("{} {}", a.id, a.kind)
                } else {
                    format!("{} {}", a.id, a.value)
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        let confidence = answers.iter().find_map(|a| a.confidence);
        DecisionRow {
            purpose: purpose.to_string(),
            answer,
            confidence,
            latency_ms,
            cost_micro: govrun_core::money::micro_of(cost_usd),
        }
    }

    /// `decision test · is_ok yes 0.94 · confidence – · 412 ms`.
    pub fn line(&self) -> String {
        let conf = self
            .confidence
            .map_or_else(|| "–".to_string(), |c| format!("{c:.2}"));
        format!(
            "{} · {} · confidence {conf} · {} ms",
            self.purpose, self.answer, self.latency_ms
        )
    }
}

/// A section of the governance drawer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sec {
    Tools,
    Timeline,
    Agents,
    Context,
    /// The decision model's calls: shown while one is picked or a call
    /// was made.
    Decisions,
    Egress,
    Inbox,
    /// The harness's notices, newest first: shown once one
    /// came.
    Notices,
}

impl Sec {
    pub fn title(self) -> &'static str {
        match self {
            Sec::Tools => "Tool Calls",
            Sec::Timeline => "Timeline",
            Sec::Agents => "Subagents",
            Sec::Context => "Context & Cost",
            Sec::Decisions => "Decisions",
            Sec::Egress => "Egress",
            Sec::Inbox => "Approval Inbox",
            Sec::Notices => "Notices",
        }
    }
}

/// Where the drawer's cursor stands: a section header, a timeline step,
/// or an answered ask in the APPROVAL INBOX (its index in `resolved`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    Header(Sec),
    Step(usize),
    Answer(usize),
}

/// A mouse selection in the transcript: two (line, column) cells, the
/// press and where the pointer is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextSel {
    pub a: (usize, u16),
    pub b: (usize, u16),
    pub dragging: bool,
}

impl TextSel {
    /// The two ends, first one first.
    pub fn ordered(&self) -> ((usize, u16), (usize, u16)) {
        if self.a <= self.b {
            (self.a, self.b)
        } else {
            (self.b, self.a)
        }
    }
}

/// The text between two cells of `lines` (`lines[0]` is line `from`):
/// the first line from its column, the last to its column (inclusive),
/// whole lines between; columns are screen cells, so a wide glyph counts
/// two; trailing spaces trimmed; lines joined with newlines.
pub fn range_text(lines: &[String], from: usize, a: (usize, u16), b: (usize, u16)) -> String {
    use unicode_width::UnicodeWidthChar;
    let (a, b) = if a <= b { (a, b) } else { (b, a) };
    let mut out: Vec<String> = Vec::new();
    for abs in a.0..=b.0 {
        let Some(line) = abs.checked_sub(from).and_then(|i| lines.get(i)) else {
            continue;
        };
        let c0 = if abs == a.0 { a.1 as usize } else { 0 };
        let c1 = if abs == b.0 { b.1 as usize } else { usize::MAX };
        let mut x = 0usize;
        let mut kept = String::new();
        for ch in line.chars() {
            let w = ch.width().unwrap_or(0);
            // A glyph is in when any of its cells is.
            if x + w.max(1) > c0 && x <= c1 {
                kept.push(ch);
            }
            x += w;
        }
        out.push(kept.trim_end().to_string());
    }
    out.join("\n")
}

/// The cells of the word under column `col` of `line` (a run of
/// non-space characters), as (first, last) columns.
pub fn word_at(line: &str, col: u16) -> Option<(u16, u16)> {
    use unicode_width::UnicodeWidthChar;
    let mut cells: Vec<(usize, usize, bool)> = Vec::new();
    let mut x = 0usize;
    for ch in line.chars() {
        let w = ch.width().unwrap_or(0).max(1);
        cells.push((x, x + w - 1, ch.is_whitespace()));
        x += w;
    }
    let i = cells
        .iter()
        .position(|(s, e, _)| (*s..=*e).contains(&(col as usize)))?;
    if cells[i].2 {
        return None;
    }
    let mut lo = i;
    while lo > 0 && !cells[lo - 1].2 {
        lo -= 1;
    }
    let mut hi = i;
    while hi + 1 < cells.len() && !cells[hi + 1].2 {
        hi += 1;
    }
    Some((cells[lo].0 as u16, cells[hi].1 as u16))
}

/// Where the last full-screen frame put things, for the mouse.
#[derive(Debug, Clone, Default)]
pub struct Hits {
    pub transcript: Rect,
    pub drawer: Option<Rect>,
    /// How far the drawer scrolls.
    pub drawer_max: usize,
    /// The drawer's first text row on screen.
    pub drawer_top: u16,
    /// The header or timeline step each shown drawer row belongs to.
    pub drawer_rows: Vec<Option<Stop>>,
    /// The same for every drawer line, scrolled or not (the cursor keeps
    /// itself in view with it).
    pub drawer_all: Vec<Option<Stop>>,
    /// The drawer's text rows on screen.
    pub drawer_height: usize,
    /// The item each visible transcript row belongs to, from its top; a
    /// fold's line carries [`FOLD_LINE`] with its first row.
    pub rows: Vec<Option<usize>>,
    /// The transcript line shown on the rect's top row.
    pub top: usize,
    /// The transcript line `lines[0]` is.
    pub lines_from: usize,
    /// Transcript lines as plain text, as drawn: every line while a mouse
    /// selection is open, else the visible ones.
    pub lines: Vec<String>,
    /// `/model`'s picker, when open.
    pub picker: Option<Rect>,
    /// The picker row drawn on each screen row of the picker, from its
    /// top; `None` for the title and blank rows.
    pub picker_rows: Vec<Option<usize>>,
    /// The list overlay, when open.
    pub list: Option<Rect>,
    /// The index into the list's `rows` drawn on each screen row of the
    /// list, from its top; `None` for the title, filter line, headers and
    /// blanks.
    pub list_rows: Vec<Option<usize>>,
    /// The agents strip under the input box, when drawn: a click on it
    /// opens `/agents`.
    pub strip: Option<Rect>,
    /// The command list over the input box, when drawn, and the row each
    /// of its screen rows picks (`None` for the `N more` line).
    pub cmdlist: Option<Rect>,
    pub cmdlist_rows: Vec<Option<usize>>,
}

/// Everything the pane draws.
#[derive(Debug, Clone)]
pub struct PaneState {
    pub info: PaneInfo,
    pub items: Vec<Item>,
    pub turn: u32,
    pub state_word: String,
    pub running: bool,
    /// The ask on screen; more wait in `asks_waiting`.
    pub ask: Option<AskView>,
    pub ask_tag: Option<AskTag>,
    pub asks_waiting: VecDeque<(AskTag, AskView)>,
    /// What raised each gate ask on screen or waiting, by ask id: `s`
    /// and `p` are offered from it (never for the safety floor). An ask
    /// missing here (a plan gate, a member's ask) is answered once.
    pub remember: std::collections::HashMap<String, govrun_govern::AskInfo>,
    /// Asks answered `y` this session, by the key `s` would allow.
    allowed_by_key: std::collections::HashMap<String, u32>,
    /// The ask whose project rule `p` showed: the next key confirms it
    /// (`y`, Enter) or cancels it (any other).
    pub confirm_rule: Option<String>,
    pub context_line: String,
    /// The running turn's latest status.
    pub status: StatusLine,
    pub totals: Totals,
    pub tool_calls: u32,
    /// Tool calls the harness repaired this session (`n repaired`).
    pub repaired: u32,
    /// Calls the provider sent no usage for, this run: the exit line's
    /// `cost unknown`. `/clear` keeps it (the spend it qualifies stays).
    pub usage_missing: u32,
    pub recorded: u32,
    /// Of [`Self::recorded`], the calls to an external (MCP) server: the
    /// Tool Calls header's `· N external`.
    pub recorded_external: u32,
    /// Tokens of finished turns, for the cache share.
    pub input_tokens: u64,
    /// Output tokens of finished turns (the agents strip's `main` row).
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub input: String,
    pub history: Vec<String>,
    history_pos: Option<usize>,
    /// What was typed before the first `↑`, and the prefix that narrows the walk.
    history_draft: Option<String>,
    history_prefix: String,
    /// The selected tool row (an index into `items`).
    pub selected: Option<usize>,
    /// `selected` names the fold that starts at that row, not the row.
    pub fold_sel: bool,
    /// `y` copies the selected item: set by a keyboard selection or a
    /// right press, cleared by the next other key. A left click only
    /// opens a row, so a `y` typed after it reaches the input.
    copy_armed: bool,
    /// Folds shown open, by their first row.
    pub folds_open: Vec<usize>,
    /// Transcript lines scrolled up from the bottom.
    pub scroll: usize,
    last_ctrl_c: Option<Instant>,
    /// The first Ctrl-C of the pair cut a running turn: the pair then
    /// ends the session as `stopped by you`, else as `completed`.
    ctrl_c_cut: bool,
    /// A one-line hint over the input box.
    pub hint: Option<String>,
    /// `/voice`: hold Space to talk (see [`crate::voice`]).
    pub voice: crate::voice::VoiceUi,
    /// When the first Ctrl-C of a pair came: its hint shows for
    /// [`DOUBLE_CTRL_C`] and never over an open drawer's keys.
    pub ctrl_c_at: Option<Instant>,
    /// Asks answered here, oldest first (the drawer's APPROVAL INBOX).
    pub resolved: Vec<Resolved>,
    /// The decision model beside the LLM (its catalog id), when one is
    /// picked: the header and footer show `<llm> + <decision>`.
    pub decision: Option<String>,
    /// The session's last decision calls, oldest first (the drawer's
    /// DECISIONS), at most [`DECISION_ROWS`].
    pub decisions: Vec<DecisionRow>,
    /// The session's destinations as the audit records them, the one
    /// seen last at the end (the drawer's Egress list).
    pub egress: Vec<EgressRow>,
    /// The local page each MCP server's calls last named (`playwright` →
    /// `127.0.0.1:8766`): its later calls that name none count on that row.
    pub(crate) mcp_pages: std::collections::HashMap<String, (String, u16)>,
    /// A shell command ran this session: the Egress section says what it
    /// cannot see.
    pub shell_ran: bool,
    /// Model rounds so far: one more at every status the loop sends (it
    /// sends one after each model reply).
    pub model_round: u32,
    /// The model round each tool row came in, by item: a fold never
    /// spans two rounds.
    pub row_round: std::collections::HashMap<usize, u32>,
    /// The text a bare heredoc-to-stdout bash call prints, by call id: the
    /// quiet transcript shows it in place of the call.
    pub shown_out: std::collections::HashMap<String, String>,
    /// The muted result line under a finished tool row, by call id.
    pub results: std::collections::HashMap<String, String>,
    /// The latest output line of a running call, by call id, and when it
    /// was taken (at most four updates a second).
    pub live_out: std::collections::HashMap<String, (String, Instant)>,
    /// Rows the keys overlay is scrolled down.
    pub keys_scroll: usize,
    /// Tokens in the context window as the loop last reported them
    /// (`StatusLine::context_tokens`) and whether that is an estimate;
    /// `None` until a report, and again after a compaction.
    pub ctx: Option<(u64, bool)>,
    pub fatal: Option<String>,
    /// The governance drawer is open (`g`, full screen only). It is a
    /// pinned panel: it stays open through typing, turns and `/clear`
    /// until `g` on an empty input closes it.
    pub drawer: bool,
    /// The drawer has the keys (Tab on an empty input moves them there,
    /// Tab or Esc gives them back); the input has them otherwise.
    pub drawer_focus: bool,
    /// `g` on an empty input just showed or hid the drawer: the drawer's
    /// state before it and when. If the next key is a plain character
    /// within [`G_WORD`] the toggle is undone and `g` and that character
    /// are typed, so a word that starts with `g` still types; later, the
    /// toggle stands.
    g_seed: Option<(bool, Instant)>,
    /// `g` showed or hid the drawer: the state to remember in the user's
    /// config (`[ui] governance`), taken once the `g` stands (see
    /// [`PaneState::take_drawer_pref`]).
    drawer_pref: Option<bool>,
    /// Drawer rows scrolled down from its top.
    pub drawer_scroll: usize,
    /// The keys overlay is open (`?`, full screen only).
    pub keys_open: bool,
    /// The key that opened an overlay from an empty input: typing on puts
    /// it back in front of the next character, so `go` still types `go`.
    overlay_seed: Option<char>,
    /// `n` on an empty input in the harness alone: a second `n` adds a
    /// session beside this one (`/launcher`); any other key types the `n`
    /// and goes on as typed.
    grow_armed: bool,
    /// `/model`'s picker, while open.
    pub picker: Option<Picker>,
    /// The last turns' step timelines, oldest first (at most
    /// [`crate::timeline::KEEP_TURNS`]).
    pub timeline: Vec<crate::timeline::TurnTimeline>,
    /// Turns back from the newest the drawer shows (Left/Right).
    pub tl_back: usize,
    /// The drawer's selected step (Up/Down).
    pub tl_sel: Option<usize>,
    /// The drawer's expanded steps (Enter or a click).
    pub tl_open: Vec<usize>,
    /// The next turn's number when the pane's own count is not the
    /// agent's: after `/rewind N` (turn N again) and after a resume.
    pub rewound_to: Option<u32>,
    /// The drawer's open sections, kept for the session (TOOL CALLS
    /// from the start).
    pub gov_open: Vec<Sec>,
    /// The inbox's answered asks shown open (their rule under them), by
    /// index in `resolved`.
    pub answers_open: Vec<usize>,
    /// The drawer's cursor (Up/Down).
    pub gov_at: Option<Stop>,
    /// The clock the drawer reads (tests pin it).
    pub now_override: Option<Instant>,
    /// The wall-clock time every governance row is stamped with
    /// (`HH:MM`), pinned by tests; `None` reads the local clock.
    pub stamp_override: Option<String>,
    /// When each call started (`HH:MM`), by call id.
    pub call_stamps: std::collections::HashMap<String, String>,
    /// When each ask arrived (`HH:MM`), by ask id.
    pub ask_stamps: std::collections::HashMap<String, String>,
    /// When each answered ask was answered (`HH:MM`), by its index in
    /// `resolved`.
    pub resolved_stamps: Vec<String>,
    /// The open list overlay (`/provider`, `/model`, the palette, …).
    pub list: Option<crate::list::ListOverlay>,
    /// The workspace whose files `@` lists; `None` keeps `@` a plain
    /// character.
    pub files_root: Option<std::path::PathBuf>,
    /// Commands sent from this repository, newest last (`.govrun/commands-mru`),
    /// loaded on the first key; they rank the suggestions.
    mru: Vec<String>,
    mru_loaded: bool,
    /// The command list's selection and first shown row, whether Esc
    /// closed it, and the input these belong to.
    cl_at: usize,
    cl_top: usize,
    cl_closed: bool,
    cl_seen: String,
    /// The selection was moved since the input changed: after `/mode `
    /// no word is selected until then, so Enter runs the command alone.
    cl_moved: bool,
    /// Whether the model in use takes images and images are on: an image
    /// picked from the `@` list then goes in as `@image <path>`.
    pub model_images: Option<(crate::attach::ModelImages, bool)>,
    /// The key variables the model list reads instead of the process
    /// environment (tests); `None` reads the environment.
    pub key_vars: Option<std::collections::BTreeMap<String, String>>,
    /// The "key needed" card, while open: it takes every key but Ctrl-C
    /// and Ctrl-D (see [`crate::keycard`]).
    pub key_card: Option<crate::keycard::KeyCard>,
    /// The delegation card, while open: it takes every key but Ctrl-C and
    /// Ctrl-D (see [`crate::delegcard`]).
    pub deleg_card: Option<crate::delegcard::DelegationCard>,
    /// The `/decide` card (see [`crate::decidecard`]).
    pub decide_card: Option<crate::decidecard::DecideCard>,
    /// The decision list, `/decide model` (see [`crate::decidelist`]).
    pub decision_pick: Option<crate::decidelist::DecisionList>,
    /// The `/decide` card set aside while its `decision model` row's list
    /// (and a key card after it) is open; it comes back after the pick.
    pub decide_held: Option<crate::decidecard::DecideCard>,
    /// What the decision model may do with asks, for the header (`answers
    /// low`); `None` in annotate.
    pub decision_mode: Option<String>,
    /// `/decide review on` with a decision model picked: the drawer's
    /// Decisions header says `review on`.
    pub decision_review: bool,
    /// Review's consultations and held steps this session (asked, held).
    pub decision_review_counts: (u32, u32),
    /// The open `@` list: the input before the `@`, and the files read
    /// when it opened.
    pub mention: Option<(String, crate::mention::Files)>,
    /// Images attached for the next message, shown as chips above the
    /// input; Backspace on an empty input removes the last.
    pub chips: Vec<crate::attach::Chip>,
    /// A bare image path sent alone: the text and the file it names,
    /// offered as an attachment (Enter yes, Esc keeps it as text).
    pub attach_offer: Option<(String, std::path::PathBuf)>,
    /// The text whose offer Esc declined: Enter sends it as text.
    pub attach_declined: Option<String>,
    /// The pending ask's list row: 0 allow, 1 deny.
    pub ask_at: usize,
    /// The memory fact a first `x` armed for forgetting.
    pub forget_armed: Option<String>,
    /// `/memory` was asked for and its facts are on the way.
    pub memory_pending: bool,
    /// The session's team, when one is installed.
    pub team: Option<TeamView>,
    /// The session's jobs (the Timeline keeps the running ones in view).
    pub jobs: Option<JobsView>,
    /// The session's MCP servers (the Egress rows).
    pub mcp: Option<McpView>,
    /// `r` on the `/mcp` card: the server waiting for y/n.
    pub mcp_remove_armed: Option<String>,
    /// Search is keyless and no search MCP server is on: the welcome says
    /// `search: keyless`.
    pub search_keyless: bool,
    /// A detail at the top of the drawer: a title and its rows (a member's
    /// answer, a recalled task, the `/context` card).
    pub drawer_detail: Option<(String, Vec<String>)>,
    /// The recalled past tasks (`/precedent`).
    pub precedent: Vec<PrecedentRow>,
    /// The last plan run's line (`/run`).
    pub plan_line: Option<String>,
    /// The session's goal on the mascot block's session line (`goal
    /// 3/20`) while one is set.
    pub goal_tag: Option<String>,
    /// The goal in the drawer's Context & Cost section: `goal: <text> ·
    /// <state>`.
    pub goal_line: Option<String>,
    /// The next scheduled task on the status row (`⏱ #1 in 4s`), or what
    /// holds it, while a `/schedule-task` exists.
    pub schedule_tag: Option<String>,
    /// The `/learn` proposals.
    pub learn: Vec<LearnRow>,
    /// The effort word when a level was set at start (`--effort` or
    /// `[model] effort`): `effort high` or `effort n/a`; empty when unset.
    /// The welcome's model line carries it.
    pub start_effort: String,
    /// One muted line under the welcome (why the full view is not
    /// showing, say), shown until the first turn starts.
    pub opening_note: Option<String>,
    /// Auto-approve is on (`--auto`, `[gate] auto_approve`): the status
    /// line and the header say `auto-approve` in the warning colour.
    pub auto_approve: bool,
    /// Audit rows lost this session (sticky): the status line says
    /// `audit write failed: N rows missing` in the danger colour.
    pub audit_missing: u64,
    /// `/mouse off` (or `GOVRUN_NO_MOUSE`, `[ui] mouse = false`): the
    /// terminal selects text, the pane takes no drags.
    pub mouse_off: bool,
    /// The shell's folder (home as `~`) and its repository's branch, for
    /// the row under the input; `None` shows nothing.
    pub place: Option<(String, Option<String>)>,
    /// The mouse selection in the transcript, drawn reversed until Esc or
    /// the next click.
    pub text_sel: Option<TextSel>,
    /// The last press in the transcript: when, where, and how many in a
    /// row (double and triple clicks).
    pub last_press: Option<(Instant, (usize, u16), u8)>,
    /// The compact header Guardian's glance/blink frame.
    pub header_face_frame: u8,
    /// The app clock's tick for the waiting dots (12 a second), moved by
    /// the loop only while [`PaneState::wants_tick`].
    pub wait_tick: u32,
    /// When the model call in flight started; `None` once its first token
    /// or its usage came back.
    pub call_started: Option<Instant>,
    /// The tool call the model is writing (its label) and when it began:
    /// `preparing <tool>` until the call starts or the turn ends.
    pub preparing: Option<(String, Instant)>,
    /// The loop's automatic compaction runs.
    pub compacting: bool,
    /// A rate-limit wait: retry `.0` of `.1` goes out at `.2`.
    pub rate_limit: Option<(u32, u32, Instant)>,
    /// An ask closed an overlay to show itself: its answer keys are held
    /// until this instant ([`ASK_GUARD`]).
    pub ask_guard: Option<Instant>,
    /// A turn a schedule started is running: its asks are guarded.
    pub sched_turn: bool,
    /// The sensor command running after an edit, and when it started.
    pub sensor: Option<(String, Instant)>,
    /// Where the last full-screen frame put things.
    pub hits: RefCell<Hits>,
    /// Lines typed while a turn runs, for the loop to take at its next
    /// step (the harness installs the same queue in the agent).
    pub steer: govrun_agent::SteerQueue,
    /// The queued lines as the transcript shows them (under the live
    /// rows, tagged `queued`), oldest first, until the loop takes them.
    pub queued: Vec<String>,
    /// User rows taken back with Esc before the loop took them: drawn
    /// struck with `dropped`.
    pub dropped_rows: Vec<usize>,
    /// A turn ended with lines still queued: the harness starts the next
    /// turn with this text at once.
    pub steer_turn: Option<String>,
    /// A queued `!<command>` to run now that the turn ended (its command).
    pub steer_run: Option<String>,
    /// A stopping turn had taken steered lines no model call answered:
    /// they stay sent (the ledger has them), and the stop says so.
    steer_unseen: bool,
    /// The turn waits out a usage limit: the waiting line the thinking
    /// line and the governance drawer show.
    pub limit_wait: Option<String>,
    /// Subagents waiting out a usage limit, by name.
    pub children_waiting: std::collections::BTreeSet<String>,
    /// The small Guardian's reaction to the last recorded alert, while it
    /// plays.
    pub reaction: Option<Reaction>,
    /// Reactions played this session (one per recorded event).
    pub reactions_fired: u32,
    /// Events already reacted to, by id: a second copy never plays again.
    reacted: std::collections::HashSet<String>,
    /// When the pane opened: an event recorded before it never reacts.
    pub opened: Instant,
    /// The largest scroll offset the last frame allowed (`None` before
    /// the first frame): the wheel and PageUp clamp to it.
    pub scroll_max: std::cell::Cell<Option<usize>>,
    /// The last frame drew the mascot block: only then does
    /// the face keep its glance and blink after the first prompt.
    pub block_shown: std::cell::Cell<bool>,
    /// The transcript's width and rendered rows at the last frame, so a
    /// reader scrolled up keeps the same text on screen as rows arrive.
    pub scroll_seen: std::cell::Cell<Option<(usize, usize)>>,
    /// Rows that arrived under a reader scrolled up since the last key or
    /// click: added to [`PaneState::scroll`] at the next one.
    pub scroll_grown: std::cell::Cell<usize>,
    /// `GOVRUN_REDUCED_MOTION=1`, read once: every face holds its first
    /// frame.
    pub reduced_motion: bool,
    /// `[ui] transcript = "rows"` (the default): every tool call as its
    /// own live row, a state dot and its result line. Off (`/transcript
    /// quiet`): one muted line per assistant step that made calls, opened
    /// with Enter.
    pub transcript_rows: bool,
    /// No `[ui] transcript` choice was made: the transcript is quiet while
    /// the governance drawer is on screen and rows without it
    /// ([`PaneState::rows_now`]). Any `/transcript rows|quiet` ends it.
    pub transcript_auto: bool,
    /// The last compaction note (`demoted 3 results, freed 2.8k`), for
    /// the drawer's Context & Cost section; it is not a transcript item.
    pub compaction_last: Option<String>,
    /// Compaction notes since the turn began.
    pub compaction_turn: usize,
    /// Compaction notes that came outside a turn (`/compact`'s output),
    /// by item: the quiet transcript shows these.
    pub compact_inline: Vec<usize>,
    /// `decided:` lines of questions the user asked with `/decide`, by
    /// item: the quiet transcript shows these (an agent's own
    /// consultation is in the drawer's Decisions).
    pub user_decided: Vec<usize>,
    /// The first item of the turn running (or last run): a call with no
    /// result before it was cut off, never still running.
    pub turn_first_item: usize,
    /// The user asked for a compaction (`/compact`): its notes outside a
    /// turn stay in the transcript; any other outside a turn is a notice.
    pub compact_asked: bool,
    /// The notices, oldest first, the newest [`NOTICE_KEEP`].
    pub notices: std::collections::VecDeque<Notice>,
    /// Notices said since the pane opened (the ring drops the oldest):
    /// the headless queue run prints the new ones by it.
    pub notices_said: usize,
    /// A key other than 1, 2, 3 or Enter dismissed the proactive rating
    /// line: the harness counts it as a skip.
    pub rate_dismissed: bool,
    /// Screens showing this harness (its own terminal and every attached
    /// one): the status line says `2 screens` when more than one.
    pub screens: usize,
    /// The behaviour rule a call's row names after its verdict
    /// (`asked · test-tamper`), by call id.
    pub rule_tags: std::collections::HashMap<String, &'static str>,
    /// Bumped on every change the transcript can show.
    version: u64,
    /// The wrapped transcript: (width, version, items, selected, lines).
    wrapped: RefCell<Option<WrapCache>>,
}

/// A wrapped transcript and the item each line belongs to.
pub type Wrapped = (Vec<Line<'static>>, Vec<Option<usize>>);

type WrapCache = (usize, u64, usize, Option<usize>, Wrapped);

impl PaneState {
    pub fn new(info: PaneInfo) -> Self {
        let model = info.model.clone();
        PaneState {
            info,
            items: Vec::new(),
            turn: 0,
            state_word: "ready".to_string(),
            running: false,
            ask: None,
            ask_tag: None,
            asks_waiting: VecDeque::new(),
            remember: std::collections::HashMap::new(),
            allowed_by_key: std::collections::HashMap::new(),
            confirm_rule: None,
            context_line: String::new(),
            status: StatusLine::default(),
            // Priced only when the catalog knows the model (as
            // `wiring::priced`), so an uncatalogued model never shows $0.00
            // before the loop's first totals.
            totals: Totals {
                priced: govrun_provider::Catalog::bundled().get(&model).is_some(),
                free: govrun_provider::Catalog::bundled()
                    .get(&model)
                    .is_some_and(crate::wiring::free),
                // Until the loop's first totals carry the provider's own
                // model: the catalog entry as served on its own wire.
                effort_maps: govrun_provider::Catalog::bundled()
                    .get(&model)
                    .map_or(0, |m| {
                        crate::observer::effort_mask(&m.clone().on_wire(m.api))
                    }),
                model,
                ..Totals::default()
            },
            tool_calls: 0,
            repaired: 0,
            usage_missing: 0,
            recorded: 0,
            recorded_external: 0,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            input: String::new(),
            history: Vec::new(),
            history_pos: None,
            history_draft: None,
            history_prefix: String::new(),
            selected: None,
            fold_sel: false,
            copy_armed: false,
            folds_open: Vec::new(),
            scroll: 0,
            last_ctrl_c: None,
            ctrl_c_cut: false,
            hint: None,
            voice: crate::voice::VoiceUi::default(),
            ctrl_c_at: None,
            resolved: Vec::new(),
            decision: None,
            decisions: Vec::new(),
            egress: Vec::new(),
            mcp_pages: std::collections::HashMap::new(),
            shell_ran: false,
            model_round: 0,
            row_round: std::collections::HashMap::new(),
            shown_out: std::collections::HashMap::new(),
            results: std::collections::HashMap::new(),
            live_out: std::collections::HashMap::new(),
            keys_scroll: 0,
            ctx: None,
            fatal: None,
            drawer: false,
            drawer_focus: false,
            g_seed: None,
            drawer_pref: None,
            drawer_scroll: 0,
            keys_open: false,
            overlay_seed: None,
            grow_armed: false,
            picker: None,
            timeline: Vec::new(),
            tl_back: 0,
            tl_sel: None,
            tl_open: Vec::new(),
            rewound_to: None,
            gov_open: vec![Sec::Tools],
            answers_open: Vec::new(),
            gov_at: None,
            now_override: None,
            stamp_override: None,
            call_stamps: std::collections::HashMap::new(),
            ask_stamps: std::collections::HashMap::new(),
            resolved_stamps: Vec::new(),
            list: None,
            files_root: None,
            mru: Vec::new(),
            mru_loaded: false,
            cl_at: 0,
            cl_top: 0,
            cl_closed: false,
            cl_seen: String::new(),
            cl_moved: false,
            model_images: None,
            key_vars: None,
            key_card: None,
            deleg_card: None,
            decide_card: None,
            decision_pick: None,
            decide_held: None,
            decision_mode: None,
            decision_review: false,
            decision_review_counts: (0, 0),
            mention: None,
            chips: Vec::new(),
            attach_offer: None,
            attach_declined: None,
            ask_at: 0,
            forget_armed: None,
            memory_pending: false,
            team: None,
            jobs: None,
            mcp: None,
            mcp_remove_armed: None,
            search_keyless: false,
            drawer_detail: None,
            precedent: Vec::new(),
            plan_line: None,
            goal_tag: None,
            goal_line: None,
            schedule_tag: None,
            learn: Vec::new(),
            start_effort: String::new(),
            opening_note: None,
            auto_approve: false,
            audit_missing: 0,
            mouse_off: false,
            place: None,
            text_sel: None,
            last_press: None,
            header_face_frame: 0,
            wait_tick: 0,
            call_started: None,
            preparing: None,
            compacting: false,
            rate_limit: None,
            ask_guard: None,
            sched_turn: false,
            sensor: None,
            screens: 1,
            hits: RefCell::new(Hits::default()),
            steer: govrun_agent::SteerQueue::new(),
            queued: Vec::new(),
            dropped_rows: Vec::new(),
            steer_turn: None,
            steer_run: None,
            steer_unseen: false,
            limit_wait: None,
            children_waiting: Default::default(),
            reaction: None,
            reactions_fired: 0,
            reacted: std::collections::HashSet::new(),
            opened: Instant::now(),
            scroll_max: std::cell::Cell::new(None),
            block_shown: std::cell::Cell::new(false),
            scroll_seen: std::cell::Cell::new(None),
            scroll_grown: std::cell::Cell::new(0),
            reduced_motion: govrun_mascot::reduced_motion(),
            transcript_rows: true,
            transcript_auto: false,
            compaction_last: None,
            compaction_turn: 0,
            compact_inline: Vec::new(),
            user_decided: Vec::new(),
            turn_first_item: 0,
            compact_asked: false,
            notices: std::collections::VecDeque::new(),
            notices_said: 0,
            rate_dismissed: false,
            rule_tags: std::collections::HashMap::new(),
            version: 0,
            wrapped: RefCell::new(None),
        }
    }

    /// The transcript wrapped to `width`, from the cache while nothing
    /// changed and the width is the same.
    pub fn transcript(&self, width: usize) -> Vec<Line<'static>> {
        self.transcript_owned(width).0
    }

    /// [`PaneState::transcript`] with the item each line belongs to.
    pub fn transcript_owned(&self, width: usize) -> Wrapped {
        let lines = self.transcript_body(width);
        if self.running {
            self.patch_in_flight(lines, width)
        } else {
            lines
        }
    }

    /// The wrapped transcript without the moving parts, cached until an
    /// item, the selection or the width changes (never by the clock).
    fn transcript_body(&self, width: usize) -> Wrapped {
        let key = (width, self.version, self.items.len(), self.selected);
        if let Ok(c) = self.wrapped.try_borrow()
            && let Some((w, v, n, sel, lines)) = c.as_ref()
            && (*w, *v, *n, *sel) == key
        {
            return lines.clone();
        }
        let lines = transcript_lines(self, width, Pal(self.info.color));
        if let Ok(mut c) = self.wrapped.try_borrow_mut() {
            *c = Some((key.0, key.1, key.2, key.3, lines.clone()));
        }
        lines
    }

    /// A blank line after `lines` when they end with a question, so the
    /// live row under it keeps the turn's one blank line.
    fn gap_under_question(&self, lines: &mut Wrapped) {
        let last = lines.1.last().copied().flatten();
        if matches!(last.and_then(|n| self.items.get(n)), Some(Item::User(_))) {
            lines.0.push(Line::raw(""));
            lines.1.push(None);
        }
    }

    /// `lines` with the in-flight parts drawn at this tick: each running
    /// tool row takes the dots (the rest of the body is the cached one),
    /// and a model call before its first token adds the `thinking` line.
    fn patch_in_flight(&self, mut lines: Wrapped, width: usize) -> Wrapped {
        let p = Pal(self.info.color);
        let wait = WaitCtx::of(self, p);
        let w = width.max(10);
        let tree = if self.rows_now() {
            agent_tree(self)
        } else {
            AgentTree::default()
        };
        let mut done: Vec<usize> = Vec::new();
        for i in 0..lines.0.len() {
            let Some(n) = lines.1[i] else { continue };
            if n & FOLD_LINE != 0 || done.contains(&n) {
                continue;
            }
            let Some(Item::Tool(r)) = self.items.get(n) else {
                continue;
            };
            if r.verdict.is_some() || r.waiting {
                continue;
            }
            done.push(n);
            let text: String = lines.0[i]
                .spans
                .iter()
                .map(|x| x.content.as_ref())
                .collect();
            let indent = " ".repeat(text.len() - text.trim_start_matches(' ').len());
            let selected = !self.fold_sel && self.selected == Some(n);
            let mut line = if self.rows_now() {
                let cx = RowCx {
                    now: Some(wait.now),
                    reduced: self.reduced_motion,
                    calls: tree.kids.get(&n).map(Vec::len),
                };
                let tag = self.rule_tags.get(&r.call_id).copied();
                live_row_line(
                    r,
                    tag,
                    self.info.enforced,
                    selected,
                    w - indent.len(),
                    p,
                    cx,
                )
            } else {
                tool_line_at(
                    r,
                    self.info.enforced,
                    selected,
                    w - indent.len(),
                    p,
                    Some(wait),
                )
            };
            if !indent.is_empty() {
                line.spans.insert(0, Span::raw(indent));
            }
            lines.0[i] = line;
        }
        // The live row: the dots, the steps and the detail, while the
        // model is called, an ask waits, a sensor runs or results are read
        // (a running tool's own row carries its dots; streamed text is its
        // own sign).
        if let Some(live) = self.live_step(true)
            && (self.call_started.is_some()
                || self.preparing.is_some()
                || self.rate_limit.is_some()
                || live.ask
                || (live.step == Step::Perceive))
        {
            let mut live = live;
            live.detail = match &self.ask {
                // An ask has no time: its reason keeps the columns.
                Some(a) if live.ask => ask_detail(a, w.saturating_sub(5)),
                _ => fit(&live.detail, w.saturating_sub(5 + 26 + TIME_COLS)),
            };
            self.gap_under_question(&mut lines);
            lines.0.push(step_line(self, &live, Some(w), p));
            lines.1.push(None);
        } else if !self.rows_now()
            && let Some(r) = self.quiet_running_tool()
        {
            // The quiet transcript draws no tool rows, so a running tool
            // is this one live row (gone when the call settles).
            let live = LiveStep {
                step: Step::Act,
                detail: fit(&quiet_detail(r), w.saturating_sub(5 + 26 + TIME_COLS)),
                elapsed: r.started.map(|t| self.now().saturating_duration_since(t)),
                ask: false,
            };
            self.gap_under_question(&mut lines);
            lines.0.push(step_line(self, &live, Some(w), p));
            lines.1.push(None);
        }
        lines
    }

    /// The tool of this round that runs and has no row of its own in the
    /// quiet transcript (an ask, a `!` command or a denial keeps one).
    fn quiet_running_tool(&self) -> Option<&ToolRow> {
        if !self.running || self.ask.is_some() || self.call_started.is_some() {
            return None;
        }
        self.items
            .iter()
            .enumerate()
            .rev()
            .find_map(|(n, i)| match i {
                Item::Tool(r)
                    if r.verdict.is_none()
                        && !r.waiting
                        && self.row_round.get(&n) == Some(&self.model_round)
                        && !inline_when_quiet(self, r) =>
                {
                    Some(r)
                }
                _ => None,
            })
    }

    /// True when the cache holds the transcript for `width` (tests).
    pub fn transcript_cached(&self, width: usize) -> bool {
        self.wrapped
            .borrow()
            .as_ref()
            .is_some_and(|(w, v, n, sel, _)| {
                (*w, *v, *n, *sel) == (width, self.version, self.items.len(), self.selected)
            })
    }

    /// A turn starts with `text`.
    /// The welcome's dim line for a model small for tool use: pushed at
    /// most once per pane, whatever later calls ask.
    pub fn small_model_notice(&mut self, note: Option<&str>) {
        if let Some(n) = note
            && !self
                .items
                .iter()
                .any(|i| matches!(i, Item::Muted(m) if m == n))
        {
            self.items.push(Item::Muted(n.to_string()));
        }
    }

    pub fn begin_turn(&mut self, text: &str) {
        self.begin_turn_at(text, Instant::now());
    }

    /// The last user row becomes a muted line: a turn the harness sent
    /// itself (`/goal`), shown as `shown`, never as if the user typed it.
    pub fn mute_last_user(&mut self, shown: &str) {
        if let Some(i) = self.items.iter().rposition(|i| matches!(i, Item::User(_))) {
            self.items[i] = Item::Muted(govrun_tui::sanitize(shown));
            self.version += 1;
        }
    }

    /// [`PaneState::begin_turn`] at `now`.
    pub fn begin_turn_at(&mut self, text: &str, now: Instant) {
        self.turn_first_item = self.items.len();
        let number = self
            .rewound_to
            .take()
            .unwrap_or_else(|| self.timeline.last().map_or(self.turn, |t| t.number) + 1);
        self.timeline
            .push(crate::timeline::TurnTimeline::new(number, now));
        if self.timeline.len() > crate::timeline::KEEP_TURNS {
            self.timeline.remove(0);
        }
        self.tl_back = 0;
        self.tl_sel = None;
        self.tl_open.clear();
        self.leave_steps();
        self.version += 1;
        self.compaction_turn = 0;
        // The running turn counts from its start.
        self.turn = self.turn.max(number);
        self.items.push(Item::User(text.to_string()));
        self.running = true;
        self.state_word = "thinking".to_string();
        self.call_started = Some(now);
        self.clear_progress();
        self.status = StatusLine::default();
        self.scroll = 0;
        self.scroll_grown.set(0);
    }

    /// `/clear`: the transcript empties to one row and everything the old
    /// session owned (turn timelines, folds, asks answered, counters)
    /// starts over; the typed history, the settings and the mode stay.
    pub fn clear_session(&mut self, c: &crate::observer::Cleared) {
        self.reset_session(&c.session);
        let saved = match &c.receipt_error {
            None => "receipt saved".to_string(),
            Some(e) => format!("receipt not saved: {}", govrun_tui::sanitize(e)),
        };
        self.items.push(Item::Info(format!(
            "context cleared · {saved} · new session {}",
            crate::session::short_id(&c.session)
        )));
    }

    /// `/rewind`: the transcript goes back to before the user's message
    /// of the turn (its row and everything after it go), the turn
    /// timelines of that turn and later go, folds and selections there
    /// close, and one row says what happened.
    pub fn rewound(&mut self, r: &crate::observer::Rewound) {
        let cut = r.item.min(self.items.len());
        self.items.truncate(cut);
        self.timeline.retain(|t| t.number < r.to_turn);
        self.tl_back = 0;
        self.tl_sel = None;
        self.tl_open.clear();
        if self.selected.is_some_and(|i| i >= cut) {
            self.selected = None;
            self.fold_sel = false;
        }
        self.copy_armed = false;
        self.folds_open.retain(|i| *i < cut);
        self.row_round.retain(|i, _| *i < cut);
        self.dropped_rows.retain(|i| *i < cut);
        self.compact_inline.retain(|i| *i < cut);
        self.user_decided.retain(|i| *i < cut);
        self.scroll = 0;
        self.scroll_grown.set(0);
        self.scroll_max.set(None);
        self.scroll_seen.set(None);
        self.turn = r.to_turn.saturating_sub(1);
        self.rewound_to = Some(r.to_turn);
        self.version += 1;
        self.items.push(Item::Info(crate::rewind::rewound_line(r)));
    }

    /// `/cd`: the old session ended and a new one began in another folder;
    /// the pane starts over there, as on `/clear` (a pinned drawer stays).
    pub fn moved_session(&mut self, m: &crate::observer::Moved) {
        self.reset_session(&m.cleared.session);
        self.files_root = Some(m.workspace.clone());
        self.load_history();
        self.info.brief = m.workspace.join(crate::wiring::BRIEF_PATH).exists();
        // The place row reads the new folder at its next refresh.
        self.place = None;
        let saved = match &m.cleared.receipt_error {
            None => "receipt saved".to_string(),
            Some(e) => format!("receipt not saved: {}", govrun_tui::sanitize(e)),
        };
        self.items.push(Item::Info(format!(
            "moved to {} · the last session ended · {saved} · new session {}",
            govrun_tui::sanitize(&m.workspace.display().to_string()),
            crate::session::short_id(&m.cleared.session)
        )));
    }

    /// What a new session in this pane starts from (`/clear`, `/cd`).
    fn reset_session(&mut self, session: &str) {
        self.version += 1;
        self.info.session = session.to_string();
        self.items.clear();
        self.turn = 0;
        self.state_word = "ready".to_string();
        self.running = false;
        self.status = StatusLine::default();
        self.tool_calls = 0;
        self.repaired = 0;
        self.recorded = 0;
        self.recorded_external = 0;
        self.egress.clear();
        self.shell_ran = false;
        self.input_tokens = 0;
        self.output_tokens = 0;
        self.cache_read_tokens = 0;
        self.cache_write_tokens = 0;
        self.selected = None;
        self.fold_sel = false;
        self.copy_armed = false;
        self.folds_open.clear();
        self.scroll = 0;
        self.scroll_grown.set(0);
        self.scroll_max.set(None);
        self.scroll_seen.set(None);
        self.resolved.clear();
        self.resolved_stamps.clear();
        self.answers_open.clear();
        self.remember.clear();
        self.allowed_by_key.clear();
        self.model_round = 0;
        self.row_round.clear();
        self.shown_out.clear();
        self.results.clear();
        self.live_out.clear();
        self.compaction_last = None;
        self.compaction_turn = 0;
        self.compact_inline.clear();
        self.user_decided.clear();
        self.turn_first_item = 0;
        self.ctx = None;
        self.timeline.clear();
        self.tl_back = 0;
        self.tl_sel = None;
        self.tl_open.clear();
        self.rewound_to = None;
        // A pinned drawer stays open over the new session, at its top.
        self.gov_at = self.drawer.then_some(Stop::Header(Sec::Tools));
        self.drawer_scroll = 0;
        self.drawer_detail = None;
        self.call_stamps.clear();
        self.ask_stamps.clear();
        self.precedent.clear();
        self.plan_line = None;
        self.learn.clear();
        self.queued.clear();
        self.dropped_rows.clear();
        self.call_started = None;
        self.clear_progress();
        self.sensor = None;
        self.opening_note = None;
        self.start_effort = String::new();
        self.reaction = None;
    }

    /// A command the user typed as `!<command>` starts running outside a
    /// turn: the typed line shows, the tool row follows from the loop.
    pub fn begin_run(&mut self, command: &str) {
        self.version += 1;
        self.items
            .push(Item::User(govrun_tui::sanitize(&format!("!{command}"))));
        self.running = true;
        self.state_word = "running bash".to_string();
        self.scroll = 0;
        self.scroll_grown.set(0);
    }

    /// Lines still queued when a turn or a run ended normally: plain lines
    /// at the front start the next turn; a `!<command>` at the front runs
    /// next. What follows goes back in the queue, taken at the next step.
    fn next_from_queue(&mut self, left: Vec<String>) {
        let mut left = left.into_iter();
        let Some(first) = left.next() else {
            return;
        };
        let mut rest: Vec<String> = Vec::new();
        if let Some(command) = govrun_agent::user_run::run_command(&first) {
            self.steer_run = Some(command.to_string());
            rest.extend(left);
        } else {
            let mut plain = vec![first];
            for line in left.by_ref() {
                if govrun_agent::user_run::run_command(&line).is_some() {
                    rest.push(line);
                    break;
                }
                plain.push(line);
            }
            rest.extend(left);
            self.steer_turn = Some(plain.join("\n"));
        }
        for line in rest {
            if self.steer.push(&line) {
                self.queued.push(line);
            }
        }
    }

    /// Applies one event from the loop.
    pub fn apply(&mut self, e: PaneEvent) {
        self.apply_at(e, Instant::now());
    }

    /// The clock the drawer reads.
    pub fn now(&self) -> Instant {
        self.now_override.unwrap_or_else(Instant::now)
    }

    /// The wall-clock time a governance row is stamped with: `HH:MM`.
    pub fn stamp(&self) -> String {
        self.stamp_override
            .clone()
            .unwrap_or_else(|| chrono::Local::now().format("%H:%M").to_string())
    }

    /// A call's stamp, else empty.
    /// One more call reached `host:port` (`named`: only named in it):
    /// its row moves last with its count; a local one is marked so.
    pub(crate) fn egress_seen(&mut self, host: &str, port: u16, named: bool) {
        let host = govrun_tui::sanitize(host);
        let local = govrun_core::config::is_local_host(&host);
        let count = match self.egress.iter().position(|r| {
            r.host == host && r.port == port && (r.named == named || (local && r.local))
        }) {
            Some(i) => self.egress.remove(i).count.saturating_add(1),
            None => 1,
        };
        if self.egress.len() >= EGRESS_KEPT {
            self.egress.remove(0);
        }
        self.egress.push(EgressRow {
            host,
            port,
            named,
            count,
            local,
        });
    }

    pub fn call_stamp(&self, call_id: &str) -> &str {
        self.call_stamps.get(call_id).map_or("", String::as_str)
    }

    /// The timeline the drawer shows and, while browsing, `(n, of)`.
    pub fn shown_turn(&self) -> Option<(&crate::timeline::TurnTimeline, Option<(usize, usize)>)> {
        let n = self.timeline.len();
        let back = self.tl_back.min(n.checked_sub(1)?);
        let at = n - 1 - back;
        Some((&self.timeline[at], (back > 0).then_some((at + 1, n))))
    }

    /// Shows `a`, or queues it behind the ask on screen.
    /// True when the ask `id` is shown or waits behind the shown one.
    pub fn holds_ask(&self, id: &str) -> bool {
        self.ask.iter().any(|x| x.ask_id == id)
            || self.asks_waiting.iter().any(|(_, x)| x.ask_id == id)
    }

    fn push_ask(&mut self, a: AskView) {
        let seen = self.holds_ask(&a.ask_id);
        if seen {
            return;
        }
        let at = self.stamp();
        self.ask_stamps.entry(a.ask_id.clone()).or_insert(at);
        let owner = if a.ask_id.starts_with("plan-gate-") {
            "plan".to_string()
        } else if a.tool == "gc" {
            "gc".to_string()
        } else {
            owner_of(&a.tool).to_string()
        };
        // The call it pauses: the latest unfinished row of that tool no
        // other ask holds.
        let bound: Vec<&str> = self
            .ask_tag
            .iter()
            .chain(self.asks_waiting.iter().map(|(t, _)| t))
            .filter_map(|t| t.call.as_deref())
            .collect();
        let call = self.items.iter().rev().find_map(|i| match i {
            Item::Tool(r)
                if r.verdict.is_none()
                    && r.tool == a.tool
                    && !bound.contains(&r.call_id.as_str()) =>
            {
                Some(r.call_id.clone())
            }
            _ => None,
        });
        // The row names what the ask names (the command, not the shape).
        if let Some(id) = &call
            && let Some(Item::Tool(r)) = self
                .items
                .iter_mut()
                .rev()
                .find(|i| matches!(i, Item::Tool(r) if r.call_id == *id))
        {
            r.asked = true;
            r.scored = a.decision.is_some();
            r.waiting = true;
            if !a.subject.trim().is_empty() && !govrun_agent::question::is_question(&a) {
                r.subject = a.subject.clone();
            }
        }
        let tag = AskTag { owner, call };
        // The ask is seen: the keys overlay and the model picker (a
        // selection only, nothing unsaved) close over it.
        if self.keys_open || self.picker.is_some() {
            self.ask_guard = Some(self.now() + ASK_GUARD);
        }
        // No key answers it by accident: `goal met?` and an ask a
        // scheduled turn raised while nobody may be watching. An ask that
        // follows the user's own line takes its answer at once (a draft in
        // the input already keeps Enter and the letters from answering).
        if a.ask_id == crate::goal::GOAL_ASK || self.sched_turn {
            self.ask_guard = Some(self.now() + ASK_GUARD);
        }
        // `what is missing?` follows your own `n`: it takes Enter or Esc
        // at once (it answers nothing; it only skips or keeps your line).
        if a.ask_id == crate::goal::MISSING_ASK {
            self.ask_guard = None;
        }
        self.keys_open = false;
        self.overlay_seed = None;
        self.picker = None;
        self.open_sec(Sec::Inbox);
        if self.ask.is_none() {
            self.ask_at = default_at(&a);
            self.ask = Some(a);
            self.ask_tag = Some(tag);
            self.state_word = "waiting for you".to_string();
        } else {
            self.asks_waiting.push_back((tag, a));
        }
    }

    /// Removes the asks `gone` picks; the next waiting one takes the screen.
    /// Returns how many went.
    pub fn drop_asks(&mut self, gone: impl Fn(&AskTag, &AskView) -> bool) -> usize {
        let before = self.asks_waiting.len();
        self.asks_waiting.retain(|(t, a)| !gone(t, a));
        let mut n = before - self.asks_waiting.len();
        let current = match (&self.ask_tag, &self.ask) {
            (Some(t), Some(a)) => gone(t, a),
            (None, Some(a)) => gone(
                &AskTag {
                    owner: "root".into(),
                    call: None,
                },
                a,
            ),
            _ => false,
        };
        if current {
            n += 1;
            self.ask = None;
            self.ask_tag = None;
        }
        if self.ask.is_none()
            && let Some((t, a)) = self.asks_waiting.pop_front()
        {
            self.ask_at = default_at(&a);
            self.ask = Some(a);
            self.ask_tag = Some(t);
            self.state_word = "waiting for you".to_string();
        }
        if n > 0 {
            // A row whose ask went (answered, expired or closed) runs on.
            let open: Vec<String> = self
                .ask_tag
                .iter()
                .chain(self.asks_waiting.iter().map(|(t, _)| t))
                .filter_map(|t| t.call.clone())
                .collect();
            for i in &mut self.items {
                if let Item::Tool(r) = i
                    && r.waiting
                    && !open.contains(&r.call_id)
                {
                    r.waiting = false;
                }
            }
        }
        n
    }

    /// Removes the ask `ask_id` (answered or expired).
    pub fn drop_ask(&mut self, ask_id: &str) -> usize {
        self.drop_asks(|_, a| a.ask_id == ask_id)
    }

    /// Something is in flight: a model call before its first token, or a
    /// tool call that is not waiting on an ask.
    pub fn in_flight(&self) -> bool {
        self.running
            && (self.call_started.is_some()
                || self.preparing.is_some()
                || self.compacting
                || self.rate_limit.is_some()
                || self.sensor.is_some()
                || self
                    .items
                    .iter()
                    .any(|i| matches!(i, Item::Tool(r) if r.verdict.is_none() && !r.waiting)))
    }

    /// The loop moves [`PaneState::wait_tick`] and redraws on the app tick
    /// only while this holds: something in flight (or a reaction playing)
    /// and the dots not still (`GOVRUN_MASCOT=off` or `still`). Idle, the
    /// loop moves only [`PaneState::idle_tick`]: the rest frame, and the
    /// blink frame for one tick every six seconds.
    pub fn wants_tick(&self) -> bool {
        (self.in_flight() || self.reaction_live() || self.team_running())
            && self.info.animate
            && !self.reduced_motion
    }

    /// A member of this session's team is running: the agents strip's
    /// faces move on the same tick (at [`crate::strip::FACE_EVERY`] when
    /// nothing else moves).
    pub fn team_running(&self) -> bool {
        self.team.as_ref().is_some_and(|t| {
            t.0.any_running()
                || t.0.members().iter().any(|m| {
                    // A child's done face plays its two seconds, then rests.
                    m.status == govrun_team::Status::Done
                        && m.finished
                            .is_some_and(|f| f.elapsed().is_ok_and(|e| e < REACT_DONE))
                })
        })
    }

    /// The tick the dots draw at for app tick `app_tick`: every tick,
    /// except while an ask waits, when it moves at 2 Hz (every
    /// [`ASK_TICK_EVERY`] ticks of the 12 Hz clock), so the loop redraws
    /// less while nothing but the user can move.
    pub fn live_tick(&self, app_tick: u32) -> u32 {
        if self.ask.is_some() {
            app_tick - app_tick % ASK_TICK_EVERY
        } else if !self.in_flight() && !self.reaction_live() {
            // Only the strip's faces move: one step per scan frame.
            app_tick - app_tick % crate::strip::FACE_EVERY
        } else {
            app_tick
        }
    }

    /// The offset from the bottom a frame of `total` rows `width` wide
    /// shows. A reader scrolled up (`scroll > 0`) keeps the same text on
    /// screen as rows arrive below: the rows added since the last frame
    /// are added to the offset (clamped to `max`). At the bottom it keeps
    /// following.
    pub fn view_scroll(&self, width: usize, total: usize, max: usize) -> usize {
        let mut grown = self.scroll_grown.get();
        if self.scroll + grown == 0 {
            grown = 0;
        } else if let Some((w, before)) = self.scroll_seen.get()
            && w == width
            && total > before
        {
            grown += total - before;
        }
        self.scroll_seen.set(Some((width, total)));
        let offset = (self.scroll + grown).min(max);
        self.scroll_grown.set(offset.saturating_sub(self.scroll));
        offset
    }

    /// The offset from the bottom, with rows that arrived under the reader.
    pub fn scroll_offset(&self) -> usize {
        self.scroll + self.scroll_grown.get()
    }

    /// Folds the rows that arrived under the reader into `scroll` before a
    /// key or click moves it.
    fn fold_scroll(&mut self) {
        self.scroll += self.scroll_grown.take();
    }

    /// `scroll` no further than the last frame allowed.
    fn clamp_scroll(&mut self) {
        if let Some(max) = self.scroll_max.get() {
            self.scroll = self.scroll.min(max);
        }
    }

    /// Queued lines a stopped turn never took: back in the input, in front
    /// of anything typed since.
    fn put_back(&mut self, lines: &[String]) {
        if lines.is_empty() {
            return;
        }
        let queued = lines.join("\n");
        if self.input.is_empty() {
            self.input = queued;
            self.hint = Some("queued lines back in the input".to_string());
        } else {
            self.input = format!("{queued}\n{}", self.input);
            self.hint = Some("queued lines back in the input, before your text".to_string());
        }
    }

    /// Plays `state` for `hold` as the reaction to the event `id`, once.
    /// A done face never covers a block still held or an alert still
    /// playing.
    fn react(&mut self, id: String, state: WardenState, hold: Duration, now: Instant) {
        if state == WardenState::Done && (self.blocked_held() || self.reaction_live()) {
            return;
        }
        if now < self.opened || !self.reacted.insert(id) {
            return;
        }
        self.reactions_fired += 1;
        self.reaction = Some(Reaction {
            state,
            start: now,
            hold,
        });
    }

    /// A block's face is held: it stays until the next key.
    pub fn blocked_held(&self) -> bool {
        self.reaction
            .is_some_and(|r| r.state == WardenState::Blocked)
    }

    /// A reaction is on screen.
    pub fn reaction_live(&self) -> bool {
        self.reaction.is_some_and(|r| {
            let age = self.now().saturating_duration_since(r.start);
            age < r.hold || (r.state == WardenState::Ask && self.ask.is_some())
        })
    }

    /// What the face shows without a reaction: waiting on the model, a
    /// sensor, a tool, or idle.
    fn warden_base(&self) -> WardenState {
        // The pose follows the step: perceive scans, think looks up and
        // holds, act looks down at the work.
        if !self.running {
            return WardenState::Idle;
        }
        self.live_step(false)
            .map_or(WardenState::Idle, |l| l.step.pose())
    }

    /// The face's state and tick now: a reaction while it plays (an ask's
    /// held until answered, a block's until the next key), then the
    /// running or idle state. Still (or reduced motion): the first frame.
    pub fn warden(&self) -> (WardenState, u32) {
        let moving = self.info.animate && !self.reduced_motion;
        let tick = if moving { self.wait_tick } else { 0 };
        if let Some(r) = self.reaction {
            let age = self.now().saturating_duration_since(r.start);
            // Done only while nothing waits.
            if age < r.hold && !(r.state == WardenState::Done && self.ask.is_some()) {
                return (r.state, tick);
            }
            if r.state == WardenState::Ask && self.ask.is_some() {
                return (WardenState::Ask, 0);
            }
        }
        if self.ask.is_some() {
            return (WardenState::Ask, 0);
        }
        if self.blocked_held() {
            return (WardenState::Blocked, 0);
        }
        (self.warden_base(), tick)
    }

    /// The face as five cells: glyphs in this pane's colour mode, ASCII
    /// without colour.
    pub fn warden_spans(&self, p: Pal) -> Vec<Span<'static>> {
        let (state, tick) = self.warden();
        let mode = if p.0 && !govrun_tui::ascii_terminal() {
            self.info.mascot_mode
        } else {
            govrun_mascot::ColorMode::None
        };
        let frame = govrun_mascot::strip(state, govrun_tui::warden_tick(state, tick), mode);
        ansi_spans(frame.rows.first().map(String::as_str).unwrap_or(""))
    }

    /// The tail of the thinking line during one model call: `thinking`
    /// with the time, and, every [`TAIL_EVERY`] of the call, the gate's
    /// line then the harness's for [`TAIL_HOLD`] each, live values only.
    /// An ask pending shows the ask instead.
    pub fn thinking_tail(&self) -> (String, Option<Duration>) {
        if let Some(a) = &self.ask {
            return (ask_detail(a, usize::MAX), None);
        }
        if let Some(l) = &self.limit_wait {
            return (govrun_tui::sanitize(l), None);
        }
        if let Some(l) = self.rate_limit_line() {
            return (l, None);
        }
        let Some(t) = self.call_started else {
            return ("thinking".to_string(), None);
        };
        let elapsed = self.now().saturating_duration_since(t);
        let cycle = TAIL_EVERY + 2 * TAIL_HOLD;
        let phase = elapsed.as_secs() % cycle.as_secs();
        if phase < TAIL_EVERY.as_secs() {
            ("thinking".to_string(), Some(elapsed))
        } else if phase < (TAIL_EVERY + TAIL_HOLD).as_secs() {
            let mode = if self.info.enforced {
                "enforce"
            } else {
                "observe"
            };
            (
                format!(
                    "{} gate: {mode} · {} recorded",
                    govrun_tui::PRODUCT,
                    self.recorded
                ),
                None,
            )
        } else {
            (
                format!(
                    "{} · {} blocked · {} so far",
                    govrun_tui::brand::HARNESS_NAME,
                    blocked_calls(self),
                    spend_text(self)
                ),
                None,
            )
        }
    }

    /// How the dots draw here: this pane's colour and glyphs, still unless
    /// the bot animates.
    pub fn wait_style(&self, p: Pal) -> crate::waiting::WaitStyle {
        crate::waiting::WaitStyle {
            color: p.0,
            ascii: govrun_tui::ascii_terminal(),
            still: !self.info.animate,
        }
    }

    /// The word for the live step (after the face on the status line,
    /// after the dots on the transcript's wait line):
    /// `thinking` during a model call, else the loop's state word.
    pub fn wait_word(&self) -> String {
        if let Some(l) = &self.limit_wait {
            govrun_tui::sanitize(l)
        } else if let Some(l) = self.rate_limit_line() {
            l
        } else if self.compacting {
            "compacting context".to_string()
        } else if let Some((tool, _)) = &self.preparing {
            format!("preparing {tool}")
        } else if self.call_started.is_some() {
            "thinking".to_string()
        } else if let Some((cmd, t)) = &self.sensor {
            let elapsed = self.now().saturating_duration_since(*t);
            format!(
                "checking · {} · {:.1} s",
                fit(cmd, SENSOR_COLS),
                elapsed.as_secs_f64()
            )
        } else {
            self.state_word.clone()
        }
    }

    /// The step of the agent loop the pane is in, with its detail: `None`
    /// when idle (`ready`, `failed`, `waiting for you` after a turn). With
    /// `tail`, a model call's detail rotates the brand facts
    /// ([`PaneState::thinking_tail`]); without, it reads `thinking`.
    pub fn live_step(&self, tail: bool) -> Option<LiveStep> {
        let now = self.now();
        if let Some(a) = &self.ask {
            return Some(LiveStep {
                step: Step::Act,
                detail: ask_detail(a, usize::MAX),
                elapsed: None,
                ask: true,
            });
        }
        if !self.running {
            return None;
        }
        let live = |step: Step, detail: String, elapsed: Option<Duration>| {
            Some(LiveStep {
                step,
                detail,
                elapsed,
                ask: false,
            })
        };
        if let Some(l) = &self.limit_wait {
            return live(Step::Think, govrun_tui::sanitize(l), None);
        }
        if let Some(l) = self.rate_limit_line() {
            return live(Step::Think, l, None);
        }
        if self.compacting {
            return live(Step::Perceive, "compacting context".to_string(), None);
        }
        if let Some((tool, t)) = &self.preparing {
            let elapsed = now.saturating_duration_since(*t);
            return live(Step::Think, format!("preparing {tool}"), Some(elapsed));
        }
        if let Some(t) = self.call_started {
            let elapsed = now.saturating_duration_since(t);
            return if tail {
                let (word, e) = self.thinking_tail();
                live(Step::Think, word, e)
            } else {
                live(Step::Think, "thinking".to_string(), Some(elapsed))
            };
        }
        if self.sensor.is_some() {
            return live(Step::Perceive, self.wait_word(), None);
        }
        // A tool of this round (a verdict-less row of an earlier, stopped
        // round is not running).
        let running = self
            .items
            .iter()
            .enumerate()
            .rev()
            .find_map(|(n, i)| match i {
                Item::Tool(r)
                    if r.verdict.is_none()
                        && !r.waiting
                        && self.row_round.get(&n) == Some(&self.model_round) =>
                {
                    Some(r)
                }
                _ => None,
            });
        if let Some(r) = running {
            let tool = govrun_tui::sanitize(&r.tool);
            let label = tool_label(&r.tool);
            let (subject, _) = tool_subject(r);
            let by_you = self
                .items
                .iter()
                .rev()
                .find_map(|i| match i {
                    Item::User(t) => Some(t.starts_with('!')),
                    _ => None,
                })
                .unwrap_or(false);
            let detail = if by_you {
                format!("running {subject} · by you")
            } else if matches!(base_tool(&tool), "write" | "edit" | "patch") {
                format!("writing {subject}")
            } else if subject.is_empty() && mcp_parts(&r.tool).is_some() {
                format!("running {label}")
            } else {
                format!("running {label} · {subject}")
            };
            return live(Step::Act, detail, None);
        }
        // The model's answer streaming: still the model call.
        if self.state_word == "writing" {
            return live(Step::Think, "writing".to_string(), None);
        }
        if self.state_word.starts_with("compacting") {
            return live(Step::Perceive, "compacting context".to_string(), None);
        }
        // Tool results returned and not yet sent: the settled rows at the
        // end of the transcript.
        let n = self
            .items
            .iter()
            .rev()
            .take_while(|i| matches!(i, Item::Tool(_) | Item::Note(..)))
            .filter(|i| matches!(i, Item::Tool(r) if r.verdict.is_some()))
            .count();
        let detail = match n {
            0 => "reading brief".to_string(),
            1 => "reading 1 tool result".to_string(),
            n => format!("reading {n} tool results"),
        };
        live(Step::Perceive, detail, None)
    }

    /// The tick the idle face shows at app tick `app`: the blink tick (one
    /// in [`govrun_mascot::BLINK_EVERY`]) itself, else 0, so an idle pane
    /// redraws twice in six seconds; 0 when still or with reduced motion.
    pub fn idle_tick(&self, app: u32) -> u32 {
        let every = govrun_mascot::BLINK_EVERY;
        if self.info.animate && !self.reduced_motion && app % every == every - 1 {
            app
        } else {
            0
        }
    }

    /// Asks open now, on screen and waiting.
    pub fn asks_open(&self) -> usize {
        usize::from(self.ask.is_some()) + self.asks_waiting.len()
    }

    /// Forgets the origins of asks no longer on screen or waiting.
    pub fn prune_remember(&mut self) {
        if self.remember.is_empty() {
            return;
        }
        let live: Vec<String> = self
            .ask
            .iter()
            .chain(self.asks_waiting.iter().map(|(_, a)| a))
            .map(|a| a.ask_id.clone())
            .collect();
        self.remember.retain(|k, _| live.contains(k));
    }

    /// Drops the asks of team members that have finished.
    pub fn prune_finished_asks(&mut self) {
        let Some(team) = &self.team else { return };
        if self.ask.is_none() {
            return;
        }
        use govrun_team::Status;
        let done: Vec<String> = team
            .0
            .members()
            .into_iter()
            .filter(|m| {
                matches!(
                    m.status,
                    Status::Done | Status::Failed | Status::Stopped | Status::OverBudget
                )
            })
            .map(|m| m.name)
            .collect();
        if !done.is_empty() {
            self.drop_asks(|t, _| done.contains(&t.owner));
        }
    }

    /// Applies one event that arrived at `now`.
    pub fn apply_at(&mut self, e: PaneEvent, now: Instant) {
        // A behaviour rule's id after a call's verdict (`asked ·
        // test-tamper`): kept beside the row, the verdict word alone in it.
        let e = match e {
            PaneEvent::ToolFinished {
                call,
                summary,
                verdict,
            } => {
                let (base, tag) = govrun_govern::behaviour::split_tag(&verdict);
                let verdict = match tag {
                    Some(t) => {
                        self.rule_tags.insert(call.call_id.clone(), t);
                        base.to_string()
                    }
                    None => verdict,
                };
                PaneEvent::ToolFinished {
                    call,
                    summary,
                    verdict,
                }
            }
            e => e,
        };
        if let Some(tl) = self.timeline.last_mut() {
            match &e {
                PaneEvent::Text(_) => tl.on_text(now),
                PaneEvent::ToolStarted(v) => tl.on_tool_started(v, now),
                PaneEvent::ToolFinished {
                    call,
                    summary,
                    verdict,
                } => tl.on_tool_finished(call, summary, verdict, now),
                PaneEvent::Status(_) => tl.on_model_done(now),
                PaneEvent::Ask(a) => tl.on_ask(a),
                PaneEvent::Note(NoteKind::Compaction, t) if strategist_change(t) == Some(true) => {
                    tl.on_note(t, now)
                }
                PaneEvent::TurnDone { .. } | PaneEvent::Fatal(_) => tl.finish(now),
                _ => {}
            }
        }
        self.version += 1;
        // The small Guardian reacts once to each recorded alert.
        match &e {
            PaneEvent::Ask(a) => self.react(
                format!("ask:{}", a.ask_id),
                WardenState::Ask,
                REACT_ASK,
                now,
            ),
            PaneEvent::ToolFinished { call, verdict, .. } if verdict == "blocked" => self.react(
                format!("block:{}", call.call_id),
                WardenState::Blocked,
                REACT_BLOCKED,
                now,
            ),
            PaneEvent::Note(NoteKind::Flag, t) => self.react(
                format!("flag:{}:{t}", self.items.len()),
                WardenState::Flagged,
                REACT_FLAGGED,
                now,
            ),
            // The turn ended: the done face, then idle (an ask still
            // waiting shows first).
            PaneEvent::TurnDone { .. } => self.react(
                format!("done:{}", self.items.len()),
                WardenState::Done,
                REACT_DONE,
                now,
            ),
            _ => {}
        }
        match e {
            PaneEvent::Text(s) => {
                if self.running {
                    self.state_word = "writing".to_string();
                }
                // The first token ends the `thinking` line.
                self.call_started = None;
                self.preparing = None;
                self.rate_limit = None;
                match self.items.last_mut() {
                    Some(Item::Assistant(t)) => t.push_str(&s),
                    _ => self.items.push(Item::Assistant(s)),
                }
            }
            PaneEvent::ToolLive { call_id, line } => self.set_live_line(&call_id, &line, now),
            PaneEvent::ToolStarted(v) => {
                self.tool_calls += 1;
                let at = self.stamp();
                self.call_stamps.entry(v.call_id.clone()).or_insert(at);
                // The tool name comes from the model: no control bytes.
                self.state_word = format!("running {}", tool_label(&v.tool));
                self.row_round.insert(self.items.len(), self.model_round);
                if let Some(t) = v.shown.as_deref().filter(|t| !t.trim().is_empty()) {
                    self.shown_out.insert(v.call_id.clone(), t.to_string());
                }
                self.items.push(Item::Tool(ToolRow {
                    call_id: v.call_id,
                    tool: v.tool,
                    summary: v.summary,
                    verdict: None,
                    outcome: String::new(),
                    expanded: false,
                    bytes: 0,
                    subject: String::new(),
                    asked: false,
                    scored: false,
                    waiting: false,
                    started: Some(now),
                    took: None,
                    change: None,
                    image: false,
                }));
                // The model's call ended in a tool call.
                self.call_started = None;
                self.preparing = None;
                self.rate_limit = None;
                // A stale offset (left while the transcript still fit)
                // is clamped, so the new row shows; a reader scrolled up
                // stays where they are.
                self.clamp_scroll();
            }
            PaneEvent::ToolFinished {
                call,
                summary,
                verdict,
            } => {
                // One rule with the audit: every call that reached the gate
                // counts, an errored one too; a call that never ran counts
                // only when its ask was closed (an interrupt answers it no).
                let asked =
                    self.items.iter().rev().any(
                        |i| matches!(i, Item::Tool(r) if r.call_id == call.call_id && r.asked),
                    );
                if !matches!(verdict.as_str(), "not run" | "blocked")
                    && call.tool.rsplit(" · ").next() == Some("bash")
                {
                    self.shell_ran = true;
                }
                // A local page a call named (`browser_navigate` to
                // `http://127.0.0.1:8766/`): listed as local, display only.
                // The same MCP server's later calls that name no page act
                // on that one (a browser's clicks and snapshots) and count
                // on its row.
                if !matches!(verdict.as_str(), "not run" | "blocked") {
                    let named = local_dests(&call.subject);
                    let server = mcp_parts(&call.tool).map(|(s, _)| s);
                    // A call naming any other address moves the page off.
                    if let Some(server) = &server
                        && call.subject.contains("://")
                    {
                        match named.last() {
                            Some(last) => self.mcp_pages.insert(server.clone(), last.clone()),
                            None => self.mcp_pages.remove(server),
                        };
                    }
                    if !call.subject.contains("://")
                        && let Some((host, port)) =
                            server.as_ref().and_then(|s| self.mcp_pages.get(s).cloned())
                    {
                        self.egress_seen(&host, port, true);
                    }
                    for (host, port) in named {
                        self.egress_seen(&host, port, true);
                    }
                }
                if verdict != "not run" || asked {
                    self.recorded += 1;
                    if mcp_parts(&call.tool).is_some() {
                        self.recorded_external += 1;
                    }
                }
                // A call that needs a look opens TOOL CALLS in the drawer.
                if matches!(verdict.as_str(), "blocked" | "error") || verdict.starts_with("would") {
                    self.open_sec(Sec::Tools);
                }
                let owner = owner_of(&call.tool).to_string();
                let id = call.call_id.clone();
                let row = self.items.iter_mut().rev().find_map(|i| match i {
                    Item::Tool(r) if r.call_id == call.call_id => Some(r),
                    _ => None,
                });
                // A row the gate stopped without an ask names the call the
                // way an asked row does (`bash · ls -la`, not the shape).
                let named = verdict == "blocked" || verdict.starts_with("would");
                let subject = if named {
                    call.subject.clone()
                } else {
                    String::new()
                };
                self.live_out.remove(&call.call_id);
                if let Some(line) = call.result.as_ref().filter(|l| !l.trim().is_empty()) {
                    self.results.insert(call.call_id.clone(), line.clone());
                }
                match row {
                    Some(r) => {
                        r.verdict = Some(verdict);
                        r.took = r.started.map(|t| now.saturating_duration_since(t));
                        r.outcome = summary;
                        r.bytes = call.bytes_returned;
                        r.change = call.change.clone();
                        r.image = call.image;
                        if !call.summary.is_empty() {
                            r.summary = call.summary;
                        }
                        if r.subject.trim().is_empty() {
                            r.subject = subject;
                        }
                    }
                    None => {
                        let at = self.stamp();
                        self.call_stamps.entry(call.call_id.clone()).or_insert(at);
                        self.row_round.insert(self.items.len(), self.model_round);
                        self.items.push(Item::Tool(ToolRow {
                            call_id: call.call_id,
                            tool: call.tool,
                            summary: call.summary,
                            verdict: Some(verdict),
                            outcome: summary,
                            expanded: false,
                            bytes: call.bytes_returned,
                            subject,
                            asked: false,
                            scored: false,
                            image: call.image,
                            waiting: false,
                            started: None,
                            took: None,
                            change: call.change,
                        }));
                    }
                }
                self.drop_asks(|t, _| match &t.call {
                    Some(c) => *c == id,
                    None => t.owner == owner,
                });
                if self.running && self.ask.is_none() {
                    self.state_word = "thinking".to_string();
                }
                self.settle_selection();
            }
            // A subagent's totals: never the session's. The agents strip
            // reads them from the team; `main` keeps the session's own.
            PaneEvent::Status(s) if s.from_child => {
                self.model_round += 1;
            }
            PaneEvent::Status(s) => {
                self.model_round += 1;
                self.repaired = self.repaired.max(s.repaired);
                self.turn = s.turn;
                // The agent's number as it gave it, never the pane's own:
                // once a call measured the context, a smaller estimate does
                // not replace it (only a compaction or a new session clears
                // it); the in-flight estimate of the next call, never below
                // the measurement, does (`~N` while the call runs).
                let below = matches!(self.ctx, Some((n, false)) if s.context_tokens < n);
                if (s.context_tokens > 0 || s.context_estimated) && !(s.context_estimated && below)
                {
                    self.ctx = Some((s.context_tokens, s.context_estimated));
                }
                if !s.model.is_empty() {
                    self.totals.model = s.model.clone();
                }
                // A measured line closes the call; an estimate never opens
                // one (only [`PaneEvent::CallStarted`] does), so an endpoint
                // that reports no usage leaves no stale `thinking`.
                if !s.context_estimated {
                    self.call_started = None;
                    // The call ended: no wait or call being written
                    // outlives it.
                    self.preparing = None;
                    self.rate_limit = None;
                }
                self.status = s;
                // The decision slot is the harness's: every status carries it.
                self.status.decision = self.decision.clone();
            }
            PaneEvent::Context(l) => self.context_line = l,
            PaneEvent::Egress { host, port, named } => {
                self.egress_seen(&host, port, named);
            }
            PaneEvent::Ask(a) => self.push_ask(a),
            // An automatic compaction's note becomes its card (`auto ·`).
            PaneEvent::Note(NoteKind::Compaction, t)
                if t.starts_with("auto · context: compacted") =>
            {
                self.items.push(Item::Card(shown(&t), Vec::new()));
            }
            // The loop's note for a stopped turn reads `turn stopped by
            // you`, once.
            PaneEvent::Note(NoteKind::Error, t) if is_interrupted_note(&t) => {
                let seen = matches!(self.items.last(), Some(Item::Note(NoteKind::Error, x)) if x == INTERRUPTED);
                if !seen {
                    self.items
                        .push(Item::Note(NoteKind::Error, INTERRUPTED.to_string()));
                }
            }
            // A compaction note in a turn is not shown (quiet): the
            // drawer's Context & Cost shows the last one and the count
            // this turn; the audit keeps them all. Outside a turn it is
            // what `/compact` said, slash output, shown inline
            // (`compact_inline`); `/transcript rows` shows them all.
            PaneEvent::Note(NoteKind::Compaction, t) => {
                if strategist_change(&t) != Some(false) {
                    self.compaction_last = Some(compaction_shown(&t));
                    self.compaction_turn += 1;
                }
                // Outside a turn and not asked for (`/compact`): a notice;
                // the drawer's Context & Cost has it too.
                if !self.running && !self.compact_asked {
                    let t = shown(&t);
                    self.notice(if t.starts_with("compaction") {
                        t
                    } else {
                        format!("compaction: {t}")
                    });
                } else {
                    if !self.running {
                        self.compact_inline.push(self.items.len());
                    }
                    if self.rows_now() || !self.running {
                        self.items.push(Item::Note(NoteKind::Compaction, t));
                    }
                }
            }
            PaneEvent::UserDecided(t) => {
                self.user_decided.push(self.items.len());
                self.items.push(Item::Note(NoteKind::Decision, t));
            }
            PaneEvent::Note(k, t) => {
                if k == NoteKind::Hint && t == govrun_agent::turn::NO_USAGE_NOTE {
                    self.usage_missing += 1;
                }
                // The quiet transcript leaves the image notes out (the mode
                // can change later): the drawer's Notices always has them.
                if k == NoteKind::Hint && is_image_note(&t) {
                    self.notice(t.clone());
                }
                self.items.push(Item::Note(k, t))
            }
            PaneEvent::TurnDone { stop, totals } => {
                self.limit_wait = None;
                self.input_tokens += self.status.input_tokens;
                self.output_tokens += self.status.output_tokens;
                self.cache_read_tokens += self.status.cache_read_tokens;
                self.cache_write_tokens += self.status.cache_write_tokens;
                self.status = StatusLine::default();
                self.running = false;
                self.call_started = None;
                self.clear_progress();
                self.sensor = None;
                self.clear_steer_hint();
                self.drop_asks(|t, _| t.owner == "root");
                // Lines still queued: at a normal end they start the next
                // turn at once; any other stop hands them back to the input.
                let left = self.steer.take_all();
                self.queued.clear();
                let unseen = std::mem::take(&mut self.steer_unseen);
                if !left.is_empty() {
                    if stop == "end_turn" {
                        self.next_from_queue(left);
                    } else {
                        self.put_back(&left);
                    }
                } else if unseen {
                    self.hint = Some(STEER_UNSEEN_HINT.to_string());
                }
                self.state_word = match stop.as_str() {
                    "end_turn" => "ready".to_string(),
                    // Ctrl-C: the session word everywhere is `stopped by you`.
                    "interrupted" | "stopped_by_you" => "stopped by you".to_string(),
                    other => govrun_tui::sanitize(&other.replace('_', " ")),
                };
                self.set_totals(totals);
            }
            PaneEvent::Totals(t) => {
                // The command outside a turn finished: what `/compact`
                // asked for is done.
                self.compact_asked = false;
                self.set_totals(t);
            }
            // A decision call made outside the loop (`/decide test`): its
            // row for the drawer, and its cost in the spend at once (the
            // loop's next totals carry it too).
            PaneEvent::Decision(row) => {
                self.totals.cost_micro_usd =
                    self.totals.cost_micro_usd.saturating_add(row.cost_micro);
                self.totals.summarizer_micro_usd = self
                    .totals
                    .summarizer_micro_usd
                    .saturating_add(row.cost_micro);
                self.totals.budget_spent = self.totals.budget_spent.saturating_add(row.cost_micro);
                self.push_decision(row);
            }
            // A `!<command>` run outside a turn ended.
            PaneEvent::RunDone { totals } => {
                self.running = false;
                self.clear_steer_hint();
                self.state_word = "ready".to_string();
                let left = self.steer.take_all();
                self.queued.clear();
                self.next_from_queue(left);
                self.set_totals(totals);
            }
            PaneEvent::Info(s) => self.items.push(Item::Info(s)),
            PaneEvent::Notice(s) => self.notice(s),
            PaneEvent::HelpScreen(collapsed) => self.items.push(Item::Help { collapsed }),
            PaneEvent::Muted(s) => self.items.push(Item::Muted(govrun_tui::sanitize(&s))),
            PaneEvent::Replay { rows, turns } => {
                let shown = rows.len();
                // Read back from a file: no control or bidi character
                // reaches the screen; line breaks stay.
                let clean = |s: &str| {
                    s.lines()
                        .map(|l| govrun_tui::sanitize(&l.replace('\t', "    ")))
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                for r in rows {
                    self.items.push(Item::User(clean(&r.user)));
                    if !r.answer.trim().is_empty() {
                        self.items.push(Item::Assistant(clean(&r.answer)));
                    }
                }
                let mut line = format!("resumed · {}", plural(turns as u64, "turn", "turns"));
                if shown < turns {
                    line.push_str(&format!(" · showing the last {shown}"));
                }
                // The turns are the conversation; the line about them is a
                // notice.
                self.notice(line);
            }
            PaneEvent::Mode(enforce) => self.info.enforced = enforce,
            PaneEvent::AutoApprove(on) => self.auto_approve = on,
            PaneEvent::Session(id) => {
                self.info.session = id;
                self.ctx = None;
            }
            PaneEvent::Cleared(c) => self.clear_session(&c),
            PaneEvent::Rewound(r) => self.rewound(&r),
            PaneEvent::NextTurn(n) => self.rewound_to = Some(n),
            PaneEvent::Moved(m) => self.moved_session(&m),
            // Only the `/memory` that asked (or a list still open) takes
            // the facts: a late answer never covers a newer overlay.
            PaneEvent::MemoryList(_)
                if !self.memory_pending
                    && !matches!(&self.list, Some(l) if l.kind == crate::list::ListKind::Memory) => {
            }
            PaneEvent::MemoryList(facts) => {
                self.memory_pending = false;
                let open = matches!(&self.list, Some(l) if l.kind == crate::list::ListKind::Memory);
                if facts.is_empty() {
                    if open {
                        self.list = None;
                    }
                    self.items
                        .push(Item::Info("memory: nothing remembered yet".to_string()));
                } else {
                    let at = self.list.as_ref().filter(|_| open).map_or(0, |l| l.at);
                    let mut l = crate::choices::memory_list(&facts);
                    l.at = at.min(l.rows.len().saturating_sub(1));
                    self.close_overlays();
                    self.list = Some(l);
                }
            }
            PaneEvent::CompactCard(lines) => {
                // Every card row goes through `shown`, as the drawer's do.
                let title = lines.first().map(|l| shown(l)).unwrap_or_default();
                self.items.push(Item::Card(
                    title,
                    lines.iter().skip(1).map(|l| shown(l)).collect(),
                ));
            }
            // Built from the records, every row already through `shown`.
            PaneEvent::Receipt(r) => self.items.push(Item::Receipt(r)),
            PaneEvent::Precedent(rows, line) => {
                self.precedent = rows;
                if !line.is_empty() {
                    self.items.push(Item::Info(line));
                }
            }
            PaneEvent::PlanLine(line) => self.plan_line = Some(line),
            PaneEvent::NeedProvider if self.info.standalone => {
                let var = |k: &str| std::env::var(k).ok();
                let env = crate::setup::Env {
                    var: &var,
                    ollama: false,
                };
                let l = crate::choices::provider_list(&env, None, None);
                self.close_overlays();
                self.list = Some(l);
            }
            PaneEvent::NeedProvider => {}
            PaneEvent::LearnList(rows) => {
                self.learn = rows;
                if self.learn.is_empty() {
                    self.items
                        .push(Item::Info("learn: nothing to propose yet".to_string()));
                } else {
                    let l = crate::choices::learn_list(&self.learn);
                    self.close_overlays();
                    self.list = Some(l);
                }
            }
            PaneEvent::CallStarted => {
                if self.running {
                    self.call_started = Some(now);
                    self.preparing = None;
                    self.compacting = false;
                    self.rate_limit = None;
                }
            }
            // The name only: the call's input is not shown before the
            // gate has seen it.
            PaneEvent::ToolPreparing(tool) => {
                if self.running {
                    // The model's output began: the `thinking` line ends.
                    self.call_started = None;
                    self.rate_limit = None;
                    // Each call written restarts the time; the label is
                    // capped at 40 columns.
                    self.preparing = Some((fit(&tool_label(&tool), 40), now));
                }
            }
            PaneEvent::Compacting(on) => {
                self.compacting = on && self.running;
                if self.compacting {
                    self.call_started = None;
                }
            }
            PaneEvent::RateLimited { retry, of, wait } => {
                if self.running {
                    self.rate_limit = Some((retry, of, now + wait));
                }
            }
            PaneEvent::Idle
            | PaneEvent::Waiting
            | PaneEvent::GoalProof(_)
            | PaneEvent::CheckpointLevel(_) => {}
            PaneEvent::LimitWait(line) => {
                // The first line of a wait is a notice; the
                // drawer's Context & Cost keeps it while the wait lasts.
                if let Some(l) = &line
                    && self.limit_wait.is_none()
                {
                    self.notice(l.clone());
                }
                self.limit_wait = line.filter(|_| self.running);
            }
            PaneEvent::ChildLimitWait { child, waiting } => {
                if waiting {
                    self.children_waiting.insert(child);
                } else {
                    self.children_waiting.remove(&child);
                }
            }
            // A queued line went into the turn: it takes its place in the
            // transcript (after the results it follows) and loses its tag.
            PaneEvent::Steered(text) => {
                // The ask hint stays while its ask is open: it says how
                // to answer, not where the line went.
                if !(self.ask.is_some() && self.hint.as_deref() == Some(STEER_ASK_HINT)) {
                    self.clear_steer_hint();
                }
                if let Some(at) = self.queued.iter().position(|q| *q == text) {
                    self.queued.remove(at);
                }
                self.items.push(Item::User(text));
            }
            // Taken, then the turn stopped before the model saw them: they
            // are in the conversation already, so they stay sent (never
            // back in the input, where Enter would send them twice).
            PaneEvent::SteerReturned(lines) => {
                if !lines.is_empty() {
                    self.steer_unseen = true;
                }
            }
            PaneEvent::SensorStarted { command } => {
                // Sensors run after the model's response, never during a call.
                self.call_started = None;
                self.sensor = Some((govrun_tui::sanitize(&command), now));
            }
            PaneEvent::SensorFinished(v) => {
                self.sensor = None;
                self.items
                    .push(Item::Note(NoteKind::Sensor, govrun_tui::sanitize(&v.row())));
            }
            PaneEvent::Fatal(s) => {
                self.sensor = None;
                self.clear_steer_hint();
                self.items.push(Item::Note(NoteKind::Error, s.clone()));
                self.running = false;
                self.call_started = None;
                self.clear_progress();
                self.state_word = "failed".to_string();
                self.fatal = Some(s);
            }
        }
    }

    /// `Some(is_question)` while an ask is open.
    pub fn ask_kind(&self) -> Option<bool> {
        self.ask.as_ref().map(govrun_agent::question::is_question)
    }

    /// The live progress words a turn's end or a new turn leaves behind:
    /// a call being written, a compaction, a rate-limit wait.
    fn clear_progress(&mut self) {
        self.preparing = None;
        self.compacting = false;
        self.rate_limit = None;
    }

    /// `rate limited, retrying in 10s · retry 1 of 3` while a rate-limit
    /// wait runs.
    pub fn rate_limit_line(&self) -> Option<String> {
        let (retry, of, at) = self.rate_limit?;
        let left = at.saturating_duration_since(self.now());
        let secs = left.as_millis().div_ceil(1000);
        let when = if secs == 0 {
            "now".to_string()
        } else {
            format!("in {secs}s")
        };
        Some(format!(
            "rate limited, retrying {when} · retry {retry} of {of}"
        ))
    }

    /// The steering hint is stale once its line went in or the turn ended.
    fn clear_steer_hint(&mut self) {
        if matches!(self.hint.as_deref(), Some(STEER_HINT | STEER_ASK_HINT)) {
            self.hint = None;
        }
    }

    fn set_totals(&mut self, t: Totals) {
        if t.window > 0 {
            self.info.window = t.window;
        }
        if !t.context_line.is_empty() {
            self.context_line = t.context_line.clone();
        }
        self.turn = self.turn.max(t.turns);
        // A compaction shrank the context: the line's estimate stands
        // until the next call reports again.
        if t.compactions > self.totals.compactions {
            self.ctx = None;
        }
        self.totals = t;
    }

    /// `82k of 200k` (`~82k of 200k` for an estimate) from the loop's
    /// reported context tokens, and the share of the window; `None`
    /// before a report or without a window.
    pub fn context_reading(&self) -> Option<(String, u64)> {
        let (n, estimated) = self.ctx?;
        let window = u64::from(self.info.window);
        if window == 0 {
            return None;
        }
        let tilde = if estimated { "~" } else { "" };
        Some((
            format!("{tilde}{}", context_tokens(n, window)),
            n.saturating_mul(100) / window,
        ))
    }

    /// The meter's tokens and share as every screen shows them: the loop's
    /// reported count, `0 tokens of 1M` before the first turn, else the context
    /// line's own estimate (its `0k` read as `0 tokens`); `None` without a window
    /// or a line.
    pub fn context_shown(&self) -> Option<(String, u64)> {
        if let Some(r) = self.context_reading() {
            return Some(r);
        }
        let window = u64::from(self.info.window);
        let no_call_yet = self.turn == 0 && self.totals.turns == 0;
        if window > 0 && (no_call_yet || self.context_line.is_empty()) {
            return Some((context_tokens(0, window), 0));
        }
        let tokens = self.context_line.split(" · ").nth(1)?;
        let pct = context_pct_of(&self.context_line).unwrap_or(0);
        let tokens = match tokens.strip_prefix("0k of ") {
            Some(rest) => format!("0 tokens of {rest}"),
            None => tokens.to_string(),
        };
        Some((tokens, u64::from(pct)))
    }

    /// The loop's context line with its bar, share and tokens as
    /// [`PaneState::context_shown`] gives them (the rest as the loop said
    /// it); empty before the loop's first line.
    pub fn context_line_shown(&self) -> String {
        if self.context_line.is_empty() {
            return String::new();
        }
        let Some((tokens, pct)) = self.context_shown() else {
            return self.context_line.clone();
        };
        let mut parts: Vec<String> = self.context_line.split(" · ").map(str::to_string).collect();
        parts[0] = context_bar(pct);
        match parts.get_mut(1) {
            Some(t) => *t = tokens,
            None => parts.push(tokens),
        }
        parts.join(" · ")
    }

    /// The session's spend so far, as every figure shows it: this agent's
    /// calls (finished turns plus the running one), the summarizer's and
    /// every subagent's, running ones as their calls are priced.
    pub fn spend_micro_usd(&self) -> u64 {
        self.own_spend_micro_usd()
            .saturating_add(self.children_spend_micro_usd())
    }

    /// This agent's calls and the summarizer's, without the subagents
    /// (the agents strip's `main`).
    pub fn own_spend_micro_usd(&self) -> u64 {
        self.totals.cost_micro_usd + self.status.cost_micro_usd
    }

    /// This agent's own calls alone (`main` in the breakdown).
    pub fn main_spend_micro_usd(&self) -> u64 {
        self.own_spend_micro_usd()
            .saturating_sub(self.totals.summarizer_micro_usd)
    }

    /// Every subagent's spend: the team's live reading when one is
    /// installed, else what the loop's last totals carried.
    pub fn children_spend_micro_usd(&self) -> u64 {
        match &self.team {
            Some(t) => t.0.children_cost().max(self.totals.children_micro_usd),
            None => self.totals.children_micro_usd,
        }
    }

    /// The spend the budget counts, finished turns plus the running one.
    pub fn budget_spent(&self) -> u64 {
        // The subagents' part read live, as the session total reads it.
        self.totals
            .budget_spent
            .saturating_sub(self.totals.children_micro_usd)
            .saturating_add(self.children_spend_micro_usd())
            + self.status.cost_micro_usd
    }

    /// `budget reached · …` while a budget limit is reached (no turn
    /// starts until `/budget` raises it); `None` otherwise.
    pub fn budget_reached_line(&self) -> Option<String> {
        let b = &self.totals.budget;
        b.reached(self.budget_spent()).map(|k| b.reached_line(k))
    }

    /// Share of input tokens read from the prompt cache, in percent.
    pub fn cache_pct(&self) -> Option<u64> {
        let read = self.cache_read_tokens + self.status.cache_read_tokens;
        let all = self.input_tokens
            + self.status.input_tokens
            + read
            + self.cache_write_tokens
            + self.status.cache_write_tokens;
        (all > 0).then(|| read * 100 / all)
    }

    /// Handles one key. Ctrl-G is never consumed here: the launcher takes
    /// it before the pane sees it.
    pub fn on_key(&mut self, k: KeyEvent) -> PaneAction {
        self.on_key_at(k, Instant::now())
    }

    pub fn on_key_at(&mut self, k: KeyEvent, now: Instant) -> PaneAction {
        self.load_mru();
        let a = self.on_key_at_inner(k, now);
        // Typing (or anything else that changes the input) starts the
        // command list over: the first match, the list open again.
        if self.input != self.cl_seen {
            self.cl_seen = self.input.clone();
            self.cl_at = 0;
            self.cl_top = 0;
            self.cl_closed = false;
            self.cl_moved = false;
        }
        a
    }

    fn on_key_at_inner(&mut self, k: KeyEvent, now: Instant) -> PaneAction {
        self.version += 1;
        self.fold_scroll();
        if matches!(k.kind, KeyEventKind::Release | KeyEventKind::Repeat) {
            return PaneAction::None;
        }
        // Voice first: while it records or transcribes, Esc and Ctrl-C
        // cancel it and do nothing else; the download ask takes its key.
        if let Some(a) = self.voice_key(&k, now) {
            return a;
        }
        // A key lets a held block's face go.
        if self.blocked_held() {
            self.reaction = None;
        }
        // Any key but `y` disarms the copy key; Tab arms it again below.
        if k.code != KeyCode::Char('y') {
            self.copy_armed = false;
        }
        // Only the key right after `g` can undo its toggle.
        let g_seed = self.g_seed.take();
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        // A lone `n` waits for its second only on an empty input with no
        // ask: Ctrl keys and an ask let it go untyped.
        if self.grow_armed && (ctrl || self.ask.is_some()) {
            self.grow_armed = false;
            if self.hint.as_deref() == Some(GROW_HINT) {
                self.hint = None;
            }
        }
        if ctrl && k.code == KeyCode::Char('c') {
            if self
                .last_ctrl_c
                .is_some_and(|t| now.duration_since(t) < DOUBLE_CTRL_C)
            {
                // Quitting an idle session is `completed`, like `/quit`;
                // `stopped by you` only when a turn was cut.
                let cut = self.running || self.ctrl_c_cut;
                return PaneAction::Exit { interrupted: cut };
            }
            self.last_ctrl_c = Some(now);
            self.ctrl_c_at = Some(now);
            self.ctrl_c_cut = self.running;
            return if self.running {
                PaneAction::Cancel
            } else {
                PaneAction::None
            };
        }
        if ctrl && k.code == KeyCode::Char('g') {
            return PaneAction::None;
        }
        if ctrl && k.code == KeyCode::Char('d') && self.input.is_empty() {
            return PaneAction::Exit { interrupted: false };
        }
        // The "key needed" card takes every other key: what is typed
        // there never reaches the input.
        if self.key_card.is_some() {
            return self.key_card_key(k);
        }
        if self.deleg_card.is_some() {
            return self.deleg_card_key(k);
        }
        if self.decide_card.is_some() {
            return self.decide_card_key(k);
        }
        if self.decision_pick.is_some() {
            return self.decision_pick_key(k);
        }
        // The proactive rating line while it shows on an empty
        // input with no ask: 1, 2 or 3 rate the last task, Enter skips,
        // any other key dismisses it and does what it does.
        if self.notice_shown() == Some(govrun_learn::record::RATE_LINE)
            && self.ask.is_none()
            && self.list.is_none()
        {
            let plain = k.modifiers.difference(KeyModifiers::SHIFT).is_empty();
            // The line is answered once: it leaves the row either way.
            if let Some(n) = self.notices.back_mut()
                && let Some(gone) = now.checked_sub(NOTICE_SHOWN)
            {
                n.at = gone;
            }
            match k.code {
                KeyCode::Char(c @ '1'..='3') if plain && self.input.is_empty() => {
                    return PaneAction::Rate(c as u8 - b'0');
                }
                KeyCode::Enter if k.modifiers.is_empty() && self.input.is_empty() => {
                    return PaneAction::RateSkip;
                }
                _ => self.rate_dismissed = true,
            }
        }
        // After `p` showed its rule: `y` or Enter writes it, any other
        // key cancels. The ask still waits either way.
        if let Some(ask_id) = self.confirm_rule.take() {
            let plain = k.modifiers.difference(KeyModifiers::SHIFT).is_empty();
            let yes = (plain && k.code == KeyCode::Char('y'))
                || (k.modifiers.is_empty() && k.code == KeyCode::Enter);
            if yes {
                return PaneAction::ConfirmRule { ask_id };
            }
            self.hint = Some(crate::remember::NOT_WRITTEN.to_string());
            return PaneAction::None;
        }
        // Right after `g` on an empty input: a plain character undoes the
        // toggle and types `g` and itself; any other key keeps it.
        if let Some((was, at)) = g_seed
            && now.saturating_duration_since(at) < G_WORD
            && let KeyCode::Char(c) = k.code
            && c != 'g'
            && k.modifiers.difference(KeyModifiers::SHIFT).is_empty()
            && self.input.is_empty()
        {
            let before = self.rows_now();
            self.version += 1;
            self.drawer = was;
            self.mode_moved(before);
            self.drawer_focus = false;
            // The `g` was a letter: nothing to remember.
            self.drawer_pref = None;
            self.input.push('g');
            self.input.push(c);
            self.hint = None;
            return PaneAction::None;
        }
        // An ask that just closed an overlay: a key meant for the overlay
        // never answers it.
        if self.ask.is_some()
            && self.list.is_none()
            && self.ask_guard.is_some_and(|t| self.now() < t)
        {
            let answers = match k.code {
                KeyCode::Enter | KeyCode::Esc | KeyCode::Up | KeyCode::Down => true,
                KeyCode::Char(c) => {
                    self.input.is_empty() && (c.is_ascii_digit() || "ynspajk".contains(c))
                }
                _ => false,
            };
            if answers {
                // The guard slides: a held key keeps it up, so the ask
                // answers only after a quiet moment.
                self.ask_guard = Some(self.now() + ASK_GUARD);
                return PaneAction::None;
            }
        }
        // While a list is open its keys go to the list; the ask waits.
        // The drawer and the keys overlay keep their arrows and Enter.
        let overlay = self.drawer_focus || self.keys_open || self.picker.is_some();
        // The model's question: `1`..`5` pick, typed text and Enter answer,
        // Esc or Enter alone skip.
        if let Some(ask) = &self.ask
            && govrun_agent::question::is_question(ask)
            && self.list.is_none()
            && !overlay
            && k.modifiers.difference(KeyModifiers::SHIFT).is_empty()
        {
            use govrun_tools::tools::ask_user::Reply;
            let id = ask.ask_id.clone();
            let n = govrun_agent::question::question_options(ask).len();
            match k.code {
                KeyCode::Char(c @ '1'..='5')
                    if self.input.is_empty() && (c as usize - '0' as usize) <= n =>
                {
                    return PaneAction::Reply {
                        ask_id: id,
                        reply: Reply::Pick(c as usize - '1' as usize),
                    };
                }
                KeyCode::Esc => {
                    self.input.clear();
                    return PaneAction::Reply {
                        ask_id: id,
                        reply: Reply::Skipped,
                    };
                }
                KeyCode::Enter if k.modifiers.is_empty() => {
                    let text = std::mem::take(&mut self.input).trim().to_string();
                    let reply = if text.is_empty() {
                        Reply::Skipped
                    } else {
                        Reply::Text(text)
                    };
                    return PaneAction::Reply { ask_id: id, reply };
                }
                _ => {}
            }
        }
        // (A question has no `y` or `n`: those letters are text.) The keys
        // overlay and the picker keep their letters.
        if let Some(ask) = &self.ask
            && !govrun_agent::question::is_question(ask)
            && self.list.is_none()
            && !self.keys_open
            && self.picker.is_none()
            && self.input.is_empty()
            && k.modifiers.difference(KeyModifiers::SHIFT).is_empty()
        {
            match k.code {
                KeyCode::Char('y') => {
                    return PaneAction::Answer {
                        ask_id: ask.ask_id.clone(),
                        allow: true,
                    };
                }
                KeyCode::Char('n') => {
                    return PaneAction::Answer {
                        ask_id: ask.ask_id.clone(),
                        allow: false,
                    };
                }
                KeyCode::Char(c @ ('s' | 'p')) => {
                    match self.remember.get(&ask.ask_id) {
                        Some(info) if crate::remember::offers(info) => {
                            return PaneAction::Remember {
                                ask_id: ask.ask_id.clone(),
                                project: c == 'p',
                            };
                        }
                        Some(_) => {
                            self.hint = Some(crate::remember::FLOOR_EVERY_TIME.to_string());
                        }
                        None => self.hint = Some(crate::remember::ONCE_ONLY.to_string()),
                    }
                    return PaneAction::None;
                }
                KeyCode::Char('a') => {
                    self.hint = Some(if self.info.connected {
                        "answer it in the app's Approval inbox".to_string()
                    } else {
                        "no app connected · y allows, n denies".to_string()
                    });
                    return PaneAction::None;
                }
                // Full screen the ask is also a two-row list.
                KeyCode::Up | KeyCode::Down | KeyCode::Char('j') | KeyCode::Char('k')
                    if self.info.standalone
                        && self.list.is_none()
                        && !overlay
                        && !(matches!(k.code, KeyCode::Up | KeyCode::Down)
                            && self.recall_wins()) =>
                {
                    self.ask_at = 1 - self.ask_at.min(1);
                    return PaneAction::None;
                }
                // Only a plain Enter answers; Shift-Enter is a newline.
                KeyCode::Enter
                    if k.modifiers.is_empty()
                        && self.info.standalone
                        && self.list.is_none()
                        && !overlay =>
                {
                    return PaneAction::Answer {
                        ask_id: ask.ask_id.clone(),
                        allow: self.ask_at == 0,
                    };
                }
                _ => {}
            }
        }
        if self.info.standalone
            && let Some(a) = self.overlay_key(k, now)
        {
            return a;
        }
        let newline = (k.code == KeyCode::Enter
            && k.modifiers
                .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT))
            || (ctrl && k.code == KeyCode::Char('j'));
        if newline {
            self.input.push('\n');
            return PaneAction::None;
        }
        match k.code {
            // Empty input with lines queued: Esc takes the last one back.
            KeyCode::Esc if self.input.is_empty() && !self.queued.is_empty() => {
                match self.steer.pop_last() {
                    Some(t) => {
                        if let Some(at) = self.queued.iter().rposition(|q| *q == t) {
                            self.queued.remove(at);
                        }
                        self.version += 1;
                        self.dropped_rows.push(self.items.len());
                        self.items.push(Item::User(t));
                        self.hint = Some("dropped the last queued line".to_string());
                    }
                    None => self.hint = Some("already sent to the turn".to_string()),
                }
            }
            // Waiting out a usage limit: Esc stops the wait (the turn
            // fails as a cut call does).
            KeyCode::Esc if self.limit_wait.is_some() && self.input.is_empty() => {
                return PaneAction::Cancel;
            }
            // An attachment offer: Esc keeps the path as text.
            KeyCode::Esc if self.attach_offer.is_some() => {
                if let Some((text, _)) = self.attach_offer.take() {
                    self.attach_declined = Some(text);
                }
                self.hint = Some(ATTACH_DECLINED_HINT.to_string());
            }
            // The command list is open only while the input starts with
            // `/`: that check comes FIRST, so `↑/↓` (and Ctrl-P/Ctrl-N)
            // move its selection there and walk the history (arms below)
            // everywhere else.
            KeyCode::Up | KeyCode::Down
                if self.history_pos.is_none() && self.cmd_pick().is_some() =>
            {
                self.cmd_move(k.code == KeyCode::Down);
            }
            KeyCode::Char(c @ ('n' | 'p')) if ctrl && self.cmd_pick().is_some() => {
                self.cmd_move(c == 'n');
            }
            KeyCode::BackTab if self.cmd_pick().is_some() => self.cmd_move(false),
            // Esc closes the list and keeps the typed text.
            KeyCode::Esc if self.cmd_list().is_some() => {
                self.cl_closed = true;
            }
            // Enter on a row: runs it, or fills it when it takes more.
            KeyCode::Enter
                if k.modifiers.is_empty()
                    && self.cmd_pick().is_some_and(|(_, at)| at.is_some()) =>
            {
                return self.cmd_enter();
            }
            KeyCode::Esc => {
                self.input.clear();
                self.text_sel = None;
                self.selected = None;
                self.fold_sel = false;
                self.hint = None;
                self.history_pos = None;
            }
            KeyCode::Enter => return self.enter(),
            KeyCode::Char(' ') if self.fold_sel && self.input.is_empty() => {
                if let Some(i) = self.selected {
                    self.toggle_fold(i);
                }
            }
            KeyCode::Tab => {
                if self.input.starts_with('/') {
                    self.cmd_fill();
                } else if self.drawer && self.input.is_empty() {
                    // With the drawer open Tab moves the keys into it;
                    // closed, it picks a tool row.
                    self.version += 1;
                    self.drawer_focus = true;
                    if self.gov_at.is_none() {
                        self.gov_at = Some(Stop::Header(Sec::Tools));
                    }
                } else {
                    self.select_tool(true);
                }
            }
            KeyCode::BackTab if self.input.starts_with('/') => {}
            KeyCode::BackTab => self.select_tool(false),
            KeyCode::Up => self.recall(true),
            KeyCode::Down => self.recall(false),
            KeyCode::PageUp => {
                self.scroll = self.scroll.saturating_add(10);
                self.clamp_scroll();
            }
            KeyCode::PageDown => self.scroll = self.scroll.saturating_sub(10),
            // Backspace on an empty input takes the last attachment off.
            KeyCode::Backspace if self.input.is_empty() && !self.chips.is_empty() => {
                if let Some(c) = self.chips.pop() {
                    self.version += 1;
                    self.hint = Some(format!("removed {}", govrun_tui::sanitize(&c.name)));
                }
            }
            KeyCode::Backspace => {
                self.input.pop();
                self.end_walk();
            }
            // Ctrl+V: an image on the clipboard becomes an attachment
            // (text arrives as a paste, not as this key).
            KeyCode::Char('v') if ctrl => return PaneAction::PasteImage,
            // Voice on: Space held (or tapped, in tap mode) talks.
            KeyCode::Char(' ')
                if k.modifiers.is_empty()
                    && self.voice.on
                    && self.list.is_none()
                    && !self.input.starts_with('/') =>
            {
                return self.voice_space(now);
            }
            KeyCode::Char(c) if !ctrl => {
                self.input.push(c);
                self.history_pos = None;
                self.history_draft = None;
                // `!` alone says what it does.
                self.hint =
                    (self.input == "!").then(|| govrun_agent::user_run::RUN_HINT.to_string());
            }
            _ => {}
        }
        PaneAction::None
    }

    /// Something else waits for a key (an ask, a list, a card): the
    /// voice download ask is not shown over it.
    pub fn voice_modal_open(&self) -> bool {
        self.ask.is_some()
            || self.list.is_some()
            || self.picker.is_some()
            || self.key_card.is_some()
            || self.deleg_card.is_some()
            || self.decide_card.is_some()
            || self.decision_pick.is_some()
    }

    /// Voice's keys ahead of every other: the download ask's `y`, `n` or
    /// Esc (other keys are ignored while it waits; Ctrl keys go on); Esc
    /// during the download cancels it; while recording, Space, Esc and
    /// Ctrl-C (other keys are ignored); while transcribing, Esc and Ctrl-C
    /// (other keys type as usual, the words go after them). `None` lets
    /// the key go on as usual.
    fn voice_key(&mut self, k: &KeyEvent, now: Instant) -> Option<PaneAction> {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if self.voice.offer {
            // Another ask or card opened since: the offer is gone.
            if self.voice_modal_open() {
                self.voice.offer = false;
                return None;
            }
            let plain = k.modifiers.difference(KeyModifiers::SHIFT).is_empty();
            match k.code {
                KeyCode::Char('y' | 'Y') if plain => {
                    self.voice.offer = false;
                    self.hint = None;
                    return Some(PaneAction::VoiceInstall);
                }
                KeyCode::Char('n' | 'N') | KeyCode::Esc if plain => {
                    self.voice.offer = false;
                    self.hint = Some(crate::voice::DECLINED.to_string());
                    return Some(PaneAction::None);
                }
                _ if ctrl => return None,
                _ => return Some(PaneAction::None),
            }
        }
        if self.voice.downloading && k.code == KeyCode::Esc && !self.voice.busy() {
            self.voice.downloading = false;
            return Some(PaneAction::VoiceCancel);
        }
        // Another key ends a hold that was only starting: its spaces stay.
        if k.code != KeyCode::Char(' ') {
            self.voice.hold.other();
            if self.hint.as_deref() == Some(crate::voice::KEEP_HOLDING) {
                self.hint = None;
            }
        }
        if !self.voice.busy() {
            return None;
        }
        let cancel = k.code == KeyCode::Esc || (ctrl && k.code == KeyCode::Char('c'));
        if cancel {
            self.voice_cancel();
            return Some(PaneAction::VoiceCancel);
        }
        if self.voice.phase == crate::voice::Phase::Transcribing {
            return None;
        }
        if k.code == KeyCode::Char(' ')
            && k.modifiers.is_empty()
            && self.voice.phase == crate::voice::Phase::Recording
        {
            if !self.voice.tap {
                self.voice.hold.space(now);
                return Some(PaneAction::None);
            }
            let early = self
                .voice
                .started
                .is_some_and(|t| now.saturating_duration_since(t) < crate::voice::TAP_DEBOUNCE);
            if !early {
                return Some(PaneAction::VoiceStop);
            }
        }
        Some(PaneAction::None)
    }

    /// A plain Space with voice on.
    fn voice_space(&mut self, now: Instant) -> PaneAction {
        use govrun_voice::hold::Step;
        // Transcribing: a space typed meanwhile is a space.
        if self.voice.busy() {
            self.input.push(' ');
            return PaneAction::None;
        }
        if self.voice.tap {
            if self.input.is_empty() && self.chips.is_empty() {
                return self.voice_begin(now, crate::voice::REC_TAP);
            }
            self.voice_type_space(None);
            return PaneAction::None;
        }
        match self.voice.hold.space(now) {
            Step::Type => self.voice_type_space(None),
            Step::Warmup => self.voice_type_space(Some(crate::voice::KEEP_HOLDING)),
            Step::Start { remove } => {
                let mut taken = 0;
                for _ in 0..remove {
                    if self.input.ends_with(' ') {
                        self.input.pop();
                        taken += 1;
                    }
                }
                let a = self.voice_begin(now, crate::voice::LISTENING);
                self.voice.spaces = taken;
                return a;
            }
            Step::Keep => {}
        }
        PaneAction::None
    }

    /// Types a space as the plain character arm does, with `hint` (or the
    /// voice hint cleared).
    fn voice_type_space(&mut self, hint: Option<&str>) {
        self.input.push(' ');
        self.history_pos = None;
        self.history_draft = None;
        self.hint = hint.map(str::to_string);
    }

    fn voice_begin(&mut self, now: Instant, hint: &str) -> PaneAction {
        self.voice.spaces = 0;
        self.voice.phase = crate::voice::Phase::Recording;
        self.voice.saved = Some(self.input.clone());
        self.voice.started = Some(now);
        self.hint = Some(hint.to_string());
        PaneAction::VoiceStart
    }

    /// Time passing: a released hold stops the recording; a warmup that
    /// came to nothing clears its hint.
    pub fn voice_tick(&mut self, now: Instant) -> PaneAction {
        use govrun_voice::hold::Tick;
        match self.voice.hold.tick(now) {
            Some(Tick::Released)
                if !self.voice.tap && self.voice.phase == crate::voice::Phase::Recording =>
            {
                PaneAction::VoiceStop
            }
            Some(Tick::Settled) => {
                if self.hint.as_deref() == Some(crate::voice::KEEP_HOLDING) {
                    self.hint = None;
                }
                PaneAction::None
            }
            _ => PaneAction::None,
        }
    }

    /// Cancelled: the input as it was, voice idle.
    pub fn voice_cancel(&mut self) {
        self.voice_idle();
        self.hint = Some(crate::voice::CANCELLED.to_string());
    }

    /// Voice could not go on: the input as it was, `why` in the footer.
    pub fn voice_abort(&mut self, why: Option<String>) {
        self.voice_idle();
        self.hint = why;
    }

    /// The recording never started: the input as it was before the hold,
    /// its spaces included, `why` in the footer.
    pub fn voice_start_failed(&mut self, why: Option<String>) {
        let spaces = std::mem::take(&mut self.voice.spaces);
        self.voice_idle();
        self.input.push_str(&" ".repeat(spaces));
        self.hint = why;
    }

    fn voice_idle(&mut self) {
        self.version += 1;
        if let Some(saved) = self.voice.saved.take() {
            self.input = saved;
        }
        self.voice.phase = crate::voice::Phase::Idle;
        self.voice.started = None;
        self.voice.partial = None;
        self.voice.hold.reset();
    }

    /// The words heard, added at the end of the input (after anything
    /// typed while they were worked out).
    pub fn voice_insert(&mut self, said: &str) {
        self.voice.saved = None;
        self.voice_idle();
        if !said.is_empty() {
            self.input = govrun_voice::text::append(&self.input, said);
        }
        self.hint = None;
    }

    /// A piece of a long take decoded for good: into the input now, in
    /// the normal style; the dim partial goes. A cancel still takes it out.
    pub fn voice_commit(&mut self, said: &str) {
        self.version += 1;
        self.input = govrun_voice::text::append(&self.input, said);
        self.voice.partial = None;
    }

    /// Full screen: the picker and the keys overlay (`?`) take their keys
    /// first, then the pinned drawer (`g`) while it has the keys (Tab on
    /// an empty input). `g` and `?` act only from an empty input; a letter
    /// typed over the keys overlay closes it and goes to the input with
    /// the `?` that opened it. The drawer stays open while the input has
    /// the keys.
    fn overlay_key(&mut self, k: KeyEvent, now: Instant) -> Option<PaneAction> {
        let plain = k.modifiers.difference(KeyModifiers::SHIFT).is_empty();
        // The second `n` grows into the launcher; Esc lets the first go;
        // anything else types the `n` and goes on as typed.
        if self.grow_armed {
            self.grow_armed = false;
            if self.hint.as_deref() == Some(GROW_HINT) {
                self.hint = None;
            }
            if plain && k.code == KeyCode::Char('n') && self.input.is_empty() {
                return Some(PaneAction::Slash("/launcher".to_string()));
            }
            if k.code == KeyCode::Esc {
                return Some(PaneAction::None);
            }
            self.input.push('n');
        }
        if self.list.is_some() {
            return Some(self.list_key(k));
        }
        // `@` at the start of a word opens the workspace's files.
        if plain
            && k.code == KeyCode::Char('@')
            && (self.input.is_empty() || self.input.ends_with(char::is_whitespace))
            // `/decide … @diff`: the `@` words are the command's own.
            && !self.input.starts_with("/decide ")
            && let Some(root) = self.files_root.clone()
        {
            self.version += 1;
            self.close_overlays();
            let files = crate::mention::workspace_files(&root);
            self.list = Some(crate::mention::list(&files, ""));
            self.mention = Some((self.input.clone(), files));
            self.input.push('@');
            return Some(PaneAction::None);
        }
        if let Some(p) = &mut self.picker {
            let letter = |c: char| k.code == KeyCode::Char(c) && plain;
            match k.code {
                // Every arrow moves, and j/k and Tab too: whatever the
                // terminal sends for "next", the selection moves.
                KeyCode::Up | KeyCode::Left | KeyCode::BackTab => p.wrap_step(false),
                KeyCode::Down | KeyCode::Right | KeyCode::Tab => p.wrap_step(true),
                _ if letter('k') => p.wrap_step(false),
                _ if letter('j') => p.wrap_step(true),
                KeyCode::PageUp => p.step(-10),
                KeyCode::PageDown => p.step(10),
                KeyCode::Home => p.step(-(p.rows.len() as isize)),
                KeyCode::End => p.step(p.rows.len() as isize),
                KeyCode::Enter => {
                    let id = p
                        .rows
                        .get(p.at)
                        .filter(|r| r.runnable)
                        .map(|r| r.id.clone());
                    self.picker = None;
                    return Some(match id {
                        Some(id) => PaneAction::Slash(format!("/model {id}")),
                        None => PaneAction::None,
                    });
                }
                KeyCode::Esc => self.picker = None,
                _ => {}
            }
            return Some(PaneAction::None);
        }
        // The keys card is an overlay: it takes every key first.
        if self.keys_open {
            match k.code {
                KeyCode::Esc => {}
                KeyCode::Char('?') if plain => {}
                // The keys overlay scrolls when the screen is short.
                KeyCode::Up | KeyCode::Char('k') | KeyCode::PageUp
                    if plain || k.code == KeyCode::PageUp =>
                {
                    let by = if k.code == KeyCode::PageUp { 10 } else { 1 };
                    self.keys_scroll = self.keys_scroll.saturating_sub(by);
                    return Some(PaneAction::None);
                }
                KeyCode::Down | KeyCode::Char('j') | KeyCode::PageDown
                    if plain || k.code == KeyCode::PageDown =>
                {
                    let by = if k.code == KeyCode::PageDown { 10 } else { 1 };
                    self.keys_scroll = (self.keys_scroll + by)
                        .min(crate::full::KEYS_FIRST.len() + crate::full::KEYS.len() + 5);
                    return Some(PaneAction::None);
                }
                KeyCode::Char(c) if plain => {
                    let seed = self.overlay_seed.take();
                    self.close_overlays();
                    if let Some(seed) = seed {
                        self.input.push(seed);
                    }
                    self.input.push(c);
                    return Some(PaneAction::None);
                }
                // Anything else closes the overlay and acts as usual.
                _ => {
                    self.close_overlays();
                    return None;
                }
            }
            self.close_overlays();
            return Some(PaneAction::None);
        }
        // The pinned drawer with the keys in it: Tab or Esc give them
        // back to the input, `g` closes it, a plain letter goes back to
        // the input and types itself.
        if self.drawer && self.drawer_focus {
            match k.code {
                KeyCode::Esc | KeyCode::Tab | KeyCode::BackTab => {
                    self.version += 1;
                    self.drawer_focus = false;
                    return Some(PaneAction::None);
                }
                KeyCode::Char('g') if plain => {
                    self.close_drawer();
                    self.drawer_pref = Some(false);
                    return Some(PaneAction::None);
                }
                KeyCode::Up | KeyCode::Char('k')
                    if plain && !(k.code == KeyCode::Up && self.recall_wins()) =>
                {
                    self.gov_move(-1);
                    return Some(PaneAction::None);
                }
                // `[Approve]` under a blocked call: the gate decided it, so
                // the way through is a rule or the app.
                KeyCode::Char('y')
                    if self.drawer
                        && self.ask.is_none()
                        && self.tl_sel.is_some_and(|i| {
                            self.shown_turn().is_some_and(|(t, _)| {
                                t.steps.get(i).is_some_and(|st| {
                                    st.tools
                                        .iter()
                                        .any(|c| c.verdict.as_deref() == Some("blocked"))
                                })
                            })
                        }) =>
                {
                    self.hint = Some(APPROVE_BLOCKED.to_string());
                    return Some(PaneAction::None);
                }
                KeyCode::Enter if self.drawer => {
                    self.gov_enter();
                    return Some(PaneAction::None);
                }
                KeyCode::Char(' ') if self.drawer && plain && self.gov_at.is_some() => {
                    self.gov_enter();
                    return Some(PaneAction::None);
                }
                KeyCode::Left if self.drawer => {
                    if self.tl_back + 1 < self.timeline.len() {
                        self.tl_back += 1;
                        self.tl_sel = None;
                        self.tl_open.clear();
                        self.leave_steps();
                    }
                    return Some(PaneAction::None);
                }
                KeyCode::Right if self.drawer => {
                    if self.tl_back > 0 {
                        self.tl_back -= 1;
                        self.tl_sel = None;
                        self.tl_open.clear();
                        self.leave_steps();
                    }
                    return Some(PaneAction::None);
                }
                KeyCode::Down | KeyCode::Char('j')
                    if self.drawer && plain && !(k.code == KeyCode::Down && self.recall_wins()) =>
                {
                    self.gov_move(1);
                    return Some(PaneAction::None);
                }
                KeyCode::Home | KeyCode::End if self.drawer => {
                    let stops = self.gov_stops();
                    let at = if k.code == KeyCode::Home {
                        stops.first()
                    } else {
                        stops.last()
                    };
                    self.gov_select(at.copied());
                    self.gov_follow();
                    // End shows the drawer's last line; Home its first.
                    self.drawer_scroll = if k.code == KeyCode::End {
                        self.hits.borrow().drawer_max
                    } else {
                        0
                    };
                    return Some(PaneAction::None);
                }
                KeyCode::PageUp if self.drawer => {
                    self.drawer_scroll = self.drawer_scroll.saturating_sub(10);
                    return Some(PaneAction::None);
                }
                KeyCode::PageDown if self.drawer => {
                    self.drawer_scroll =
                        (self.drawer_scroll + 10).min(self.hits.borrow().drawer_max);
                    return Some(PaneAction::None);
                }
                KeyCode::Char(c) if plain => {
                    self.version += 1;
                    self.drawer_focus = false;
                    self.input.push(c);
                    return Some(PaneAction::None);
                }
                // Anything else gives the keys back and acts as usual.
                _ => {
                    self.version += 1;
                    self.drawer_focus = false;
                    return None;
                }
            }
        }
        if self.input.is_empty() && plain {
            match k.code {
                // The harness alone: `n` then `n` adds a session beside
                // this one. In a launcher tile the launcher has `n`.
                KeyCode::Char('n') if !self.info.tile && self.ask.is_none() => {
                    self.grow_armed = true;
                    self.hint = Some(GROW_HINT.to_string());
                    return Some(PaneAction::None);
                }
                // `g` opens the pinned drawer, and closes it again.
                KeyCode::Char('g') => {
                    let was = self.drawer;
                    if was {
                        self.close_drawer();
                    } else {
                        self.open_drawer();
                    }
                    self.drawer_pref = Some(!was);
                    // With an ask waiting `y` and `n` answer it: no seed.
                    if self.ask.is_none() {
                        self.g_seed = Some((was, now));
                    }
                    return Some(PaneAction::None);
                }
                KeyCode::Char('?') => {
                    self.keys_open = true;
                    self.keys_scroll = 0;
                    self.overlay_seed = Some('?');
                    return Some(PaneAction::None);
                }
                // `y` copies the selected item as the screen shows it,
                // right after it was selected; else `y` is typed.
                KeyCode::Char('y') if self.selected.is_some() && self.copy_armed => {
                    let text = self.selected.and_then(|i| match self.items.get(i)? {
                        Item::Tool(r) => Some(crate::copy::tool_text(r, true)),
                        other => crate::copy::item_text(other),
                    });
                    if let Some(t) = text {
                        return Some(PaneAction::Copy(t));
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// Opens the drawer at its top with the cursor on a row, so the
    /// selection shows from the first frame.
    pub fn open_drawer(&mut self) {
        let was = self.rows_now();
        self.version += 1;
        self.drawer = true;
        self.mode_moved(was);
        self.drawer_scroll = 0;
        if self.gov_at.is_none() {
            self.gov_at = Some(Stop::Header(Sec::Tools));
        }
    }

    /// A notice: the row under the status line shows it for
    /// [`NOTICE_SHOWN`] or until the next one; the drawer's Notices keeps
    /// the newest [`NOTICE_KEEP`]. Never a transcript item.
    pub fn notice(&mut self, text: impl Into<String>) {
        let text = govrun_tui::sanitize(&text.into());
        if text.trim().is_empty() {
            return;
        }
        let at = self.now();
        let stamp = self.stamp();
        // The model switch a pasted key let through follows its key line at
        // once: one notice, so `not saved` is not replaced unread.
        if text.starts_with("model ")
            && text.contains(" · window ")
            && let Some(last) = self.notices.back_mut()
            && at.saturating_duration_since(last.at) < NOTICE_SHOWN
            && let Some(var) = last.text.strip_suffix(KEY_SET_TAIL)
        {
            last.text = format!("{text} · {var} for this session, not saved");
            last.at = at;
            last.stamp = stamp;
            return;
        }
        // The same for the switch a Bedrock pick made without its access
        // check (no permission to ask): one notice with both.
        if text.starts_with("model ")
            && text.contains(" · window ")
            && let Some(last) = self.notices.back_mut()
            && at.saturating_duration_since(last.at) < NOTICE_SHOWN
            && last.text == govrun_provider::access::NO_PERMISSION_NOTICE
        {
            last.text = format!("{} · {text}", last.text);
            last.at = at;
            last.stamp = stamp;
            return;
        }
        self.notices.push_back(Notice { text, at, stamp });
        self.notices_said += 1;
        while self.notices.len() > NOTICE_KEEP {
            self.notices.pop_front();
        }
    }

    /// Takes back the last notices while they start with `prefix`: a
    /// "checking" line whose check ended with nothing to say.
    pub fn withdraw_notice(&mut self, prefix: &str) {
        while self
            .notices
            .back()
            .is_some_and(|n| n.text.starts_with(prefix))
        {
            self.notices.pop_back();
            self.notices_said = self.notices_said.saturating_sub(1);
        }
    }

    /// The notice the row under the status line shows now, if any.
    pub fn notice_shown(&self) -> Option<&str> {
        self.notices
            .back()
            .filter(|n| self.now().saturating_duration_since(n.at) < NOTICE_SHOWN)
            .map(|n| n.text.as_str())
    }

    /// True while the first Ctrl-C's hint shows (within
    /// [`DOUBLE_CTRL_C`] of it).
    pub fn ctrl_c_hint(&self) -> bool {
        self.ctrl_c_at
            .is_some_and(|t| self.now().saturating_duration_since(t) < DOUBLE_CTRL_C)
    }

    /// A gate ask's remember info arrived: keep it, and say so when this
    /// key was already allowed once this session.
    pub fn note_ask_info(&mut self, ask_id: &str, info: govrun_govern::AskInfo) {
        if crate::remember::offers(&info)
            && self.allowed_by_key.get(&info.key).is_some_and(|n| *n >= 1)
        {
            self.hint = Some(REPEAT_ASK_HINT.to_string());
        }
        self.remember.insert(ask_id.to_string(), info);
    }

    /// An ask answered here: it leaves the screen and the APPROVAL INBOX
    /// keeps it as `bash · ls · asked → blocked · you`.
    pub fn answered(&mut self, ask_id: &str, allow: bool) -> usize {
        if self.hint.as_deref() == Some(REPEAT_ASK_HINT) {
            self.hint = None;
        }
        if allow
            && let Some(info) = self.remember.get(ask_id)
            && crate::remember::offers(info)
        {
            *self.allowed_by_key.entry(info.key.clone()).or_insert(0) += 1;
        }
        let view = self
            .ask
            .iter()
            .map(|a| (self.ask_tag.as_ref(), a))
            .chain(self.asks_waiting.iter().map(|(t, a)| (Some(t), a)))
            .find(|(_, a)| a.ask_id == ask_id)
            .map(|(t, a)| Resolved {
                tool: a.tool.clone(),
                summary: ask_subject(a),
                call: t.and_then(|t| t.call.clone()),
                allowed: allow,
                scored: a.decision.is_some(),
                rule: a.reason.clone(),
            });
        let n = self.drop_ask(ask_id);
        if n > 0
            && let Some(r) = view
        {
            self.version += 1;
            // The stamps line up with `resolved` (rows pushed elsewhere
            // carry none).
            let at = self.stamp();
            self.resolved_stamps
                .resize(self.resolved.len(), String::new());
            self.resolved_stamps.push(at);
            self.resolved.push(r);
        }
        n
    }

    /// A question answered here: it leaves the screen and the APPROVAL
    /// INBOX keeps `line` (`asked you · "which module?" → auth`).
    pub fn question_answered(&mut self, ask_id: &str, line: String) -> usize {
        let call = self
            .ask
            .iter()
            .map(|a| (self.ask_tag.as_ref(), a))
            .chain(self.asks_waiting.iter().map(|(t, a)| (Some(t), a)))
            .find(|(_, a)| a.ask_id == ask_id)
            .and_then(|(t, _)| t.and_then(|t| t.call.clone()));
        let n = self.drop_ask(ask_id);
        if n > 0 {
            self.version += 1;
            let at = self.stamp();
            self.resolved_stamps
                .resize(self.resolved.len(), String::new());
            self.resolved_stamps.push(at);
            self.resolved.push(Resolved {
                tool: govrun_agent::question::QUESTION_TOOL.to_string(),
                summary: line,
                call,
                allowed: true,
                scored: false,
                rule: None,
            });
        }
        n
    }

    /// A paste after a lone `n`: the `n` is typed, nothing grows.
    pub fn disarm_grow(&mut self) {
        if std::mem::take(&mut self.grow_armed) {
            if self.hint.as_deref() == Some(GROW_HINT) {
                self.hint = None;
            }
            self.input.push('n');
        }
    }

    /// True while a lone `n` waits for the second (see [`GROW_HINT`]).
    pub fn grow_armed(&self) -> bool {
        self.grow_armed
    }

    /// Something the frame shows changed outside a key or an event.
    pub fn mark_changed(&mut self) {
        self.version += 1;
    }

    /// Closes the overlays drawn over the transcript (the keys card).
    /// The pinned drawer stays open; only its focus goes back to the
    /// input.
    fn close_overlays(&mut self) {
        self.drawer_focus = false;
        self.keys_open = false;
        self.overlay_seed = None;
    }

    /// The session starts with the drawer open where it fits beside the
    /// transcript (`width` from [`crate::full::DRAWER_SIDE_COLS`]) unless
    /// the user hid it last time (`open` false). The input keeps the keys.
    pub fn open_drawer_at_start(&mut self, width: u16, open: bool) {
        if open && width >= crate::full::DRAWER_SIDE_COLS && !self.drawer {
            self.open_drawer();
            self.drawer_focus = false;
        }
    }

    /// What `g` last made of the drawer, to write to `[ui] governance`:
    /// `Some` once, after the `g` stands (past [`G_WORD`] with no letter
    /// after it); `None` otherwise.
    pub fn take_drawer_pref(&mut self, now: Instant) -> Option<bool> {
        if let Some((_, at)) = self.g_seed
            && now.saturating_duration_since(at) < G_WORD
        {
            return None;
        }
        self.drawer_pref.take()
    }

    /// Closes the pinned drawer (`g` on an empty input, or in it).
    pub fn close_drawer(&mut self) {
        let was = self.rows_now();
        self.version += 1;
        self.drawer = false;
        self.mode_moved(was);
        self.drawer_focus = false;
    }

    /// A key while a list is open.
    /// On the way out of a plain screen (`TERM=dumb`, no alternate
    /// screen): closes the overlays drawn over the transcript (the command
    /// palette or any list, the keys overlay), so the last frame left in
    /// the scrollback has none of them above the exit lines. True when one
    /// was open and the frame needs drawing again.
    pub fn close_overlays_for_exit(&mut self) -> bool {
        let open = self.list.is_some()
            || self.keys_open
            || self.key_card.is_some()
            || self.deleg_card.is_some()
            || self.decide_card.is_some()
            || self.decision_pick.is_some();
        if open {
            self.list = None;
            self.keys_open = false;
            self.key_card = None;
            self.deleg_card = None;
            self.decide_card = None;
            self.decision_pick = None;
            self.decide_held = None;
            self.version += 1;
        }
        open
    }

    /// A key while the `@` list is open: typing narrows it (the input
    /// shows what was typed), Tab or Enter puts the selected path in,
    /// Esc leaves the text as typed, Backspace on nothing takes the `@`
    /// back.
    fn mention_key(&mut self, k: KeyEvent) -> PaneAction {
        let Some((base, files)) = self.mention.clone() else {
            self.list = None;
            return PaneAction::None;
        };
        let Some(l) = self.list.as_mut() else {
            self.mention = None;
            return PaneAction::None;
        };
        let close = |s: &mut Self, input: String| {
            s.list = None;
            s.mention = None;
            s.input = input;
            PaneAction::None
        };
        match k.code {
            KeyCode::Tab | KeyCode::Enter => {
                let picked = l.selected().filter(|r| r.enabled).map(|r| r.key.clone());
                match picked {
                    Some(p) => {
                        let vision = self
                            .model_images
                            .as_ref()
                            .is_some_and(|(m, on)| *on && m.get().0);
                        let word = if vision && crate::mention::is_image_name(&p) {
                            format!("{} {}", crate::attach::AT_IMAGE, crate::mention::quoted(&p))
                        } else {
                            format!("@{}", crate::mention::quoted(&p))
                        };
                        close(self, format!("{base}{word} "))
                    }
                    None => PaneAction::None,
                }
            }
            KeyCode::Esc => {
                let typed = format!("{base}@{}", l.filter);
                close(self, typed)
            }
            KeyCode::Backspace if l.filter.is_empty() => close(self, base),
            // `@image ` names an attachment: the list closes and the path
            // is typed after it.
            KeyCode::Char(' ') if l.filter == "image" => {
                close(self, format!("{base}{} ", crate::attach::AT_IMAGE))
            }
            _ => {
                let before = l.filter.clone();
                let _ = l.on_key(k);
                if l.filter != before {
                    let filter = l.filter.clone();
                    self.list = Some(crate::mention::list(&files, &filter));
                }
                self.input = format!("{base}@{}", self.list.as_ref().map_or("", |l| &l.filter));
                PaneAction::None
            }
        }
    }

    fn list_key(&mut self, k: KeyEvent) -> PaneAction {
        use crate::list::{ListKind, ListOutcome};
        self.version += 1;
        let Some(l) = self.list.as_mut() else {
            return PaneAction::None;
        };
        let kind = l.kind.clone();
        let plain = k.modifiers.difference(KeyModifiers::SHIFT).is_empty();
        if kind == ListKind::Palette && k.kind != KeyEventKind::Release {
            // Backspace on an empty filter leaves; a space takes the
            // selected command to the input for its argument.
            if k.code == KeyCode::Backspace && l.filter.is_empty() {
                self.list = None;
                return PaneAction::None;
            }
            if k.code == KeyCode::Char(' ') && plain {
                // No command matches: the space does nothing.
                if let Some(cmd) = l.selected().map(|r| r.key.clone()) {
                    self.list = None;
                    self.input = format!("{cmd} ");
                }
                return PaneAction::None;
            }
        }
        if kind == ListKind::Mention && k.kind != KeyEventKind::Release {
            return self.mention_key(k);
        }
        if k.code != KeyCode::Char('x') {
            self.forget_armed = None;
        }
        match l.on_key(k) {
            ListOutcome::Stay => PaneAction::None,
            ListOutcome::Close => {
                self.list = None;
                PaneAction::None
            }
            // `/effort`: a level the model cannot map is muted but still
            // picked (the footer then says `effort n/a`).
            ListOutcome::Pick(r) | ListOutcome::Denied(r) if kind == ListKind::Effort => {
                self.list = None;
                self.set_effort(r.key.parse().ok());
                PaneAction::Slash(format!("/effort {}", r.key))
            }
            // A model whose key (or AWS credentials) is missing is still
            // picked: the harness saves it and opens the "key needed" card.
            ListOutcome::Denied(r) if matches!(kind, ListKind::Model { .. }) && r.key_needed => {
                self.list = None;
                PaneAction::ListPick { kind, key: r.key }
            }
            ListOutcome::Denied(r) => {
                let label = if kind == ListKind::Provider {
                    r.label.clone()
                } else {
                    r.key.clone()
                };
                let line = if r.why.is_empty() {
                    crate::choices::not_in_build_line(&label)
                } else {
                    r.why.clone()
                };
                // The list stays open, so the reason goes into its footer
                // where it is seen, as well as into the transcript.
                if let Some(l) = self.list.as_mut() {
                    l.footer = vec![line.clone()];
                }
                self.items.push(Item::Info(line));
                PaneAction::None
            }
            // `x` forgets only when pressed twice on the same fact.
            ListOutcome::Key('x', r)
                if matches!(kind, ListKind::Memory | ListKind::Agents | ListKind::Notes) =>
            {
                if self.forget_armed.as_deref() == Some(r.key.as_str()) {
                    self.forget_armed = None;
                    self.hint = None;
                    match kind {
                        ListKind::Agents => {
                            let stopped = self.team.as_ref().is_some_and(|t| t.0.stop(&r.key));
                            // A stop is a notice; one that could
                            // not happen stays in the transcript.
                            if stopped {
                                self.notice(format!("agents: stopped {}", r.label));
                            } else {
                                self.items.push(Item::Info(format!(
                                    "agents: {} is not running",
                                    r.label
                                )));
                            }
                            if let Some(t) = &self.team {
                                let at = self.list.as_ref().map_or(0, |l| l.at);
                                let mut l = crate::choices::agents_list(&t.0.members());
                                l.at = at.min(l.rows.len().saturating_sub(1));
                                self.list = Some(l);
                            }
                            PaneAction::None
                        }
                        // The row goes now; the agent clears the note by its
                        // key (an unkeyed note has none to clear by).
                        ListKind::Notes => {
                            // The row carries the note's own key, never a
                            // position into notes that may have changed.
                            let note = r
                                .key
                                .strip_prefix(crate::choices::NOTE_KEY)
                                .filter(|k| !k.is_empty())
                                .map(str::to_string);
                            let Some(note) = note else {
                                self.items.push(Item::Info(
                                    "notes: only a note with a key clears from the list"
                                        .to_string(),
                                ));
                                return PaneAction::None;
                            };
                            if let Some(l) = self.list.as_mut() {
                                l.rows.retain(|row| row.key != r.key);
                                l.at = l.at.min(l.rows.len().saturating_sub(1));
                                if l.rows.is_empty() {
                                    self.list = None;
                                }
                            }
                            PaneAction::ListKey {
                                kind,
                                key: note,
                                ch: 'x',
                            }
                        }
                        _ => PaneAction::ListKey {
                            kind,
                            key: r.key,
                            ch: 'x',
                        },
                    }
                } else {
                    self.forget_armed = Some(r.key);
                    self.hint = Some(
                        match kind {
                            ListKind::Agents => "x again to stop",
                            ListKind::Notes => "x again to clear",
                            _ => "x again to forget",
                        }
                        .to_string(),
                    );
                    PaneAction::None
                }
            }
            // `/learn`: `a` applies the selected proposals.
            ListOutcome::Key('a', _) if kind == ListKind::Learn => {
                let picked: Vec<String> = self
                    .list
                    .as_ref()
                    .map(|l| {
                        l.rows
                            .iter()
                            .filter(|r| r.marked)
                            .map(|r| r.key.clone())
                            .collect()
                    })
                    .unwrap_or_default();
                if picked.is_empty() {
                    self.hint = Some("Enter selects a proposal first".to_string());
                    return PaneAction::None;
                }
                self.list = None;
                PaneAction::Slash(format!("/learn apply {}", picked.join(",")))
            }
            // `/mcp`: `e` on/off, `t` test, `r` then `y` removes.
            ListOutcome::Key(ch, r) if kind == ListKind::Mcp => {
                let armed = self.mcp_remove_armed.take();
                match ch {
                    'e' => {
                        let verb = if r.note.contains(" · disabled") {
                            "enable"
                        } else {
                            "disable"
                        };
                        self.list = None;
                        PaneAction::Slash(format!("/mcp {verb} {}", r.key))
                    }
                    't' => {
                        self.list = None;
                        PaneAction::Slash(format!("/mcp test {}", r.key))
                    }
                    'r' => {
                        self.hint = Some(format!("remove {}? y/n", r.key));
                        self.mcp_remove_armed = Some(r.key);
                        PaneAction::None
                    }
                    'y' if armed.as_deref() == Some(r.key.as_str()) => {
                        self.hint = None;
                        self.list = None;
                        PaneAction::Slash(format!("/mcp remove {}", r.key))
                    }
                    _ => {
                        if armed.is_some() {
                            self.hint = Some(format!("{} kept", r.key));
                        }
                        PaneAction::None
                    }
                }
            }
            ListOutcome::Key(ch, r) => PaneAction::ListKey {
                kind,
                key: r.key,
                ch,
            },
            ListOutcome::Pick(r) => match kind {
                ListKind::Provider => {
                    self.list = Some(self.model_overlay(Some(&r.key), true, ""));
                    PaneAction::None
                }
                ListKind::Palette => {
                    self.list = None;
                    self.note_command(&r.key);
                    PaneAction::Slash(r.key)
                }
                ListKind::Mode => {
                    self.list = None;
                    PaneAction::Slash(format!("/mode {}", r.key))
                }
                ListKind::Memory => {
                    self.items.push(Item::Info(shown(&r.label)));
                    PaneAction::None
                }
                ListKind::Compact => match r.key.as_str() {
                    "keep" => {
                        self.list = None;
                        self.input = "/compact keep ".to_string();
                        self.hint = Some("type the topic to keep, then Enter".to_string());
                        PaneAction::None
                    }
                    "auto" => {
                        self.list = Some(crate::choices::compact_pct_list(self.totals.soft_cap));
                        PaneAction::None
                    }
                    _ => {
                        self.list = None;
                        PaneAction::ListPick { kind, key: r.key }
                    }
                },
                ListKind::Audit => PaneAction::ListPick { kind, key: r.key },
                ListKind::Agents => {
                    let member = self.team.as_ref().and_then(|t| t.0.get(&r.key));
                    if let Some(m) = member {
                        let mut rows = vec![
                            m.line(),
                            format!("task · {}", crate::pane::one_line(&m.task)),
                        ];
                        match &m.result {
                            Some(res) => rows.extend(res.text.lines().map(govrun_tui::sanitize)),
                            None => rows.push("no answer yet".to_string()),
                        }
                        self.drawer_detail = Some((format!("Agent {}", m.name), rows));
                        self.list = None;
                        self.open_drawer();
                    }
                    PaneAction::None
                }
                ListKind::Precedent => {
                    if let Some(p) = r
                        .key
                        .parse::<usize>()
                        .ok()
                        .and_then(|i| self.precedent.get(i))
                    {
                        let mut rows = vec![format!(
                            "{} · {} · {}",
                            p.date,
                            p.outcome,
                            govrun_core::tokens_k(p.tokens)
                        )];
                        rows.push("read".to_string());
                        rows.extend(p.outline.iter().map(|o| format!("  {o}")));
                        if !p.blocked.is_empty() {
                            rows.push("blocked".to_string());
                            rows.extend(p.blocked.iter().map(|b| format!("  {b}")));
                        }
                        self.drawer_detail =
                            Some((format!("Precedent {}", one_line(&p.task)), rows));
                        self.list = None;
                        self.open_drawer();
                    }
                    PaneAction::None
                }
                ListKind::Notes => {
                    self.items.push(Item::Info(shown(&r.note)));
                    PaneAction::None
                }
                ListKind::Learn => {
                    if let Some(l) = self.list.as_mut() {
                        l.rows[l.at].marked = !l.rows[l.at].marked;
                    }
                    PaneAction::None
                }
                ListKind::Prices | ListKind::PricesApply => {
                    let Some(l) = self.list.as_mut() else {
                        return PaneAction::None;
                    };
                    match crate::prices_pane::on_pick(l, &r.key) {
                        crate::prices_pane::Step::Stay => PaneAction::None,
                        crate::prices_pane::Step::Slash(cmd) => {
                            self.list = None;
                            PaneAction::Slash(cmd)
                        }
                        crate::prices_pane::Step::Apply(key) => {
                            self.list = None;
                            PaneAction::ListPick { kind, key }
                        }
                    }
                }
                ListKind::Plans => {
                    self.list = None;
                    self.input = format!("/run {} ", r.key);
                    self.hint = Some("type the goal, then Enter".to_string());
                    PaneAction::None
                }
                _ => {
                    self.list = None;
                    PaneAction::ListPick { kind, key: r.key }
                }
            },
        }
    }

    /// Opens a list overlay (full screen).
    pub fn open_list(&mut self, l: crate::list::ListOverlay) {
        self.version += 1;
        self.close_overlays();
        self.list = Some(l);
    }

    /// Opens the "key needed" card in place of any list.
    pub fn open_key_card(&mut self, card: crate::keycard::KeyCard) {
        self.version += 1;
        self.close_overlays();
        self.list = None;
        self.picker = None;
        self.key_card = Some(card);
    }

    /// Opens the delegation card in place of any list or card.
    pub fn open_deleg_card(&mut self, card: crate::delegcard::DelegationCard) {
        self.version += 1;
        self.close_overlays();
        self.list = None;
        self.picker = None;
        self.key_card = None;
        self.deleg_card = Some(card);
    }

    /// Opens the `/decide` card in place of any list or card.
    pub fn open_decide_card(&mut self, card: crate::decidecard::DecideCard) {
        self.version += 1;
        self.close_overlays();
        self.list = None;
        self.picker = None;
        self.key_card = None;
        self.deleg_card = None;
        self.decision_pick = None;
        self.decide_card = Some(card);
    }

    /// Opens the decision list (`/decide model`) in place of any list or
    /// card; a `/decide` card set aside stays set aside.
    pub fn open_decision_pick(&mut self) {
        self.version += 1;
        self.close_overlays();
        self.list = None;
        self.picker = None;
        self.key_card = None;
        self.deleg_card = None;
        self.decide_card = None;
        let vars = self.key_vars.clone();
        let env = move |k: &str| match &vars {
            Some(m) => m.get(k).cloned(),
            // A key pasted for this session counts as set.
            None => govrun_core::session_keys::env_var(k),
        };
        let choice = self.files_root.as_deref().map(crate::setup::Choice::load);
        let decision_env = choice.as_ref().and_then(|c| c.decision_key_env.clone());
        self.decision_pick = Some(crate::decidelist::DecisionList::new(
            &govrun_provider::Catalog::for_user(),
            &env,
            &|d: &govrun_provider::DecisionInfo| {
                decision_env.clone().unwrap_or_else(|| d.key_env.clone())
            },
            self.decision.as_deref(),
        ));
    }

    /// A key on the decision list: Enter hands the pick to the harness;
    /// Esc closes it, and a `/decide` card set aside comes back.
    fn decision_pick_key(&mut self, k: KeyEvent) -> PaneAction {
        use crate::decidelist::PickKey;
        self.version += 1;
        let Some(card) = self.decision_pick.as_mut() else {
            return PaneAction::None;
        };
        match card.on_key(k) {
            PickKey::Stay => PaneAction::None,
            PickKey::Close => {
                self.decision_pick = None;
                if let Some(c) = self.decide_held.take() {
                    self.decide_card = Some(c);
                }
                PaneAction::None
            }
            PickKey::Pick(id) => {
                self.decision_pick = None;
                PaneAction::DecisionPick(id)
            }
        }
    }

    /// A key on the `/decide` card: Enter hands the question to the
    /// harness; Esc closes it.
    fn decide_card_key(&mut self, k: KeyEvent) -> PaneAction {
        use crate::decidecard::DecideKey;
        self.version += 1;
        let Some(card) = self.decide_card.as_mut() else {
            return PaneAction::None;
        };
        match card.on_key(k) {
            DecideKey::Stay => PaneAction::None,
            DecideKey::Close => {
                self.decide_card = None;
                PaneAction::None
            }
            DecideKey::Ask(a) => {
                // Kept aside: the harness brings it back when the model
                // cannot be asked, so the question is not lost.
                self.decide_held = self.decide_card.take();
                PaneAction::DecideAsk(a)
            }
            DecideKey::PickModel => {
                self.decide_held = self.decide_card.take();
                self.open_decision_pick();
                PaneAction::None
            }
        }
    }

    /// Opens `/model`'s list on its Decision models family (the first
    /// decision row selected).
    pub fn open_decision_list(&mut self) {
        let mut l = self.model_overlay(None, false, "");
        if let Some(i) = l
            .rows
            .iter()
            .position(|r| crate::choices::decision_of_key(&r.key).is_some())
        {
            l.at = i;
        }
        self.open_list(l);
    }

    /// A key on the delegation card: Enter hands the choice to the harness
    /// (which saves it to the user config); Esc closes it, nothing saved.
    fn deleg_card_key(&mut self, k: KeyEvent) -> PaneAction {
        use crate::delegcard::DelegKey;
        self.version += 1;
        let Some(card) = self.deleg_card.as_mut() else {
            return PaneAction::None;
        };
        match card.on_key(k) {
            DelegKey::Stay => PaneAction::None,
            DelegKey::Close => {
                self.deleg_card = None;
                PaneAction::DelegationKept
            }
            DelegKey::Save(d) => {
                self.deleg_card = None;
                PaneAction::SaveDelegation(d)
            }
        }
    }

    /// A key on the "key needed" card: Enter on a typed key hands it to
    /// the harness (never to the input, the transcript or the history);
    /// Esc closes the card, the pick stays saved.
    fn key_card_key(&mut self, k: KeyEvent) -> PaneAction {
        use crate::keycard::CardKey;
        self.version += 1;
        let Some(card) = self.key_card.as_mut() else {
            return PaneAction::None;
        };
        match card.on_key(k) {
            CardKey::Stay => PaneAction::None,
            // A key rejected at the start: Esc leaves, the input never
            // opens on a key the vendor refused.
            CardKey::Close if card.quits() => {
                self.key_card = None;
                PaneAction::Exit { interrupted: false }
            }
            CardKey::Close => {
                let line = card.cancel_line();
                self.key_card = None;
                self.items.push(Item::Info(line));
                PaneAction::None
            }
            // A rejected key's card stays until a key long enough to be
            // one is kept: the input never opens on the refused key.
            CardKey::Keep(key)
                if card.is_rejected()
                    && key.expose().trim().len() < govrun_core::session_keys::MIN_REDACT_LEN =>
            {
                self.items.push(Item::Info(format!(
                    "not kept · a key is at least {} characters",
                    govrun_core::session_keys::MIN_REDACT_LEN
                )));
                PaneAction::None
            }
            CardKey::Keep(key) => {
                let var = card.var().unwrap_or_default().to_string();
                let model = if card.decision {
                    format!("{}{}", crate::choices::DECISION_KEY, card.model)
                } else {
                    card.model.clone()
                };
                self.key_card = None;
                PaneAction::SessionKey { var, model, key }
            }
        }
    }

    /// Opens `/model`'s grouped list, prefiltered by `filter`.
    pub fn open_model_list(&mut self, filter: &str) {
        let l = self.model_overlay(None, false, filter);
        self.open_list(l);
    }

    /// `/model`'s list: the catalog with the user config's prices, keys
    /// read from the environment ([`PaneState::key_vars`] in tests) and
    /// the workspace choice's `key_env` for Anthropic and OpenAI.
    fn model_overlay(
        &self,
        only: Option<&str>,
        save: bool,
        filter: &str,
    ) -> crate::list::ListOverlay {
        let vars = self.key_vars.clone();
        let env = move |k: &str| match &vars {
            Some(m) => m.get(k).cloned(),
            // A key pasted for this session counts as set.
            None => govrun_core::session_keys::env_var(k),
        };
        let choice = self.files_root.as_deref().map(crate::setup::Choice::load);
        let decision_env = choice.as_ref().and_then(|c| c.decision_key_env.clone());
        crate::choices::model_list_full(
            &govrun_provider::Catalog::for_user(),
            &env,
            choice.as_ref().and_then(|c| c.key_env.as_deref()),
            &self.totals.model,
            only,
            save,
            filter,
            self.decision.as_deref(),
            &|d: &govrun_provider::DecisionInfo| {
                decision_env.clone().unwrap_or_else(|| d.key_env.clone())
            },
        )
    }

    /// Shows `level` in the footer at once (the loop's next totals
    /// confirm it): `effort –` for the default, `effort n/a` when the
    /// model cannot map the level.
    pub fn set_effort(&mut self, level: Option<govrun_provider::Effort>) {
        self.version += 1;
        self.totals.effort = level;
    }

    /// Opens `/effort`'s list: the default and the four levels.
    pub fn open_effort_list(&mut self) {
        let m = self.totals.effort_maps;
        let maps = [0, 1, 2, 3].map(|i| m & (1 << i) != 0);
        let l = crate::choices::effort_list(self.totals.effort, maps);
        self.open_list(l);
    }

    /// Opens `/agents`' list (a click on the agents strip): the team's
    /// members, as the command opens it.
    pub fn open_agents(&mut self) {
        let members = self
            .team
            .as_ref()
            .map(|t| t.0.members())
            .unwrap_or_default();
        if !members.is_empty() {
            self.open_list(crate::choices::agents_list(&members));
        }
    }

    /// Opens `/model`'s picker (full screen).
    pub fn open_picker(&mut self) {
        self.version += 1;
        self.close_overlays();
        self.picker = Some(Picker::new(&self.totals.model));
    }

    /// Handles one mouse event (full screen or a hosted tile). While the
    /// `/model` picker or a list is open it takes the mouse (see
    /// `overlay_mouse`); otherwise the wheel scrolls the transcript (or
    /// the drawer under the pointer), a click on a tool row expands it, a
    /// click in the drawer scrolls it.
    pub fn on_mouse(&mut self, m: MouseEvent) -> PaneAction {
        self.fold_scroll();
        let hits = self.hits.borrow().clone();
        let inside =
            |r: Rect| m.column >= r.x && m.column < r.right() && m.row >= r.y && m.row < r.bottom();
        if self.picker.is_some() || self.list.is_some() {
            return self.overlay_mouse(m, &hits);
        }
        // The command list: a click on a row is Enter on it, the wheel
        // over it moves the selection.
        if let Some(r) = hits.cmdlist.filter(|r| inside(*r))
            && self.cmd_pick().is_some()
        {
            match m.kind {
                MouseEventKind::Down(MouseButton::Left) => {
                    if let Some(Some(i)) = hits.cmdlist_rows.get((m.row - r.y) as usize) {
                        self.cl_at = *i;
                        self.cl_moved = true;
                        return self.cmd_enter();
                    }
                    return PaneAction::None;
                }
                MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                    self.cmd_move(m.kind == MouseEventKind::ScrollDown);
                    return PaneAction::None;
                }
                _ => {}
            }
        }
        let in_drawer = self.drawer && hits.drawer.is_some_and(inside);
        // A click outside the drawer (the transcript, the input) gives
        // the keys back to the input.
        if self.drawer_focus && !in_drawer && matches!(m.kind, MouseEventKind::Down(_)) {
            self.version += 1;
            self.drawer_focus = false;
        }
        match m.kind {
            MouseEventKind::ScrollUp if in_drawer => {
                self.drawer_scroll = self.drawer_scroll.saturating_sub(3);
            }
            MouseEventKind::ScrollDown if in_drawer => {
                self.drawer_scroll = (self.drawer_scroll + 3).min(hits.drawer_max);
            }
            MouseEventKind::ScrollUp => {
                self.scroll = self.scroll.saturating_add(3);
                self.clamp_scroll();
            }
            MouseEventKind::ScrollDown => self.scroll = self.scroll.saturating_sub(3),
            MouseEventKind::Down(MouseButton::Left)
                if in_drawer
                    && m.row >= hits.drawer_top
                    && hits
                        .drawer_rows
                        .get((m.row - hits.drawer_top) as usize)
                        .is_some_and(Option::is_some) =>
            {
                let at = (m.row - hits.drawer_top) as usize;
                if let Some(Some(stop)) = hits.drawer_rows.get(at) {
                    self.gov_select(Some(*stop));
                    self.gov_enter();
                }
            }
            MouseEventKind::Down(MouseButton::Left) if in_drawer => {
                let d = hits.drawer.unwrap_or_default();
                if m.row < d.y + d.height / 2 {
                    self.drawer_scroll = self.drawer_scroll.saturating_sub(5);
                } else {
                    self.drawer_scroll = (self.drawer_scroll + 5).min(hits.drawer_max);
                }
            }
            MouseEventKind::Down(MouseButton::Left) if hits.strip.is_some_and(inside) => {
                self.open_agents();
            }
            MouseEventKind::Drag(MouseButton::Left) if self.text_sel.is_some() => {
                return self.drag_select(m, &hits);
            }
            MouseEventKind::Up(MouseButton::Left) if self.text_sel.is_some() => {
                return self.release_select(&hits);
            }
            MouseEventKind::Down(MouseButton::Left) if inside(hits.transcript) => {
                if let Some(copy) = self.press_select(m, &hits) {
                    return copy;
                }
                let row = (m.row - hits.transcript.y) as usize;
                match hits.rows.get(row) {
                    // A fold's line: select the fold and open or close it.
                    Some(Some(o)) if o & FOLD_LINE != 0 => {
                        let first = o & !FOLD_LINE;
                        self.selected = Some(first);
                        self.fold_sel = true;
                        self.toggle_fold(first);
                    }
                    Some(Some(i)) => {
                        if let Some(Item::Tool(r)) = self.items.get_mut(*i) {
                            r.expanded = !r.expanded;
                            self.selected = Some(*i);
                            self.fold_sel = false;
                            self.version += 1;
                        }
                    }
                    _ => {}
                }
            }
            // A right press copies the message under the pointer and
            // selects it. The terminal's own menu stays a `/mouse off`
            // away (the harness holds the mouse while it is on).
            MouseEventKind::Down(MouseButton::Right) if inside(hits.transcript) => {
                let row = (m.row - hits.transcript.y) as usize;
                if let Some(Some(o)) = hits.rows.get(row)
                    && o & FOLD_LINE == 0
                {
                    let text = match self.items.get(*o) {
                        Some(Item::Tool(r)) => Some(crate::copy::tool_text(r, true)),
                        Some(other) => crate::copy::item_text(other),
                        None => None,
                    };
                    if let Some(t) = text {
                        self.selected = Some(*o);
                        self.fold_sel = false;
                        self.copy_armed = true;
                        self.version += 1;
                        return PaneAction::Copy(t);
                    }
                }
            }
            _ => {}
        }
        PaneAction::None
    }

    /// A press in the transcript starts a selection; a second press on
    /// the same cell selects the word under it, a third the line (both
    /// copied at once). The next press clears an older highlight.
    fn press_select(&mut self, m: MouseEvent, hits: &Hits) -> Option<PaneAction> {
        let t = hits.transcript;
        let at = (hits.top + (m.row - t.y) as usize, m.column - t.x);
        let now = self.now();
        let count = match self.last_press {
            Some((when, pos, n))
                if pos == at
                    && now.saturating_duration_since(when) < Duration::from_millis(400) =>
            {
                n % 3 + 1
            }
            _ => 1,
        };
        self.last_press = Some((now, at, count));
        self.version += 1;
        let line =
            at.0.checked_sub(hits.lines_from)
                .and_then(|i| hits.lines.get(i))
                .cloned()
                .unwrap_or_default();
        let span = match count {
            2 => word_at(&line, at.1),
            3 => Some((
                0,
                unicode_width::UnicodeWidthStr::width(line.as_str()).saturating_sub(1) as u16,
            )),
            _ => None,
        };
        match span {
            Some((c0, c1)) => {
                let sel = TextSel {
                    a: (at.0, c0),
                    b: (at.0, c1),
                    dragging: false,
                };
                self.text_sel = Some(sel);
                let text = range_text(&hits.lines, hits.lines_from, sel.a, sel.b);
                (!text.is_empty()).then_some(PaneAction::Copy(text))
            }
            None => {
                self.text_sel = Some(TextSel {
                    a: at,
                    b: at,
                    dragging: false,
                });
                None
            }
        }
    }

    /// A drag extends the selection; past the transcript's top or bottom
    /// it scrolls one row and extends with it.
    fn drag_select(&mut self, m: MouseEvent, hits: &Hits) -> PaneAction {
        let t = hits.transcript;
        let Some(sel) = self.text_sel.as_mut() else {
            return PaneAction::None;
        };
        let col = m.column.saturating_sub(t.x).min(t.width.saturating_sub(1));
        let line = if m.row < t.y {
            self.scroll = self.scroll.saturating_add(1);
            hits.top.saturating_sub(1)
        } else if m.row >= t.bottom() {
            self.scroll = self.scroll.saturating_sub(1);
            hits.top + t.height as usize
        } else {
            hits.top + (m.row - t.y) as usize
        };
        sel.b = (line, col);
        sel.dragging = true;
        self.clamp_scroll();
        self.version += 1;
        PaneAction::None
    }

    /// The release after a drag copies the selection (the highlight stays
    /// until Esc or the next click); a release without a drag clears it.
    fn release_select(&mut self, hits: &Hits) -> PaneAction {
        let Some(sel) = self.text_sel else {
            return PaneAction::None;
        };
        if !sel.dragging || sel.a == sel.b {
            if sel.a == sel.b {
                self.text_sel = None;
                self.version += 1;
            }
            return PaneAction::None;
        }
        self.text_sel = Some(TextSel {
            dragging: false,
            ..sel
        });
        let text = range_text(&hits.lines, hits.lines_from, sel.a, sel.b);
        if text.is_empty() {
            PaneAction::None
        } else {
            PaneAction::Copy(text)
        }
    }

    /// The mouse while the picker or a list is open: the wheel moves the
    /// selection, a click on a row picks it as Enter does, a click
    /// outside closes the overlay as Esc does. Nothing reaches the
    /// transcript under it.
    fn overlay_mouse(&mut self, m: MouseEvent, hits: &Hits) -> PaneAction {
        let inside =
            |r: Rect| m.column >= r.x && m.column < r.right() && m.row >= r.y && m.row < r.bottom();
        let row_in = |r: Rect, rows: &[Option<usize>]| -> Option<usize> {
            if !inside(r) {
                return None;
            }
            rows.get((m.row - r.y) as usize).copied().flatten()
        };
        let wheel = match m.kind {
            MouseEventKind::ScrollUp => Some(false),
            MouseEventKind::ScrollDown => Some(true),
            _ => None,
        };
        let click = m.kind == MouseEventKind::Down(MouseButton::Left);
        if let Some(p) = &mut self.picker {
            let over = hits.picker.is_some_and(inside);
            if let Some(forward) = wheel {
                if over {
                    self.version += 1;
                    p.wrap_step(forward);
                }
                return PaneAction::None;
            }
            if !click {
                return PaneAction::None;
            }
            if !over {
                self.version += 1;
                self.picker = None;
                return PaneAction::None;
            }
            let at = hits
                .picker
                .and_then(|r| row_in(r, &hits.picker_rows))
                .filter(|i| p.rows.get(*i).is_some_and(|r| r.runnable));
            if let Some(i) = at {
                self.version += 1;
                p.at = i;
                let id = p.rows[i].id.clone();
                self.picker = None;
                return PaneAction::Slash(format!("/model {id}"));
            }
            return PaneAction::None;
        }
        if let Some(l) = &mut self.list {
            let over = hits.list.is_some_and(inside);
            if let Some(forward) = wheel {
                if over {
                    self.version += 1;
                    l.step(forward);
                }
                return PaneAction::None;
            }
            if !click {
                return PaneAction::None;
            }
            if !over {
                self.version += 1;
                self.list = None;
                return PaneAction::None;
            }
            let at = hits
                .list
                .and_then(|r| row_in(r, &hits.list_rows))
                .filter(|i| *i < l.rows.len() && l.selectable(*i));
            if let Some(i) = at {
                l.at = i;
                return self.list_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            }
        }
        PaneAction::None
    }

    fn enter(&mut self) -> PaneAction {
        if self.input.trim().is_empty() {
            self.input.clear();
            if let Some(i) = self.selected {
                if self.fold_sel {
                    self.toggle_fold(i);
                } else if let Some(Item::Tool(r)) = self.items.get_mut(i) {
                    r.expanded = !r.expanded;
                    self.version += 1;
                }
            }
            return PaneAction::None;
        }
        let text = self.input.trim().to_string();
        // `cd <folder>` alone, a folder that exists: the user means
        // `/cd`, which moves the session (the model cannot).
        // Mid-turn the line steers the model as any other.
        let text = if self.running {
            text
        } else {
            let home = govrun_core::paths::user_home();
            crate::cd::bare_cd(&text, self.files_root.as_deref(), home.as_deref()).unwrap_or(text)
        };
        // `!` alone runs nothing: the hint says what it does.
        if text == "!" {
            self.hint = Some(govrun_agent::user_run::RUN_HINT.to_string());
            return PaneAction::None;
        }
        // A bare image path sent alone is offered as an attachment first;
        // Enter again attaches it, Esc keeps it as text.
        if let Some((offered, path)) = self.attach_offer.take() {
            if offered == text {
                self.input.clear();
                self.hint = None;
                return PaneAction::Attach(path);
            }
        }
        if self.attach_declined.as_deref() != Some(text.as_str())
            && let Some(root) = self.files_root.as_deref()
            && let Some(path) = crate::attach::bare_image_path(&text, root)
        {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            self.hint = Some(attach_offer_hint(&name));
            self.attach_offer = Some((text, path));
            return PaneAction::None;
        }
        self.attach_declined = None;
        // While a turn runs a line waits for its next step (steering); a
        // `!<command>` line too, run there before the model call.
        if !text.starts_with('/') && self.running {
            if !self.steer.push(&text) {
                self.hint = Some(format!(
                    "{} lines queued already · Esc takes the last back",
                    govrun_agent::STEER_MAX
                ));
                return PaneAction::None;
            }
            self.input.clear();
            self.history_pos = None;
            self.selected = None;
            self.fold_sel = false;
            self.remember(&text);
            self.queued.push(text);
            self.version += 1;
            self.scroll = 0;
            self.scroll_grown.set(0);
            // An open ask is answered on an empty line only: typed text
            // never allows a call.
            self.hint = Some(if self.ask.is_some() {
                STEER_ASK_HINT.to_string()
            } else {
                STEER_HINT.to_string()
            });
            return PaneAction::None;
        }
        self.input.clear();
        self.history_pos = None;
        self.hint = None;
        // A sent line lets go of the selected row.
        self.selected = None;
        self.fold_sel = false;
        self.remember(&text);
        self.note_command(&text);
        if text.starts_with('/') {
            PaneAction::Slash(text)
        } else if let Some(command) = govrun_agent::user_run::run_command(&text) {
            PaneAction::Run(command.to_string())
        } else {
            // A `!` paste of several lines runs nothing: it is a message.
            if text.starts_with(govrun_agent::user_run::RUN_PREFIX) {
                self.hint = Some(govrun_agent::user_run::ONE_LINE_HINT.to_string());
            }
            PaneAction::Submit(text)
        }
    }

    fn select_tool(&mut self, forward: bool) {
        // Folds are one stop; their rows are stops only while open.
        let stops: Vec<(Vec<usize>, bool)> = transcript_order(self)
            .into_iter()
            .filter_map(|e| match e {
                Entry::Fold(rows) => Some((rows, true)),
                Entry::Item(n) if matches!(self.items[n], Item::Tool(_)) => Some((vec![n], false)),
                Entry::Item(_) => None,
            })
            .collect();
        if stops.is_empty() {
            return;
        }
        let at = self.selected.and_then(|s| {
            stops
                .iter()
                .position(|(rows, fold)| *fold == self.fold_sel && rows.contains(&s))
        });
        let rows: Vec<(usize, bool)> = stops.iter().map(|(r, f)| (r[0], *f)).collect();
        let next = match (at, forward) {
            (None, true) => rows.len() - 1,
            (None, false) => 0,
            (Some(p), true) => (p + rows.len() - 1) % rows.len(),
            (Some(p), false) => (p + 1) % rows.len(),
        };
        (self.selected, self.fold_sel) = (Some(rows[next].0), rows[next].1);
        self.copy_armed = true;
    }

    /// True when the drawer shows section `sec` open.
    pub fn sec_open(&self, sec: Sec) -> bool {
        self.gov_open.contains(&sec)
    }

    /// Opens a section (a call or an ask that needs a look); it stays
    /// open until the user closes it.
    fn open_sec(&mut self, sec: Sec) {
        if !self.sec_open(sec) {
            self.gov_open.push(sec);
        }
    }

    /// Opens or closes a drawer section.
    pub fn toggle_sec(&mut self, sec: Sec) {
        match self.gov_open.iter().position(|s| *s == sec) {
            Some(p) => {
                self.gov_open.remove(p);
            }
            None => self.gov_open.push(sec),
        }
        if sec == Sec::Timeline && !self.sec_open(sec) {
            self.leave_steps();
        }
    }

    /// The drawer's sections in order; AGENTS only with a team. Hosted
    /// (titled SUBAGENTS there, beside the view's own agents) only once a
    /// sub-agent or a plan run exists.
    pub fn gov_sections(&self) -> Vec<Sec> {
        let mut v = vec![Sec::Tools, Sec::Timeline];
        // Hidden while there are none: the harness's own agent is not one
        // of them (hosted or alone).
        let shown = match &self.team {
            None => false,
            Some(t) => !t.0.members().is_empty() || self.plan_line.is_some(),
        };
        if shown {
            v.push(Sec::Agents);
        }
        v.push(Sec::Context);
        // Hidden while no decision model is picked and none was asked.
        if self.decision.is_some() || !self.decisions.is_empty() {
            v.push(Sec::Decisions);
        }
        v.extend([Sec::Egress, Sec::Inbox]);
        // Hidden while none came: nothing is lost, a missed one is here.
        if !self.notices.is_empty() {
            v.push(Sec::Notices);
        }
        v
    }

    /// Keeps a decision call for the drawer (the newest
    /// [`DECISION_ROWS`]).
    pub fn push_decision(&mut self, row: DecisionRow) {
        self.decisions.push(row);
        if self.decisions.len() > DECISION_ROWS {
            let cut = self.decisions.len() - DECISION_ROWS;
            self.decisions.drain(..cut);
        }
    }

    /// The model the header and footer name: `<llm> + <decision>`.
    pub fn model_pair(&self, llm: &str) -> String {
        let pair = crate::setup::model_pair(llm, self.decision.as_deref());
        match (&self.decision, &self.decision_mode) {
            (Some(_), Some(mode)) if pair != llm => format!("{pair} · {mode}"),
            _ => pair,
        }
    }

    /// Where the drawer's cursor can stand: every header, and the shown
    /// turn's steps while TIMELINE is open.
    pub fn gov_stops(&self) -> Vec<Stop> {
        let mut v = Vec::new();
        for sec in self.gov_sections() {
            v.push(Stop::Header(sec));
            if sec == Sec::Timeline && self.sec_open(sec) {
                let n = self.shown_turn().map_or(0, |(t, _)| t.steps.len());
                v.extend((0..n).map(Stop::Step));
            }
            // The answered asks, newest first as the inbox lists them.
            if sec == Sec::Inbox && self.sec_open(sec) {
                v.extend((0..self.resolved.len()).rev().map(Stop::Answer));
            }
        }
        v
    }

    /// Puts the cursor on `at`; a step is also the timeline's selection.
    fn gov_select(&mut self, at: Option<Stop>) {
        self.gov_at = at;
        self.tl_sel = match at {
            Some(Stop::Step(i)) => Some(i),
            _ => None,
        };
    }

    /// Moves the cursor one stop, stopping at either end, and scrolls
    /// the drawer so the cursor stays in view.
    fn gov_move(&mut self, by: isize) {
        // From a stop that went away, Down lands on the one that took its
        // place and Up on the one before it.
        if self.gov_clamp() && by > 0 {
            self.gov_follow();
            return;
        }
        let stops = self.gov_stops();
        if stops.is_empty() {
            return;
        }
        let at = self.gov_at.and_then(|a| stops.iter().position(|s| *s == a));
        // Down on the last stop scrolls on, so every row under it shows.
        if by > 0 && at == Some(stops.len() - 1) {
            let max = self.hits.borrow().drawer_max;
            self.drawer_scroll = (self.drawer_scroll + by.unsigned_abs()).min(max);
            return;
        }
        let next = match at {
            None if by < 0 => stops.len() - 1,
            None => 0,
            Some(p) => (p as isize + by).clamp(0, stops.len() as isize - 1) as usize,
        };
        self.gov_select(Some(stops[next]));
        self.gov_follow();
    }

    /// A cursor on a stop that went away (AGENTS once the team is gone,
    /// a step of a closed timeline) moves to the nearest stop left: the
    /// next section, else TIMELINE.
    /// True when the cursor moved.
    fn gov_clamp(&mut self) -> bool {
        let Some(at) = self.gov_at else {
            return false;
        };
        let stops = self.gov_stops();
        if stops.contains(&at) {
            return false;
        }
        let next = match at {
            Stop::Header(sec) => {
                let all = [
                    Sec::Tools,
                    Sec::Timeline,
                    Sec::Agents,
                    Sec::Context,
                    Sec::Decisions,
                    Sec::Egress,
                    Sec::Inbox,
                    Sec::Notices,
                ];
                let from = all.iter().position(|s| *s == sec).unwrap_or(0);
                all[from..]
                    .iter()
                    .map(|s| Stop::Header(*s))
                    .find(|s| stops.contains(s))
            }
            Stop::Step(_) => None,
            Stop::Answer(_) => Some(Stop::Header(Sec::Inbox)).filter(|s| stops.contains(s)),
        };
        self.gov_select(Some(next.unwrap_or(Stop::Header(Sec::Timeline))));
        true
    }

    /// Scrolls the drawer so the cursor's line (as the last frame laid it
    /// out) is on screen.
    fn gov_follow(&mut self) {
        let (line, height, max) = {
            let h = self.hits.borrow();
            let line = self
                .gov_at
                .and_then(|a| h.drawer_all.iter().position(|o| *o == Some(a)));
            (line, h.drawer_height, h.drawer_max)
        };
        let (Some(line), true) = (line, height > 0) else {
            return;
        };
        // The last stop: its rows are the drawer's last, so the view goes
        // to the end when that keeps the cursor on screen.
        let last = self.gov_stops().last().copied();
        if self.gov_at.is_some() && self.gov_at == last && line >= max {
            self.drawer_scroll = max;
            return;
        }
        if line < self.drawer_scroll {
            self.drawer_scroll = line;
        } else if line >= self.drawer_scroll + height {
            self.drawer_scroll = (line + 1 - height).min(max);
        }
    }

    /// Enter on the cursor: a header opens or closes, a step or an
    /// answered ask opens. The inbox's header, with answers and none of
    /// them open, opens the newest one (the cursor goes to it).
    fn gov_enter(&mut self) {
        self.gov_clamp();
        match self.gov_at {
            Some(Stop::Header(Sec::Inbox))
                if !self.resolved.is_empty()
                    && self.ask.is_none()
                    && self.asks_waiting.is_empty()
                    && !(self.sec_open(Sec::Inbox) && !self.answers_open.is_empty()) =>
            {
                self.open_sec(Sec::Inbox);
                let newest = self.resolved.len() - 1;
                if !self.answers_open.contains(&newest) {
                    self.answers_open.push(newest);
                }
                self.gov_select(Some(Stop::Answer(newest)));
                self.gov_follow();
            }
            Some(Stop::Header(sec)) => self.toggle_sec(sec),
            Some(Stop::Answer(i)) => match self.answers_open.iter().position(|x| *x == i) {
                Some(at) => {
                    self.answers_open.remove(at);
                }
                None => self.answers_open.push(i),
            },
            Some(Stop::Step(i)) => match self.tl_open.iter().position(|x| *x == i) {
                Some(at) => {
                    self.tl_open.remove(at);
                }
                None => self.tl_open.push(i),
            },
            None => {}
        }
    }

    /// The steps changed under the cursor: it goes back to TIMELINE.
    fn leave_steps(&mut self) {
        if matches!(self.gov_at, Some(Stop::Step(_))) {
            self.gov_at = Some(Stop::Header(Sec::Timeline));
        }
        self.tl_sel = None;
    }

    /// Opens or closes the fold holding row `start`. A fold is open while
    /// any of its rows is in `folds_open`, so it stays open when an earlier
    /// call settles into it and its first row changes.
    pub fn toggle_fold(&mut self, start: usize) {
        let rows = transcript_order(self)
            .into_iter()
            .find_map(|e| match e {
                Entry::Fold(rows) if rows.contains(&start) => Some(rows),
                _ => None,
            })
            .unwrap_or_else(|| vec![start]);
        if self.fold_open(&rows) {
            self.folds_open.retain(|f| !rows.contains(f));
        } else {
            // Every row, so the fold stays open when its first row later
            // stands on its own line (blocked, `would …`).
            for r in rows {
                if !self.folds_open.contains(&r) {
                    self.folds_open.push(r);
                }
            }
        }
        self.version += 1;
    }

    /// The latest output line of the running call `call_id`, for the line
    /// under its row: kept at most four times a second.
    pub fn set_live_line(&mut self, call_id: &str, line: &str, now: Instant) {
        if self
            .live_out
            .get(call_id)
            .is_some_and(|(_, t)| now.saturating_duration_since(*t) < LIVE_EVERY)
        {
            return;
        }
        // Only a call still running takes a line (a late one is dropped).
        if !self
            .items
            .iter()
            .rev()
            .any(|i| matches!(i, Item::Tool(r) if r.call_id == call_id && r.verdict.is_none()))
        {
            return;
        }
        let line = one_line(&shown(line));
        if line.is_empty() {
            return;
        }
        self.live_out.insert(call_id.to_string(), (line, now));
        self.version += 1;
    }

    /// Whether the transcript draws every call as a row now. With no
    /// choice made ([`PaneState::transcript_auto`]) it is rows only while
    /// the governance drawer is off the screen; the drawer lists the
    /// calls, so the transcript beside it stays quiet.
    pub fn rows_now(&self) -> bool {
        if self.transcript_auto {
            !self.drawer
        } else {
            self.transcript_rows
        }
    }

    /// What bare `/transcript` says: the mode and where it came from.
    pub fn transcript_status(&self) -> String {
        let line = transcript_line(self.rows_now());
        if self.transcript_auto {
            format!(
                "{line} · default: quiet while the drawer shows, rows without it · /transcript rows or quiet saves your choice"
            )
        } else {
            format!("{line} · your config")
        }
    }

    /// The drawing changed with the mode (the drawer came or went under
    /// the default): a selected row a quiet transcript does not draw gives
    /// way.
    fn mode_moved(&mut self, was: bool) {
        if self.rows_now() != was {
            self.fold_sel = false;
            // The two layouts differ in height: an offset kept from one
            // would land elsewhere in the other, so the reader goes to the
            // bottom (anchoring across layouts is not cheap).
            self.scroll = 0;
            self.scroll_grown.set(0);
            self.scroll_seen.set(None);
            self.version += 1;
            self.settle_selection();
        }
    }

    /// `/transcript rows` (`true`) or `quiet`: how tool calls show in the
    /// transcript. The items stay as they are; only the drawing changes.
    pub fn set_transcript_rows(&mut self, rows: bool) {
        let was = self.rows_now();
        self.transcript_rows = rows;
        self.transcript_auto = false;
        self.mode_moved(was);
    }

    /// True when the fold of `rows` is shown open.
    pub(crate) fn fold_open(&self, rows: &[usize]) -> bool {
        rows.iter().any(|r| self.folds_open.contains(r))
    }

    /// A selected row that a closed fold now hides: the fold takes the
    /// selection (the next Enter opens it).
    fn settle_selection(&mut self) {
        let Some(sel) = self.selected else {
            return;
        };
        if self.fold_sel {
            return;
        }
        let hidden = transcript_order(self).into_iter().any(|e| match e {
            Entry::Fold(rows) => rows.contains(&sel) && !self.fold_open(&rows),
            Entry::Item(_) => false,
        });
        if hidden {
            self.fold_sel = true;
            self.version += 1;
        }
    }

    /// Load the recently used commands once (`.govrun/commands-mru`).
    fn load_mru(&mut self) {
        if !self.mru_loaded
            && let Some(root) = self.files_root.as_deref()
        {
            self.mru = slash::mru_load(root);
            self.mru_loaded = true;
        }
    }

    /// A `/` command was sent: it becomes the most recently used.
    fn note_command(&mut self, text: &str) {
        let Some(name) = text
            .split_whitespace()
            .next()
            .filter(|n| n.starts_with('/'))
        else {
            return;
        };
        self.load_mru();
        self.mru.retain(|m| m != name);
        self.mru.push(name.to_string());
        if self.mru.len() > slash::MRU_MAX {
            self.mru.drain(..self.mru.len() - slash::MRU_MAX);
        }
        if let Some(root) = self.files_root.as_deref() {
            slash::mru_save(root, &self.mru);
        }
    }

    /// The command list for the input, with its selection and first
    /// shown row: commands while the input is `/` and a name, words
    /// after `/mode ` and the like. `None` when the input leaves the `/`
    /// prefix or matches nothing, an overlay is open, or Esc closed it.
    pub fn cmd_list(&self) -> Option<(crate::cmdlist::View, Option<usize>, usize)> {
        use crate::cmdlist::Kind;
        if self.cl_closed || self.list.is_some() || self.picker.is_some() {
            return None;
        }
        let v = crate::cmdlist::view(&self.input, &self.mru)?;
        let at = self.cl_at.min(v.rows.len() - 1);
        let top = crate::cmdlist::window(at, self.cl_top, v.rows.len());
        let unpicked = v.kind == Kind::Info
            || (v.kind == Kind::Words && v.head == self.input && !self.cl_moved);
        Some((v, (!unpicked).then_some(at), top))
    }

    /// [`Self::cmd_list`] when it has rows to pick (not the one-row
    /// reminder of a command's arguments).
    fn cmd_pick(&self) -> Option<(crate::cmdlist::View, Option<usize>)> {
        self.cmd_list()
            .filter(|(v, _, _)| v.kind != crate::cmdlist::Kind::Info)
            .map(|(v, at, _)| (v, at))
    }

    /// `↑/↓` on the list: the selection moves, round at the ends, the
    /// window following it. With nothing selected, ↓ picks the first.
    fn cmd_move(&mut self, down: bool) {
        if let Some((v, at)) = self.cmd_pick() {
            let n = v.rows.len();
            self.cl_at = match (at, down) {
                (None, true) => 0,
                (None, false) => n - 1,
                (Some(at), true) => (at + 1) % n,
                (Some(at), false) => (at + n - 1) % n,
            };
            self.cl_moved = true;
            self.cl_top = crate::cmdlist::window(self.cl_at, self.cl_top, n);
            self.version += 1;
        }
    }

    /// The input with row `at` of `v` in place of the word being typed,
    /// and whether it still takes more (a command that needs an argument,
    /// a word with words or arguments of its own, or one that does not
    /// parse alone).
    fn cmd_text(v: &crate::cmdlist::View, at: usize) -> (String, bool) {
        let r = v.rows[at];
        if v.kind == crate::cmdlist::Kind::Commands {
            return (r.name.to_string(), slash::needs_arg(r.name));
        }
        let text = format!("{}{}", v.head, r.name);
        let more = !r.hint.is_empty()
            || !slash::arg_words(&text).is_empty()
            || slash::parse(&text).is_err();
        (text, more)
    }

    /// Puts `text` in the input as if typed: the list follows it.
    fn cmd_set(&mut self, text: String) {
        self.input = text;
        self.cl_seen = self.input.clone();
        self.cl_at = 0;
        self.cl_top = 0;
        self.cl_closed = false;
        self.cl_moved = false;
        self.version += 1;
    }

    /// Tab: the selected row goes in the input, a space after a command
    /// (the list goes on to its words) or after a word that takes more.
    fn cmd_fill(&mut self) {
        let Some((v, at)) = self.cmd_pick() else {
            return;
        };
        // A form row (`<what to achieve>`) inserts nothing: the cursor
        // stays after the space for the text.
        if v.rows[at.unwrap_or(0)].is_hint() {
            self.cmd_set(v.head);
            return;
        }
        let (mut text, more) = Self::cmd_text(&v, at.unwrap_or(0));
        if v.kind == crate::cmdlist::Kind::Commands || more {
            text.push(' ');
        }
        self.cmd_set(text);
    }

    /// Enter on the selected row: it runs when it takes nothing more,
    /// else it goes in the input with a space for the argument.
    fn cmd_enter(&mut self) -> PaneAction {
        let Some((v, Some(at))) = self.cmd_pick() else {
            return self.enter();
        };
        if v.rows[at].is_hint() {
            self.cmd_set(v.head);
            return PaneAction::None;
        }
        let (text, mut more) = Self::cmd_text(&v, at);
        // The word typed out in full (`/decide delegate`, `/mode
        // enforce`) runs as typed unless it still needs an argument.
        if v.kind == crate::cmdlist::Kind::Words && text == self.input.trim_end() {
            more = v.rows[at].hint.starts_with('<');
        }
        if more {
            self.cmd_set(format!("{text} "));
            return PaneAction::None;
        }
        self.input = text;
        self.enter()
    }

    /// Typing: `↑/↓` walk the history instead of the ask list or drawer.
    fn recall_wins(&self) -> bool {
        !self.input.is_empty() || self.history_pos.is_some()
    }

    fn end_walk(&mut self) {
        if self.history_pos.take().is_some() {
            self.hint = None;
        }
        self.history_draft = None;
    }

    /// Load `.govrun/history` of the start folder.
    pub fn load_history(&mut self) {
        if let Some(root) = self.files_root.as_deref() {
            self.history = crate::history::load(root);
        }
        self.history_pos = None;
        self.history_draft = None;
    }

    /// Remember a sent line (typed text only) and save the list.
    fn remember(&mut self, text: &str) {
        if !crate::history::storable(text) || self.history.last().map(String::as_str) == Some(text)
        {
            return;
        }
        self.history.push(text.to_string());
        if self.history.len() > crate::history::MAX {
            self.history
                .drain(..self.history.len() - crate::history::MAX);
        }
        if let Some(root) = self.files_root.as_deref() {
            crate::history::save(root, &self.history);
        }
    }

    pub fn clear_history(&mut self) {
        self.history.clear();
        if let Some(root) = self.files_root.as_deref() {
            crate::history::clear(root);
        }
    }

    fn recall(&mut self, older: bool) {
        if self.history_pos.is_none() {
            if !older || self.history.is_empty() {
                return;
            }
            self.history_prefix = self.input.clone();
            self.history_draft = Some(self.input.clone());
        }
        let prefix = self.history_prefix.clone();
        let hits: Vec<usize> = (0..self.history.len())
            .filter(|&i| self.history[i].starts_with(prefix.as_str()))
            .collect();
        let next = match (self.history_pos, older) {
            (None, _) => hits.last().copied(),
            (Some(p), true) => hits.iter().rev().find(|&&i| i < p).copied().or(Some(p)),
            (Some(p), false) => hits.iter().find(|&&i| i > p).copied(),
        };
        match next {
            Some(i) => {
                self.history_pos = Some(i);
                self.input = self.history[i].clone();
                let k = hits.iter().position(|&h| h == i).map_or(0, |k| k + 1);
                self.hint = Some(format!(
                    "history {k}/{} · ↑ older · ↓ newer · Enter sends",
                    hits.len()
                ));
            }
            None => {
                // Past the newest: back to what was being typed.
                self.input = self.history_draft.take().unwrap_or_default();
                self.history_pos = None;
                self.hint = None;
            }
        }
    }
}

// ---- colour -------------------------------------------------------------

// One value per role, named once in `govrun_tui::theme`: three
// text tones, three state colours (allow, ask, block), one accent for
// the header's `◆`. The terminal's own background is never painted;
// BG_CARD only under the drawer, lists and overlays; BG_SELECTED only
// under the selected row. Muted is a colour, never `dim`.
pub(crate) use govrun_tui::theme::{
    ACCENT, ALLOW as SUCCESS, ASK as WARNING, BG_CARD, BG_SELECTED, BLOCK as DANGER, BORDER, MUTED,
    ON_STATE, SECONDARY, TEXT,
};

/// Styles with colour, or plain ones when colour is off. Every colour
/// passes through [`govrun_tui::theme::themed`], so the light theme
/// swaps each role for its light value.
#[derive(Debug, Clone, Copy)]
pub struct Pal(pub bool);

impl Pal {
    pub(crate) fn fg(self, c: Color) -> Style {
        if self.0 {
            Style::default().fg(govrun_tui::theme::themed(c))
        } else {
            Style::default()
        }
    }
    pub(crate) fn bold(self, c: Color) -> Style {
        if self.0 {
            Style::default()
                .fg(govrun_tui::theme::themed(c))
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        }
    }
    /// Background `c` (plain when colour is off).
    pub(crate) fn bg(self, c: Color) -> Style {
        if self.0 {
            Style::default().bg(govrun_tui::theme::themed(c))
        } else {
            Style::default()
        }
    }
    /// Foreground `f` on background `b`.
    pub(crate) fn on(self, f: Color, b: Color) -> Style {
        self.fg(f).patch(self.bg(b))
    }
}

/// The colour band of a context reading: under 60 % muted, 60 to 85 %
/// warning, above 85 % danger.
pub fn context_band(pct: u32) -> &'static str {
    if pct > 85 {
        "danger"
    } else if pct >= 60 {
        "warning"
    } else {
        "muted"
    }
}

/// The percentage in a context line (`CONTEXT ▓▓░░ 41% · …`).
pub fn context_pct_of(line: &str) -> Option<u32> {
    let before = line.split('%').next()?;
    let digits: String = before
        .chars()
        .rev()
        .take_while(char::is_ascii_digit)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    digits.parse().ok()
}

/// The one line a turn stopped with Ctrl-C leaves in the transcript.
pub const INTERRUPTED: &str = govrun_agent::TURN_STOPPED_BY_YOU;

/// The loop's own note for a turn stopped with Ctrl-C (this wording or
/// an older one).
fn is_interrupted_note(t: &str) -> bool {
    matches!(
        t.trim(),
        "turn stopped: interrupted"
            | "turn interrupted"
            | "interrupted"
            | "stopped by you"
            | "turn stopped: stopped by you"
            | "turn stopped: stopped_by_you"
            | INTERRUPTED
    )
}

/// A context size as the meter shows it: `82k` from a thousand tokens,
/// `336 tokens` below (where `0k` would say nothing), `0` for none; built
/// on [`govrun_core::tokens_text`], so every screen reads alike.
pub fn tokens_text(n: u64) -> String {
    match n {
        0 => "0".to_string(),
        1..=999 => format!("{n} tokens"),
        _ => govrun_core::tokens_text(n),
    }
}

/// `<used> of <window>` for the meter: `260 tokens of 1M`, `82k of 200k`,
/// `0 tokens of 1M` before the first call; never `0k`, never `1000k`.
pub fn context_tokens(used: u64, window: u64) -> String {
    let used = match used {
        0 => "0 tokens".to_string(),
        n => tokens_text(n),
    };
    format!("{used} of {}", govrun_core::tokens_text(window))
}

/// `CONTEXT ▓▓▓▓░░░░░░ 41%`: the meter's bar and share.
pub fn context_bar(pct: u64) -> String {
    let filled = (pct.div_ceil(10).min(10)) as usize;
    format!(
        "Context {}{} {pct}%",
        "▓".repeat(filled),
        "░".repeat(10 - filled)
    )
}

/// `1 turn`, `2 turns`: a count and its noun, singular for one.
pub fn plural(n: impl Into<u64>, one: &str, many: &str) -> String {
    let n = n.into();
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The calls counted by mode, one rule for every line the pane shows or
/// prints: observed `N recorded`; enforced `N checked · M blocked`. An
/// observed session names blocks only when one happened (a hook or an
/// unreachable gate can block without enforcement).
pub fn count_text(enforced: bool, checked: u64, blocked: u64) -> String {
    if enforced {
        format!("{checked} checked · {blocked} blocked")
    } else if blocked > 0 {
        format!("{checked} recorded · {blocked} blocked")
    } else {
        format!("{checked} recorded")
    }
}

/// One row of the spend breakdown (`/cost`, the drawer, the receipt):
/// its label, indented two columns per nesting level, and its figure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpendRow {
    pub label: String,
    pub micro: u64,
    /// A subagent still going: `running` follows its figure.
    pub running: bool,
}

/// The subagents' rows in start order, each under its parent, nested ones
/// indented; a name taken before reads `name (2)`. The rows pruned off
/// the team's list are one `earlier sub-agents (N)` row.
pub fn child_spend_rows(s: &PaneState) -> Vec<SpendRow> {
    let Some(team) = &s.team else {
        return Vec::new();
    };
    let (rows, pruned, pruned_n) = team.0.children_spend();
    let ids: std::collections::HashSet<uuid::Uuid> = rows.iter().map(|r| r.id).collect();
    let mut out = Vec::new();
    let mut seen: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    // Depth first from the top: a row whose parent is not listed (the
    // session's own agent, or a pruned row) starts a branch.
    fn walk(
        rows: &[govrun_team::ChildSpend],
        parent: Option<uuid::Uuid>,
        level: usize,
        ids: &std::collections::HashSet<uuid::Uuid>,
        seen: &mut std::collections::HashMap<String, u32>,
        out: &mut Vec<SpendRow>,
    ) {
        for r in rows.iter().filter(|r| match parent {
            Some(p) => r.parent == Some(p),
            None => r.parent.is_none_or(|p| !ids.contains(&p)),
        }) {
            let name = shown(&r.name);
            let n = seen.entry(name.clone()).or_insert(0);
            *n += 1;
            let name = if *n > 1 {
                format!("{name} ({n})")
            } else {
                name
            };
            out.push(SpendRow {
                label: format!("{}{name}", "  ".repeat(level)),
                micro: r.cost_micro_usd,
                running: r.running,
            });
            walk(rows, Some(r.id), level + 1, ids, seen, out);
        }
    }
    walk(&rows, None, 0, &ids, &mut seen, &mut out);
    if pruned_n > 0 {
        out.push(SpendRow {
            label: format!("earlier sub-agents ({pruned_n})"),
            micro: pruned,
            running: false,
        });
    }
    out
}

/// `main $0.27 · sub-agents $1.58 (5) · summarizer $0.00 · total $1.85`.
pub fn spend_split_line(s: &PaneState) -> String {
    let usd = govrun_core::money::usd_text;
    let n = s.team.as_ref().map_or(0, |t| t.0.children_count());
    format!(
        "main {} · sub-agents {} ({n}) · summarizer {} · total {}",
        usd(s.main_spend_micro_usd()),
        usd(s.children_spend_micro_usd()),
        usd(s.totals.summarizer_micro_usd),
        usd(s.spend_micro_usd())
    )
}

/// The breakdown as aligned lines: `main`, each subagent by name (nested
/// ones indented, running ones marked), `summarizer`, then `total`. With
/// `cap`, at most that many subagent rows, then `+N more · /cost shows
/// all`.
pub fn spend_breakdown_lines(s: &PaneState, cap: Option<usize>) -> Vec<String> {
    let mut rows = vec![SpendRow {
        label: "main".to_string(),
        micro: s.main_spend_micro_usd(),
        running: false,
    }];
    let children = child_spend_rows(s);
    let more = cap.map_or(0, |c| children.len().saturating_sub(c));
    rows.extend(children.into_iter().take(cap.unwrap_or(usize::MAX)));
    rows.push(SpendRow {
        label: "summarizer".to_string(),
        micro: s.totals.summarizer_micro_usd,
        running: false,
    });
    rows.push(SpendRow {
        label: "total".to_string(),
        micro: s.spend_micro_usd(),
        running: false,
    });
    let width = rows.iter().map(|r| r.label.width()).max().unwrap_or(0);
    let mut out: Vec<String> = rows
        .iter()
        .map(|r| {
            let pad = " ".repeat(width - r.label.width());
            let mut l = format!("{}{pad} {}", r.label, govrun_core::money::usd_text(r.micro));
            if r.running {
                l.push_str(" running");
            }
            l
        })
        .collect();
    if more > 0 {
        let total = out.pop().unwrap_or_default();
        let summ = out.pop().unwrap_or_default();
        out.push(format!("+{more} more · /cost shows all"));
        out.push(summ);
        out.push(total);
    }
    out
}

/// The spend as every line shows it ([`govrun_core::money::usd_text`]),
/// or `price unknown` for a model without a catalog price.
pub fn spend_text(s: &PaneState) -> String {
    if s.totals.priced {
        govrun_core::money::usd_text(s.spend_micro_usd())
    } else {
        "price unknown".to_string()
    }
}

/// The spend on the row under the input: `$0.42 of $2.00` with a
/// session budget, else [`spend_text`].
pub fn footer_spend_text(s: &PaneState) -> String {
    match s.totals.budget.spend_text(s.budget_spent()) {
        Some(t) if s.totals.priced => t,
        _ => spend_text(s),
    }
}

/// `saved ≈ $0.12` on the row under the input, above half a cent.
pub fn saved_text(s: &PaneState) -> Option<String> {
    s.totals.savings.footer_text()
}

/// Calls the gate blocked, for the counts.
/// The safety floor's blocks this session: its own rows reading
/// `floor · <category> · blocked`.
pub fn floor_blocks(s: &PaneState) -> u64 {
    s.items
        .iter()
        .filter(|i| matches!(i, Item::Note(NoteKind::Floor, t) if t.ends_with(" · blocked")))
        .count() as u64
}

pub fn blocked_calls(s: &PaneState) -> u64 {
    s.items
        .iter()
        .filter(|i| matches!(i, Item::Tool(r) if row_blocked(r)))
        .count() as u64
}

/// A call the gate stopped. An ask cut by an interrupt (`not run ·
/// interrupted`) is not a block: the call stays checked, as the audit,
/// the column and `govrun agents` count it.
pub(crate) fn row_blocked(r: &ToolRow) -> bool {
    r.verdict.as_deref() == Some("blocked")
}

/// Calls counted by [`count_text`]'s rule, as the audit counts them.
pub fn checked_calls(s: &PaneState) -> u64 {
    u64::from(s.recorded)
}

/// The session's calls by mode ([`count_text`]).
pub fn calls_text(s: &PaneState) -> String {
    count_text(s.info.enforced, u64::from(s.recorded), blocked_calls(s))
}

/// The one highlight a selected row takes, whatever its parts' colours:
/// a BG_SELECTED band under body text, or reversed without colour (the
/// `NO_COLOR` path is unchanged).
pub(crate) fn highlight(p: Pal) -> Style {
    if p.0 {
        p.on(TEXT, BG_SELECTED)
    } else {
        Style::default().add_modifier(Modifier::REVERSED)
    }
}

/// The selected row's first span (its `▸` marker): the band, the marker
/// in the text tone and bold (the accent is the header's `◆` alone).
pub(crate) fn highlight_lead(p: Pal) -> Style {
    if p.0 {
        p.on(TEXT, BG_SELECTED).add_modifier(Modifier::BOLD)
    } else {
        Style::default().add_modifier(Modifier::REVERSED)
    }
}

/// `spans` as the selected row: the lead span [`highlight_lead`], the
/// rest [`highlight`], and the band carried to `width` columns.
pub(crate) fn select_row(spans: &mut Vec<Span<'static>>, width: usize, p: Pal) {
    for (i, s) in spans.iter_mut().enumerate() {
        s.style = if i == 0 {
            highlight_lead(p)
        } else {
            highlight(p)
        };
    }
    let used: usize = spans.iter().map(|s| s.content.width()).sum();
    if p.0 && used < width {
        spans.push(Span::styled(" ".repeat(width - used), highlight(p)));
    }
}

/// The last part of a tool name (`explore-1 · bash` is `bash`).
fn base_tool(tool: &str) -> &str {
    tool.rsplit(" · ").next().unwrap_or(tool)
}

/// An external (MCP) call's server and tool, escaped for the screen,
/// from a row's tool name (`mcp__github__create_issue`, a subagent's
/// owner before it dropped); `None` for a built-in tool.
pub(crate) fn mcp_parts(tool: &str) -> Option<(String, String)> {
    let (server, name) = govrun_core::ext::mcp_tool_parts(base_tool(tool))?;
    Some((shown(server), shown(name)))
}

/// The quiet transcript's live row for a running tool: `bash · ls`; an
/// MCP call `mcp github · create_issue`, ` · <subject>` only when it has
/// one.
pub(crate) fn quiet_detail(r: &ToolRow) -> String {
    let (subject, _) = tool_subject(r);
    if subject.is_empty() && mcp_parts(&r.tool).is_some() {
        tool_label(&r.tool)
    } else {
        format!("{} · {subject}", tool_label(&r.tool))
    }
}

/// An MCP call's label and `text` (its subject or summary) without the
/// call's own name (`explore-1 · mcp__github__x`, `mcp__github__x`,
/// `github.x`), escaped; `None` for a built-in tool.
pub(crate) fn mcp_named(tool: &str, text: &str) -> Option<(String, String)> {
    let (server, name) = govrun_core::ext::mcp_tool_parts(base_tool(tool))?;
    let mut t = shown(text);
    for lead in [
        shown(tool),
        shown(base_tool(tool)),
        shown(&format!("{server}.{name}")),
    ] {
        t = strip_mcp_lead(&t, &lead);
    }
    Some((tool_label(tool), t))
}

/// An ask named in `width` columns: `<tool> · <subject> · <reason>`
/// (`tool` `None`: the subject alone names it), empty parts left out.
/// An MCP call's server gives way first, then the subject, then the
/// tool; the gate's reason is cut last.
pub(crate) fn ask_text(tool: Option<&str>, subject: &str, reason: &str, width: usize) -> String {
    let sep = " · ";
    let join = |label: &str, subject: &str| {
        [label, subject, reason]
            .into_iter()
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join(sep)
    };
    let label = tool.map(tool_label).unwrap_or_default();
    let whole = join(&label, subject);
    if whole.width() <= width {
        return whole;
    }
    let part = |t: &str| {
        if t.is_empty() {
            0
        } else {
            t.width() + sep.width()
        }
    };
    let (sw, rw) = (part(subject), part(reason));
    // The server.
    if let Some(t) = tool
        && let Some(least) = label_least(t)
        && width.saturating_sub(sw + rw) >= least
    {
        return join(&fit_label(t, width - sw - rw), subject);
    }
    // The subject, the tool kept at its least.
    let short = tool.map_or(String::new(), |t| {
        fit_label(t, label_least(t).unwrap_or(label.width()))
    });
    if !subject.is_empty() {
        let room = width.saturating_sub(part(&short) + rw);
        if room >= 1 {
            return join(&short, &fit(subject, room));
        }
    }
    // The tool.
    if let Some(t) = tool
        && width > rw
    {
        return join(&fit_label(t, width - rw), "");
    }
    // The reason, last.
    if reason.is_empty() {
        fit(&label, width)
    } else {
        fit(reason, width)
    }
}

/// The call on the compact ask row in `width` columns. The call comes
/// first here: the reason shows only when everything fits, since the
/// live line above the row already carries it.
pub(crate) fn ask_row_text(tool: &str, subject: &str, reason: &str, width: usize) -> String {
    let whole = ask_text(Some(tool), subject, reason, usize::MAX);
    if whole.width() <= width {
        whole
    } else {
        ask_text(Some(tool), subject, "", width)
    }
}

/// The live line of a waiting ask in `width` columns: `ask · bash · rm
/// -rf build · policy rule 2: deletes`, the gate's reason (when the ask
/// carries one) cut last; a question is named by its text.
pub(crate) fn ask_detail(a: &AskView, width: usize) -> String {
    let lead = "ask · ";
    let reason = a
        .reason
        .as_deref()
        .filter(|r| !r.trim().is_empty() && !govrun_agent::question::is_question(a))
        .map(shown)
        .unwrap_or_default();
    let room = width.saturating_sub(lead.width());
    let text = match mcp_named(&a.tool, &ask_subject(a)) {
        Some((_, subject)) => ask_text(Some(&a.tool), &subject, &reason, room),
        None => ask_text(None, &govrun_tui::sanitize(&ask_subject(a)), &reason, room),
    };
    format!("{lead}{text}")
}

/// `text` without `lead` and the ` · ` after it (`github.create_issue ·
/// 12 bytes` is `12 bytes`); `text` itself when it opens otherwise.
pub(crate) fn strip_mcp_lead(text: &str, lead: &str) -> String {
    match text.strip_prefix(lead) {
        Some(rest) if rest.is_empty() || rest.trim() == "·" => String::new(),
        Some(rest) => match rest.strip_prefix(" · ") {
            Some(rest) => rest.trim().to_string(),
            None => text.to_string(),
        },
        None => text.to_string(),
    }
}

/// A subagent's owner before a tool name, with its separator
/// (`explore-1 · `), escaped; empty for the main agent.
fn owner_lead(tool: &str) -> String {
    match tool.rsplit_once(" · ") {
        Some((owner, _)) => format!("{} · ", govrun_tui::sanitize(owner)),
        None => String::new(),
    }
}

/// A tool's name as every screen shows it: an MCP call as `mcp <server>
/// · <tool>` (a subagent's owner kept before it), a built-in tool as
/// named; control and bidi characters replaced.
pub(crate) fn tool_label(tool: &str) -> String {
    match mcp_parts(tool) {
        Some((server, name)) => format!(
            "{}{}",
            owner_lead(tool),
            govrun_core::ext::mcp_label(&server, &name)
        ),
        None => govrun_tui::sanitize(tool),
    }
}

/// [`tool_label`] cut to `width` columns. An MCP call's server gives way
/// first (`mcp github-e… · create_issue`, then `mcp … · create_issue`),
/// its tool only when nothing else is left.
pub(crate) fn fit_label(tool: &str, width: usize) -> String {
    let Some((server, name)) = mcp_parts(tool) else {
        return fit(&tool_label(tool), width);
    };
    let lead = owner_lead(tool);
    let whole = format!("{lead}{}", govrun_core::ext::mcp_label(&server, &name));
    if whole.width() <= width {
        return whole;
    }
    let dots = govrun_tui::glyph("…", "~");
    // `mcp `, ` · ` and the tool: the columns the server leaves.
    let fixed = lead.width() + "mcp ".width() + " · ".width();
    if fixed + 1 + name.width() <= width {
        let server = fit(&server, width - fixed - name.width());
        return format!("{lead}{}", govrun_core::ext::mcp_label(&server, &name));
    }
    if fixed + 2 <= width {
        let name = fit(&name, width - fixed - 1);
        return format!("{lead}{}", govrun_core::ext::mcp_label(dots, &name));
    }
    fit(&whole, width)
}

/// [`fit_label`]'s least width for an MCP call: the server elided, the
/// tool whole (`mcp … · create_issue`); `None` for a built-in tool.
pub(crate) fn label_least(tool: &str) -> Option<usize> {
    let (_, name) = mcp_parts(tool)?;
    Some(owner_lead(tool).width() + "mcp … · ".width() + name.width())
}

/// The command in a bash outcome summary (`bash ls → exit 0, …`).
fn bash_command(outcome: &str) -> Option<String> {
    let first = outcome.lines().next()?;
    let (head, _) = first.split_once(" → ")?;
    let cmd = head.strip_prefix("bash ")?.trim();
    (!cmd.is_empty()).then(|| cmd.to_string())
}

/// A string field of a call's input as JSON text, read even when the text
/// was cut short (the loop keeps 120 characters): `…` marks a cut value.
fn json_field(text: &str, key: &str) -> Option<String> {
    if let Ok(serde_json::Value::Object(o)) = serde_json::from_str::<serde_json::Value>(text) {
        return o.get(key).and_then(|v| v.as_str()).map(str::to_string);
    }
    let at = text.find(&format!("\"{key}\""))? + key.len() + 2;
    let rest = text[at..].trim_start().strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next() {
                Some('n') => out.push(' '),
                Some(e) => out.push(e),
                None => break,
            },
            c => out.push(c),
        }
    }
    (!out.is_empty()).then(|| format!("{out}{}", govrun_tui::glyph("…", "~")))
}

/// What a call's input names, from its JSON: the command, the path, the
/// pattern or the address; `input` when none of them is there.
fn input_subject(text: &str) -> String {
    for key in [
        "command",
        "path",
        "file_path",
        "pattern",
        "url",
        "query",
        "task",
    ] {
        if let Some(v) = json_field(text, key) {
            return v;
        }
    }
    "input".to_string()
}

/// A tool row's subject and, when the subject is the command, the shape
/// the gate read from it (`read`), for the expanded row. A call that
/// never ran carries its input as JSON; it shows what the finished row
/// would, never the JSON.
pub(crate) fn tool_subject(r: &ToolRow) -> (String, Option<String>) {
    let tool = govrun_tui::sanitize(&r.tool);
    let intent = shown(&r.summary);
    let intent = intent
        .strip_prefix(&format!("{tool} · "))
        .or_else(|| intent.strip_prefix(&format!("{} · ", base_tool(&tool))))
        .map(str::to_string)
        .unwrap_or(intent);
    // An MCP call's intent opens with `<server>.<tool>`, which its label
    // already says (`mcp github · create_issue`).
    let intent = match govrun_core::ext::mcp_tool_parts(base_tool(&r.tool)) {
        Some((server, name)) => strip_mcp_lead(&intent, &shown(&format!("{server}.{name}"))),
        None => intent,
    };
    // The intent can open with the tool's own name (`read main.rs`); the
    // row already says it (`read · main.rs`). A command keeps its words.
    let base = base_tool(&tool);
    let intent = match intent.strip_prefix(&format!("{base} ")) {
        Some(rest) if base != "bash" && !rest.trim().is_empty() => rest.trim_start().to_string(),
        _ => intent,
    };
    // A patch's subject is its file count (`3 files`); its note and files
    // are on the expanded row.
    if base == "patch" && !r.summary.trim_start().starts_with('{') {
        let count = intent.split(" · ").next().unwrap_or_default();
        if count.ends_with(" files") || count.ends_with(" file") {
            return (count.to_string(), None);
        }
    }
    // The ask named the call (`bash · ls`): its subject is the command,
    // and the gate's summary, when it differs, is the shape.
    if !r.subject.trim().is_empty() {
        let sub = shown(&r.subject);
        let sub = sub
            .strip_prefix(&format!("{tool} · "))
            .or_else(|| sub.strip_prefix(&format!("{} · ", base_tool(&tool))))
            .map(str::to_string)
            .unwrap_or(sub);
        // An MCP call's subject opens with its model-facing name, which
        // its label already says (`mcp__github__create_issue · `).
        let sub = if mcp_parts(&r.tool).is_some() {
            strip_mcp_lead(&sub, base_tool(&tool))
        } else {
            sub
        };
        let shape =
            (!intent.is_empty() && intent != sub && !r.summary.trim_start().starts_with('{'))
                .then_some(intent);
        return (sub, shape);
    }
    if r.summary.trim_start().starts_with('{') {
        return (shown(&input_subject(r.summary.trim())), None);
    }
    if base_tool(&r.tool) == "bash"
        && let Some(cmd) = bash_command(&r.outcome)
    {
        let shape = (!intent.is_empty() && intent != cmd).then_some(intent);
        return (shown(&cmd), shape);
    }
    (intent, None)
}

/// An expanded tool row's lines: the facts first (the shape, the exit,
/// the bytes the tool returned, the stderr lines), then the rest of the
/// outcome.
pub(crate) fn expanded_lines(r: &ToolRow) -> Vec<String> {
    let (_, shape) = tool_subject(r);
    let mut facts: Vec<String> = shape.into_iter().map(|s| format!("shape {s}")).collect();
    let ran = !matches!(
        r.verdict.as_deref(),
        None | Some("not run") | Some("blocked") | Some("error")
    );
    let mut body: Vec<&str> = r.outcome.lines().collect();
    let bytes = format!("{} bytes", r.bytes);
    let bash = base_tool(&r.tool) == "bash" && bash_command(&r.outcome).is_some();
    if bash {
        // `bash ls → exit 0, 0 bytes, 0 stderr lines`: its byte count is
        // the command's output; the row shows what the tool returned.
        let first = body.remove(0);
        let rest = first.split_once(" → ").map_or("", |(_, r)| r);
        for part in rest.split(", ") {
            if part.ends_with(" bytes") {
                facts.push(bytes.clone());
            } else if !part.trim().is_empty() {
                facts.push(part.trim().to_string());
            }
        }
        if !facts.contains(&bytes) && ran {
            facts.push(bytes);
        }
    } else if ran {
        facts.push(bytes);
    }
    let mut out = Vec::new();
    if !facts.is_empty() {
        out.push(facts.join(" · "));
    }
    out.extend(body.iter().map(|l| l.to_string()));
    out
}

/// Changed lines an edit or write row shows under it while folded.
pub const DIFF_INLINE_LINES: usize = 6;

/// Diff lines an expanded edit or write row shows.
pub const DIFF_EXPANDED_LINES: usize = 400;

/// The lines under an edit or write row: folded, the first
/// [`DIFF_INLINE_LINES`] changed lines (`+`/`-`) and `… N more lines`;
/// expanded, the whole diff its hunks headed `@@ line N`. Then what was
/// not shown (`binary file changed`, `diff too large`) and a missing
/// checkpoint (`no checkpoint (cap)`). Control bytes are taken out.
pub fn change_lines(r: &ToolRow, expanded: bool) -> Vec<String> {
    let Some(c) = &r.change else {
        return Vec::new();
    };
    let changed: Vec<&String> = c
        .diff
        .iter()
        .filter(|l| l.starts_with(['+', '-']))
        .collect();
    let mut out: Vec<String> = Vec::new();
    if expanded {
        let total = c.diff.len() + c.omitted;
        out.extend(
            c.diff
                .iter()
                .take(DIFF_EXPANDED_LINES)
                .map(|l| govrun_tui::sanitize(l)),
        );
        if total > DIFF_EXPANDED_LINES {
            out.push(format!(
                "{} {} more lines",
                govrun_tui::glyph("…", "..."),
                total - DIFF_EXPANDED_LINES
            ));
        }
    } else {
        out.extend(
            changed
                .iter()
                .take(DIFF_INLINE_LINES)
                .map(|l| govrun_tui::sanitize(l)),
        );
        let more = changed.len().saturating_sub(DIFF_INLINE_LINES) + c.omitted;
        if more > 0 {
            out.push(format!(
                "{} {more} more line{}",
                govrun_tui::glyph("…", "..."),
                if more == 1 { "" } else { "s" }
            ));
        }
    }
    if !c.note.is_empty() {
        out.push(c.note.clone());
    }
    if !c.kept_note.is_empty() {
        out.push(c.kept_note.clone());
    }
    out
}

/// The command list for `width` columns, at most `height` rows (the
/// `N more` line goes first, then rows from the bottom), with the row
/// each line picks. `None` when the list is closed.
pub fn cmd_lines(
    s: &PaneState,
    width: usize,
    height: usize,
    p: Pal,
) -> Option<(Vec<Line<'static>>, Vec<Option<usize>>)> {
    let (v, at, top) = s.cmd_list()?;
    let (mut lines, mut owner) = crate::cmdlist::lines(&v, at, top, width, p);
    if lines.len() > height {
        // Keep the selected row: drop the count, then rows away from it.
        if owner.last() == Some(&None) {
            lines.pop();
            owner.pop();
        }
        while lines.len() > height {
            let first_sel = owner.first().copied().flatten() == Some(at.unwrap_or(0));
            if first_sel {
                lines.pop();
                owner.pop();
            } else {
                lines.remove(0);
                owner.remove(0);
            }
        }
    }
    (!lines.is_empty()).then_some((lines, owner))
}

/// `s` cut to `cols` terminal columns.
fn clip_cols(s: &str, cols: usize) -> String {
    use unicode_width::UnicodeWidthChar;
    let mut w = 0;
    let mut out = String::new();
    for ch in s.chars() {
        let cw = ch.width().unwrap_or(0);
        if w + cw > cols {
            break;
        }
        w += cw;
        out.push(ch);
    }
    out
}

/// The word a settled call's row ends with.
pub fn verdict_word(verdict: &str, enforced: bool) -> String {
    match verdict {
        "allow" if enforced => "allowed".to_string(),
        "allow" => "recorded".to_string(),
        "allow (user)" => "allowed by you".to_string(),
        "allow (auto)" => "allowed · auto".to_string(),
        "allow (decision)" => "allowed · decision model".to_string(),
        "allow (kept)" => govrun_govern::KEPT_SCRIPT_RULE.to_string(),
        // The gate's own word (the audit and `govrun agents` say it).
        "would deny" => "would block".to_string(),
        other => other.to_string(),
    }
}

// ---- drawing ------------------------------------------------------------

/// Draws the pane into `area`.
pub fn render(f: &mut Frame, area: Rect, s: &PaneState) {
    render_depth(f, area, s);
    match s.info.caps {
        Some(caps) => govrun_tui::apply_caps(f.buffer_mut(), area, caps),
        None if s.info.colors16 => to_ansi16(f.buffer_mut(), area),
        None => {}
    }
}

/// Maps every colour in `area` to the nearest of the 16 system colours,
/// in place.
pub fn to_ansi16(buf: &mut ratatui::buffer::Buffer, area: Rect) {
    let map = govrun_tui::to_system16;
    let area = area.intersection(buf.area);
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            let cell = &mut buf[(x, y)];
            cell.fg = map(cell.fg);
            cell.bg = map(cell.bg);
        }
    }
}

fn render_depth(f: &mut Frame, area: Rect, s: &PaneState) {
    let p = Pal(s.info.color);
    if s.info.standalone && area.width >= MIN_COLS && area.height >= MIN_ROWS {
        crate::full::render(f, area, s);
        return;
    }
    if area.width < MIN_COLS || area.height < MIN_ROWS {
        let y = area.y + area.height / 2;
        let msg = "widen the pane";
        let x = area.x + area.width.saturating_sub(msg.len() as u16) / 2;
        f.render_widget(
            Paragraph::new(Line::styled(msg, p.fg(MUTED))),
            Rect::new(x, y, area.width.min(msg.len() as u16), 1),
        );
        return;
    }
    let mut y = area.y;
    let bottom = area.y + area.height;

    // Header.
    f.render_widget(
        Paragraph::new(header_line(s, p)),
        Rect::new(area.x, y, area.width, 1),
    );
    y += 1;

    // The command list under the input box, at the screen's bottom: the
    // fixed rows move up over it and the transcript keeps three rows.
    let fixed = INPUT_ROWS + 2 + u16::from(s.ask.is_some());
    let room = bottom.saturating_sub(y + 3 + fixed) as usize;
    let cmd = cmd_lines(s, area.width.saturating_sub(1) as usize, room, p);
    let list_rows = cmd.as_ref().map_or(0, |(l, _)| l.len() as u16);

    // Fixed rows from the bottom up.
    let input_y = bottom - list_rows - INPUT_ROWS;
    let status_y = input_y - 1;
    let context_y = status_y - 1;
    let mut over = context_y;
    let hint_row = if cmd.is_some() {
        None
    } else if s.ctrl_c_hint() {
        Some(Line::styled(format!(" {CTRL_C_HINT}"), p.fg(MUTED)))
    } else {
        s.hint
            .as_ref()
            .map(|h| Line::styled(format!(" {h}"), p.fg(MUTED)))
    };
    if hint_row.is_some() {
        over -= 1;
    }
    if s.ask.is_some() {
        over -= 1;
    }

    // Transcript.
    let t_area = Rect::new(area.x, y, area.width, over.saturating_sub(y));
    let lines = s.transcript(area.width as usize);
    let h = t_area.height as usize;
    let max = lines.len().saturating_sub(h);
    s.scroll_max.set(Some(max));
    let offset = s.view_scroll(area.width as usize, lines.len(), max);
    let end = lines.len().saturating_sub(offset);
    let start = end.saturating_sub(h);
    f.render_widget(Paragraph::new(lines[start..end].to_vec()), t_area);

    let mut row = over;
    if let Some(a) = &s.ask {
        f.render_widget(
            Paragraph::new(ask_line(s, a, area.width, p)),
            Rect::new(area.x, row, area.width, 1),
        );
        row += 1;
    }
    if let Some(l) = hint_row {
        f.render_widget(Paragraph::new(l), Rect::new(area.x, row, area.width, 1));
    }
    if let Some((l, _)) = cmd {
        let n = l.len() as u16;
        let row = input_y + INPUT_ROWS;
        let lines: Vec<Line<'static>> = l
            .into_iter()
            .map(|l| {
                let mut spans = vec![Span::raw(" ")];
                spans.extend(l.spans);
                Line::from(spans)
            })
            .collect();
        f.render_widget(Paragraph::new(lines), Rect::new(area.x, row, area.width, n));
    }
    f.render_widget(
        Paragraph::new(context_row(&s.context_line_shown(), area.width, p)),
        Rect::new(area.x, context_y, area.width, 1),
    );
    f.render_widget(
        Paragraph::new(Line::styled(
            status_text_fit(s, area.width as usize),
            p.fg(SECONDARY),
        )),
        Rect::new(area.x, status_y, area.width, 1),
    );
    let last = s.input.rsplit('\n').next().unwrap_or("");
    let more = s.input.matches('\n').count();
    let inner = area.width.saturating_sub(4) as usize;
    let (shown, partial) = with_partial(
        last,
        s.voice.partial.as_deref(),
        inner.saturating_sub(if more > 0 { 6 } else { 0 }),
    );
    let mut spans = vec![
        Span::styled(govrun_tui::glyph("› ", "> "), p.fg(TEXT)),
        Span::raw(shown),
        Span::styled(partial, p.fg(MUTED)),
    ];
    if more > 0 {
        spans.push(Span::styled(
            format!("  +{more}{}", govrun_tui::glyph("↵", "")),
            p.fg(MUTED),
        ));
    }
    let block =
        govrun_tui::rounded(Block::default().borders(Borders::ALL)).border_style(p.fg(BORDER));
    f.render_widget(
        Paragraph::new(Line::from(spans)).block(block),
        Rect::new(area.x, input_y, area.width, INPUT_ROWS),
    );
}

fn header_line(s: &PaneState, p: Pal) -> Line<'static> {
    let zone = if s.info.enforced {
        govrun_tui::MODE_ENFORCED
    } else {
        govrun_tui::MODE_OBSERVED
    };
    // Every state a word: an ask in the ask colour, a failure in the
    // block colour, the rest secondary.
    let (state, state_style) = match s.state_word.as_str() {
        "failed" | "provider error" => (s.state_word.clone(), p.fg(DANGER)),
        "waiting for you" => (s.state_word.clone(), p.fg(WARNING)),
        _ => (s.state_word.clone(), p.fg(SECONDARY)),
    };
    // Facts two spaces apart; the mode is plain text.
    Line::from(vec![
        Span::styled(govrun_tui::glyph("◉ ", "o "), p.fg(TEXT)),
        Span::styled("govrun", p.bold(TEXT)),
        Span::styled(
            format!("  {}  {zone}  turn {}  ", s.totals.model, s.turn),
            p.fg(SECONDARY),
        ),
        Span::styled(state, state_style),
    ])
}

/// The ask's line: the call, its reason and the keys; `a` (answer in
/// the app) only while an app is connected.
/// What an ask is about, as the tool row would say it: the agent's
/// `subject` (the command, path or pattern) when it carries one, else the
/// older shape-class summary.
pub(crate) fn ask_subject(a: &AskView) -> String {
    // A question carries its options in `subject`: it is named by the text.
    if govrun_agent::question::is_question(a) || a.subject.trim().is_empty() {
        a.summary.clone()
    } else {
        a.subject.clone()
    }
}

/// [`approval_line`], and while other screens show the session, where
/// they answer (an attached screen cannot).
pub(crate) fn ask_line(s: &PaneState, a: &AskView, width: u16, p: Pal) -> Line<'static> {
    let keep = s
        .remember
        .get(&a.ask_id)
        .is_some_and(crate::remember::offers);
    let mut line = if govrun_agent::question::is_question(a) {
        question_line(a, width, p)
    } else {
        approval_line_keys(a, width, s.info.connected, keep, p)
    };
    if s.screens > 1 {
        let elsewhere = if govrun_agent::question::is_question(a) {
            govrun_tools::tools::ask_user::FIRST_SCREEN
        } else {
            crate::screens::ASK_ELSEWHERE
        };
        line.spans.push(Span::styled(
            format!(" · other screens: {elsewhere}"),
            p.fg(MUTED),
        ));
    }
    line
}

#[cfg(test)]
pub(crate) fn approval_line(a: &AskView, width: u16, connected: bool, p: Pal) -> Line<'static> {
    approval_line_keys(a, width, connected, false, p)
}

/// The keys an ask's line lists: `y` and `n`, with `s` and `p` when the
/// answer may be kept (`keep`), and `a` while an app is connected.
pub(crate) fn ask_keys(width: u16, connected: bool, keep: bool) -> &'static str {
    match (width < FULL_COLS, keep, connected) {
        (true, false, false) => "y allow · n deny · ",
        (true, false, true) => "y allow · n deny · a app · ",
        (true, true, false) => "y once · s session · p project · n no · ",
        (true, true, true) => "y once · s session · p project · n no · a app · ",
        (false, false, false) => "y allow · n deny",
        (false, false, true) => "y allow · n deny · a ask in the app",
        (false, true, false) => "y once · s this session · p this project · n no",
        (false, true, true) => "y once · s this session · p this project · n no · a ask in the app",
    }
}

/// The model's question as its ask row shows it: the question, the
/// options numbered, and `Enter skips`.
pub(crate) fn question_line(a: &AskView, width: u16, p: Pal) -> Line<'static> {
    let question = shown(&one_line(&a.summary));
    let options: Vec<String> = govrun_agent::question::question_options(a)
        .iter()
        .enumerate()
        .map(|(i, o)| format!("{} {}", i + 1, shown(o)))
        .collect();
    let picks = options.join(" · ");
    let keys = if width < FULL_COLS {
        "Enter skips · "
    } else {
        ""
    };
    let mut v = vec![Span::styled("? ", p.bold(WARNING))];
    if width < FULL_COLS {
        v.push(Span::styled(keys, p.fg(WARNING)));
        v.push(Span::styled(question, p.fg(TEXT)));
        if !picks.is_empty() {
            v.push(Span::styled(format!(" · {picks}"), p.fg(WARNING)));
        }
    } else {
        v.push(Span::styled(question, p.fg(TEXT)));
        if !picks.is_empty() {
            v.push(Span::styled(format!(" · {picks}"), p.fg(WARNING)));
        }
        v.push(Span::styled(" · Enter skips", p.fg(WARNING)));
    }
    Line::from(v)
}

/// [`approval_line`] with `s` and `p` listed when `keep`.
pub(crate) fn approval_line_keys(
    a: &AskView,
    width: u16,
    connected: bool,
    keep: bool,
    p: Pal,
) -> Line<'static> {
    let reason = shown(
        &a.reason
            .clone()
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| "policy: ask".to_string()),
    );
    let summary = one_line(&ask_subject(a));
    let summary = shown(
        &summary
            .strip_prefix(&format!("{} · ", a.tool))
            .map(str::to_string)
            .unwrap_or(summary),
    );
    // An MCP call (a subagent's too): its label, and no repeat of its
    // name or `server.tool`.
    let (tool, summary) = match mcp_named(&a.tool, &summary) {
        Some(named) => named,
        None => (shown(&a.tool), summary),
    };
    let mcp = mcp_parts(&a.tool).is_some();
    let named = |tool: &str, summary: &str| {
        if mcp && summary.is_empty() {
            tool.to_string()
        } else {
            format!("{tool} · {summary}")
        }
    };
    let keys = ask_keys(width, connected, keep);
    // The decision model's reading, when it was asked: `jev: risk low 0.94`.
    let note = a.decision.as_ref().map(|d| shown(&d.text()));
    let tag = a
        .decision
        .is_some()
        .then(|| govrun_tui::theme::decision_tag(p.0));
    if width < FULL_COLS {
        // Compact: the keys first, so a narrow tile never cuts them off.
        // The reading's narrow form (`jev low 0.94`) and its tag.
        let reading = a
            .decision
            .as_ref()
            .map(|d| format!(" · {}", shown(&d.short_text())));
        let tag = tag.map(|t| format!(" {t}"));
        // Then the call, and the reason when there is room for both.
        let room = usize::from(width).saturating_sub(
            "? ".width()
                + keys.width()
                + reading.as_ref().map_or(0, |r| r.width())
                + tag.as_ref().map_or(0, |t| t.width()),
        );
        let raw = if mcp { a.tool.clone() } else { tool.clone() };
        let mut v = vec![
            Span::styled("? ", p.bold(WARNING)),
            Span::styled(keys, p.fg(WARNING)),
            Span::styled(ask_row_text(&raw, &summary, &reason, room), p.fg(TEXT)),
        ];
        if let Some(r) = reading {
            v.push(Span::styled(r, p.fg(SECONDARY)));
        }
        if let Some(t) = tag {
            v.push(Span::styled(t, p.fg(govrun_tui::theme::AMBER)));
        }
        return Line::from(v);
    }
    let mut v = vec![
        Span::styled("? ", p.bold(WARNING)),
        Span::styled(
            format!("{} · {reason} · ", named(&tool, &summary)),
            p.fg(TEXT),
        ),
    ];
    if let Some(n) = note {
        v.push(Span::styled(n, p.fg(SECONDARY)));
        if let Some(t) = tag {
            v.push(Span::styled(
                format!(" {t}"),
                p.fg(govrun_tui::theme::AMBER),
            ));
        }
        v.push(Span::styled(" · ", p.fg(SECONDARY)));
    }
    v.push(Span::styled(keys, p.fg(WARNING)));
    Line::from(v)
}

fn context_row(line: &str, width: u16, p: Pal) -> Line<'static> {
    if line.is_empty() {
        return Line::styled("Context waiting for the first model call", p.fg(MUTED));
    }
    let mut text = if p.0 {
        line.to_string()
    } else {
        line.replace('▓', "#").replace('░', "-")
    };
    if width < FULL_COLS {
        // Compact: the bar, the percentage and the tokens.
        text = text.split(" · ").take(2).collect::<Vec<_>>().join(" · ");
    }
    let style = match context_band(context_pct_of(line).unwrap_or(0)) {
        "danger" => p.fg(DANGER),
        "warning" => p.fg(WARNING),
        _ => p.fg(MUTED),
    };
    Line::styled(text, style)
}

/// `spend $0.12 · cache 78% · 12 tool calls · 3 recorded · memory 14 facts · session a1b2c3d4`
/// (enforced: `3 checked · 1 blocked`).
pub fn status_text(s: &PaneState) -> String {
    status_parts(s).join(" · ")
}

/// The tile status line's parts, in the order they give way: the count
/// by mode is one part (`2 checked · 1 blocked`), never split.
fn status_parts(s: &PaneState) -> Vec<String> {
    let cache = s
        .cache_pct()
        .map(|c| format!("{c}%"))
        .unwrap_or_else(|| "-".to_string());
    let facts = if s.totals.facts == 1 { "fact" } else { "facts" };
    let mut parts = vec![
        format!("spend {}", spend_text(s)),
        format!("cache {cache}"),
        plural(s.tool_calls, "tool call", "tool calls"),
        calls_text(s),
    ];
    if s.repaired > 0 {
        parts.push(format!("{} repaired", s.repaired));
    }
    parts.extend([
        format!("memory {} {facts}", s.totals.facts),
        format!("session {}", crate::session::short_id(&s.info.session)),
    ]);
    if let Some(n) = screens_text(s) {
        parts.push(n);
    }
    parts
}

/// `2 screens` while more than one terminal shows this harness.
pub fn screens_text(s: &PaneState) -> Option<String> {
    (s.screens > 1).then(|| format!("{} screens", s.screens))
}

/// [`status_text`] fitted to `width` columns by dropping whole parts,
/// never cutting one: the session goes first, then memory, the cache,
/// the call count and the spend; the count by mode stays.
pub fn status_text_fit(s: &PaneState, width: usize) -> String {
    let parts = status_parts(s);
    let mut keep = vec![true; parts.len()];
    let joined = |keep: &[bool]| {
        parts
            .iter()
            .zip(keep)
            .filter(|(_, k)| **k)
            .map(|(p, _)| p.as_str())
            .collect::<Vec<_>>()
            .join(" · ")
    };
    for drop in [5, 4, 1, 2, 0] {
        if joined(&keep).width() <= width {
            break;
        }
        keep[drop] = false;
    }
    // The screen count gives way last but for the count by mode.
    if parts.len() > 6 && joined(&keep).width() > width {
        keep[6] = false;
    }
    let out = joined(&keep);
    // Even one part too wide: cut it (only a tile under ~20 columns).
    if out.width() > width {
        fit(&out, width)
    } else {
        out
    }
}

/// The transcript wrapped to `width`, with the item each line belongs
/// to. Full screen, tool rows sit two columns in under the assistant's
/// text and a blank row comes before the next paragraph.
fn transcript_lines(s: &PaneState, width: usize, p: Pal) -> Wrapped {
    #[cfg(test)]
    REBUILDS.with(|c| c.set(c.get() + 1));
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut owner: Vec<Option<usize>> = Vec::new();
    let full = s.info.standalone;
    let w = width.max(10);
    let indent = if full { "  " } else { "" };
    // Set before a question and after one: the next row that is not blank
    // comes after exactly one blank line (blank rows before it are dropped).
    let gap = std::cell::Cell::new(false);
    let mut push = |out: &mut Vec<Line<'static>>, l: Line<'static>, o: Option<usize>| {
        if gap.get() {
            if is_blank(&l) {
                return;
            }
            gap.set(false);
            while out.last().is_some_and(is_blank) {
                out.pop();
                owner.pop();
            }
            if !out.is_empty() {
                out.push(Line::raw(""));
                owner.push(None);
            }
        }
        out.push(l);
        owner.push(o);
    };
    // The rows of the fold open above: they sit two columns in under its
    // line.
    let mut in_fold: Vec<usize> = Vec::new();
    let tree = if s.rows_now() {
        agent_tree(s)
    } else {
        AgentTree::default()
    };
    // Quiet: the order with a summary where each run of calls was.
    let order = if s.rows_now() {
        transcript_order(s)
    } else {
        quiet_entries(s, true)
    };
    // The names the summaries shorten with, read once per build.
    let leads = if s.rows_now() {
        Default::default()
    } else {
        mcp_shared_leads(s.items.iter().filter_map(|i| match i {
            Item::Tool(r) => Some(r.tool.as_str()),
            _ => None,
        }))
    };
    for e in order {
        let n = match e {
            Entry::Item(n) => n,
            Entry::Fold(rows) if !s.rows_now() => {
                in_fold = Vec::new();
                if let Some(mut line) =
                    quiet_summary(s, &leads, &rows, w.saturating_sub(indent.len()), p)
                {
                    if !indent.is_empty() {
                        line.spans.insert(0, Span::raw(indent));
                    }
                    push(&mut out, line, None);
                }
                continue;
            }
            Entry::Fold(rows) => {
                let selected = s.fold_sel && s.selected.is_some_and(|x| rows.contains(&x));
                let open = s.fold_open(&rows);
                let mut line = fold_line(s, &rows, open, selected, w - indent.len(), p);
                if full {
                    line.spans.insert(0, Span::raw(indent));
                }
                push(&mut out, line, Some(FOLD_LINE | rows[0]));
                in_fold = if open { rows } else { Vec::new() };
                continue;
            }
        };
        let indent = if in_fold.contains(&n) {
            if full { "    " } else { "  " }
        } else {
            indent
        };
        let item = &s.items[n];
        match item {
            Item::User(t) => {
                gap.set(!out.is_empty());
                let tag = if s.dropped_rows.contains(&n) {
                    UserTag::Dropped
                } else {
                    UserTag::None
                };
                for l in user_lines(t, w, tag, p) {
                    push(&mut out, l, Some(n));
                }
                gap.set(true);
            }
            // Straight after a fold or a tool row: no blank line between.
            // The words sit in the question's text column, two in.
            Item::Assistant(t) => {
                for mut l in crate::markdown::lines(t, w - 2, p) {
                    if !is_blank(&l) {
                        l.spans.insert(0, Span::raw("  "));
                    }
                    push(&mut out, l, Some(n));
                }
            }
            Item::Tool(r) if shown_in_quiet(s, r).is_some() => {
                // The answer the model wrote through a shell command: a
                // muted note, then the text as markdown.
                let text = shown_in_quiet(s, r).unwrap_or_default();
                // The model's words: never left of its text column.
                let indent = if indent.is_empty() { "  " } else { indent };
                push(
                    &mut out,
                    Line::styled(
                        format!("{indent}shown by the agent through a shell command"),
                        p.fg(MUTED),
                    ),
                    Some(n),
                );
                for l in crate::markdown::lines_muted(text, w - indent.len(), p) {
                    let mut l = l;
                    if !indent.is_empty() {
                        l.spans.insert(0, Span::raw(indent));
                    }
                    push(&mut out, l, Some(n));
                }
            }
            Item::Tool(r) => {
                let selected = !s.fold_sel && s.selected == Some(n);
                // In flight the dots are patched in per frame
                // ([`PaneState::patch_in_flight`]); the body stays cached.
                let tag = s.rule_tags.get(&r.call_id).copied();
                // Rows mode: a subagent's rows sit two columns further in
                // per level.
                let nested;
                let depth = tree.depth(n);
                let indent = if s.rows_now() && depth > 0 {
                    nested = format!("{indent}{}", "  ".repeat(depth));
                    nested.as_str()
                } else {
                    indent
                };
                let mut line = if s.rows_now() {
                    let cx = RowCx {
                        now: None,
                        reduced: s.reduced_motion,
                        calls: tree.kids.get(&n).map(Vec::len),
                    };
                    live_row_line(r, tag, s.info.enforced, selected, w - indent.len(), p, cx)
                } else {
                    tool_line_tag(r, tag, s.info.enforced, selected, w - indent.len(), p, None)
                };
                if !indent.is_empty() {
                    line.spans.insert(0, Span::raw(indent.to_string()));
                }
                push(&mut out, line, Some(n));
                // The result line: a thin bar under the dot, then the text.
                if s.rows_now()
                    && let Some(text) = result_text(s, r)
                {
                    let room = w.saturating_sub(indent.len() + 2);
                    push(
                        &mut out,
                        Line::styled(
                            format!(
                                "{indent}{} {}",
                                govrun_tui::glyph("│", "|"),
                                fit(&text, room)
                            ),
                            p.fg(MUTED),
                        ),
                        Some(n),
                    );
                }
                // The body sits two columns in from the row (column 6 on
                // screen): the diff's additions and removals in the allow
                // and block colours, its headers and notes muted.
                let diff_pad = format!("{indent}  ");
                let diff = if s.rows_now() && !r.expanded {
                    Vec::new()
                } else {
                    change_lines(r, r.expanded)
                };
                for l in diff {
                    let style = if l.starts_with('+') {
                        p.fg(SUCCESS)
                    } else if l.starts_with('-') {
                        p.fg(DANGER)
                    } else {
                        p.fg(MUTED)
                    };
                    let shown = clip_cols(&l, w.saturating_sub(diff_pad.len()));
                    push(
                        &mut out,
                        Line::styled(format!("{diff_pad}{shown}"), style),
                        Some(n),
                    );
                }
                if r.expanded {
                    let pad = format!("{indent}  ");
                    let body: Vec<String> =
                        wrap(&expanded_lines(r).join("\n"), w.saturating_sub(pad.len()));
                    let total = body.len();
                    for l in body.into_iter().take(EXPANDED_MAX_LINES) {
                        push(
                            &mut out,
                            Line::styled(format!("{pad}{l}"), p.fg(SECONDARY)),
                            Some(n),
                        );
                    }
                    if total > EXPANDED_MAX_LINES {
                        push(
                            &mut out,
                            Line::styled(
                                format!(
                                    "{pad}{} {} more lines · read .govrun/spill/ for the rest",
                                    govrun_tui::glyph("…", "..."),
                                    total - EXPANDED_MAX_LINES
                                ),
                                p.fg(MUTED),
                            ),
                            Some(n),
                        );
                    }
                }
            }
            // The loaded guides (`.govrun/brief.md · 336 tokens`) are in
            // `/context`, never in the transcript.
            Item::Note(NoteKind::Guide, _) => {}
            Item::Note(k, t) => {
                let failed_sensor = *k == NoteKind::Sensor && t.starts_with('✗');
                let style = match k {
                    NoteKind::Error => p.fg(DANGER),
                    // A floor row: blocked in danger, asked in warning.
                    NoteKind::Floor if t.ends_with(" · blocked") => p.fg(DANGER),
                    NoteKind::Floor => p.fg(WARNING),
                    _ if failed_sensor => p.fg(WARNING),
                    NoteKind::Flag | NoteKind::Budget | NoteKind::Stuck => p.fg(WARNING),
                    _ => p.fg(MUTED),
                };
                let prefix = match k {
                    NoteKind::Compaction if !t.starts_with("compaction") => "compaction: ",
                    NoteKind::Stuck if !t.starts_with("stuck") => "stuck: ",
                    NoteKind::Guide => "guide · ",
                    // A sensor command's own row (`✓ cargo clippy …`).
                    NoteKind::Sensor
                        if t.starts_with(['✓', '✗'])
                            || t.starts_with("skipped")
                            || t.starts_with("sensors off") =>
                    {
                        ""
                    }
                    NoteKind::Sensor => "sensor · ",
                    _ => "",
                };
                for l in wrap(&format!("{prefix}{t}"), w - 2) {
                    push(&mut out, Line::styled(format!("  {l}"), style), Some(n));
                }
            }
            Item::Muted(t) => {
                for l in wrap(t, w - 2) {
                    push(
                        &mut out,
                        Line::styled(format!("  {l}"), p.fg(MUTED)),
                        Some(n),
                    );
                }
            }
            Item::Help { collapsed } => {
                for l in crate::help_screen::first_screen(w.saturating_sub(2), *collapsed) {
                    push(&mut out, help_line(&l, 2, p), Some(n));
                }
            }
            Item::Info(t) => {
                for l in wrap(t, w - 2) {
                    push(
                        &mut out,
                        Line::styled(format!("  {l}"), p.fg(SECONDARY)),
                        Some(n),
                    );
                }
            }
            Item::Card(title, rows) => {
                push(
                    &mut out,
                    Line::styled(
                        format!("  {} {title}", govrun_tui::glyph("┌", "+")),
                        p.fg(TEXT),
                    ),
                    Some(n),
                );
                for r in rows {
                    for l in wrap(r, w.saturating_sub(4)) {
                        push(
                            &mut out,
                            Line::styled(
                                format!("  {} {l}", govrun_tui::glyph("│", "|")),
                                p.fg(MUTED),
                            ),
                            Some(n),
                        );
                    }
                }
            }
            Item::Receipt(r) => {
                use crate::receipt::Tone;
                let width = w.saturating_sub(2).min(crate::receipt::WIDTH);
                for l in r.lines(width) {
                    let mut spans = vec![Span::raw(format!("  {}", l.plain_lead()))];
                    for (t, tone) in &l.spans {
                        let t = if p.0 && *tone == Tone::Tag {
                            t.replace("[d]", govrun_tui::theme::decision_tag(true))
                        } else {
                            t.clone()
                        };
                        let style = match tone {
                            Tone::Tag => p.fg(govrun_tui::theme::AMBER),
                            Tone::Heading => p.fg(TEXT),
                            Tone::Row => p.fg(SECONDARY),
                            Tone::Muted => p.fg(MUTED),
                            Tone::Allow => p.fg(SUCCESS),
                            Tone::Ask => p.fg(WARNING),
                            Tone::Block => p.fg(DANGER),
                        };
                        spans.push(Span::styled(t, style));
                    }
                    push(&mut out, Line::from(spans), Some(n));
                }
            }
        }
    }
    // Lines queued for the running turn sit under it, tagged, until the
    // loop takes them.
    for q in &s.queued {
        gap.set(!out.is_empty());
        for l in user_lines(q, w, UserTag::Queued, p) {
            push(&mut out, l, None);
        }
    }
    (out, owner)
}

/// Nothing but spaces on the row.
fn is_blank(l: &Line) -> bool {
    l.spans.iter().all(|s| s.content.trim().is_empty())
}

/// How a user row is marked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UserTag {
    None,
    /// Waiting for the running turn's next step.
    Queued,
    /// Taken back with Esc before the turn took it.
    Dropped,
}

/// A user row wrapped to `w`: `› ` then the text; a queued or dropped row
/// carries its muted tag after the first line's text (a dropped one is
/// struck through where colour is on).
fn user_lines(t: &str, w: usize, tag: UserTag, p: Pal) -> Vec<Line<'static>> {
    let word = match tag {
        UserTag::None => "",
        UserTag::Queued => "queued",
        UserTag::Dropped => "dropped",
    };
    let room = if word.is_empty() {
        w.saturating_sub(2)
    } else {
        w.saturating_sub(4 + word.len())
    };
    let text = match tag {
        UserTag::Dropped if p.0 => p.fg(MUTED).add_modifier(Modifier::CROSSED_OUT),
        UserTag::Dropped | UserTag::Queued => p.fg(MUTED),
        UserTag::None => p.fg(TEXT),
    };
    wrap(t, room.max(1))
        .into_iter()
        .enumerate()
        .map(|(i, l)| {
            let lead = if i == 0 { "› " } else { "  " };
            let mut spans = vec![Span::styled(lead, p.fg(TEXT)), Span::styled(l, text)];
            if i == 0 && !word.is_empty() {
                spans.push(Span::styled(format!("  {word}"), p.fg(MUTED)));
            }
            Line::from(spans)
        })
        .collect()
}

#[cfg(test)]
thread_local! {
    /// Full transcript rebuilds on this thread (tests count them).
    static REBUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A fold's line is owned by its first row with this bit set (see
/// [`Hits::rows`]), so a click on it reaches the fold. Item indices never
/// come near it.
pub const FOLD_LINE: usize = 1 << (usize::BITS - 1);

/// One step of the transcript: an item, or a fold of quiet tool rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Entry {
    Item(usize),
    Fold(Vec<usize>),
}

/// How a tool row sits in the transcript.
#[derive(PartialEq)]
enum RowKind {
    /// Settled and nothing to look at: folds.
    Quiet,
    /// In flight: under the fold.
    Running,
    /// Blocked, failed, `would …`, or asking: its own line.
    Attention,
}

fn row_kind(s: &PaneState, r: &ToolRow) -> RowKind {
    let asked = s
        .ask_tag
        .iter()
        .chain(s.asks_waiting.iter().map(|(t, _)| t))
        .any(|t| t.call.as_deref() == Some(r.call_id.as_str()));
    match r.verdict.as_deref() {
        _ if asked => RowKind::Attention,
        None => RowKind::Running,
        Some("blocked") | Some("error") => RowKind::Attention,
        // An ask cut by an interrupt: not a block, but it was asked.
        Some("not run") if r.asked => RowKind::Attention,
        Some(v) if v.starts_with("would") => RowKind::Attention,
        Some(_) => RowKind::Quiet,
    }
}

/// The transcript in drawing order. Consecutive tool rows of one model
/// round fold: quiet rows into one fold (its rows follow while open),
/// calls in flight under it, and a row that needs attention on its own
/// line, ending the fold. The next model round ends it too.
pub(crate) fn transcript_order(s: &PaneState) -> Vec<Entry> {
    if !s.rows_now() {
        return quiet_order(s);
    }
    rows_order(s)
}

/// A subagent's rows under the `agent` (or `plan`) call that started
/// them: the child to its parent, and the parent to its children in order.
/// A child's own `agent` call holds its children the same way, so the
/// rows nest as deep as the team does.
#[derive(Default)]
pub(crate) struct AgentTree {
    pub parent: std::collections::HashMap<usize, usize>,
    pub kids: std::collections::HashMap<usize, Vec<usize>>,
}

impl AgentTree {
    /// How many `agent` rows row `n` sits under (0 for the top agent's).
    pub(crate) fn depth(&self, n: usize) -> usize {
        let mut d = 0;
        let mut at = n;
        while let Some(&p) = self.parent.get(&at) {
            d += 1;
            at = p;
        }
        d
    }
}

/// The member path a row's tool names (`one · two` for `one · two · read`),
/// `root` for the top agent's own calls.
fn owner_path(tool: &str) -> &str {
    tool.rsplit_once(" · ").map_or("root", |(o, _)| o)
}

/// Which rows are a subagent's, by the rule the quiet transcript uses: a
/// child's row joins the call that started it, wherever it arrives.
pub(crate) fn agent_tree(s: &PaneState) -> AgentTree {
    let mut t = AgentTree::default();
    // Each owner's latest `agent` or `plan` row, and each member's row.
    let mut spawn: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut child: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for (n, item) in s.items.iter().enumerate() {
        match item {
            Item::Tool(r) => {
                let owner = owner_path(&r.tool);
                if owner != "root" {
                    // The member's own row, else the latest spawn of the
                    // nearest owner above it.
                    let mut up = owner;
                    let p = loop {
                        if let Some(&p) = child.get(up) {
                            break Some(p);
                        }
                        let above = owner_path(up);
                        if let Some(&p) = spawn.get(above) {
                            break Some(p);
                        }
                        if above == "root" {
                            break None;
                        }
                        up = above;
                    };
                    if let Some(p) = p {
                        child.insert(owner.to_string(), p);
                        t.parent.insert(n, p);
                        t.kids.entry(p).or_default().push(n);
                    }
                }
                if matches!(base_tool(&r.tool), "agent" | "plan") {
                    spawn.insert(owner.to_string(), n);
                    if let Some(name) = started_member(&r.outcome) {
                        let path = if owner == "root" {
                            name.to_string()
                        } else {
                            format!("{owner} · {name}")
                        };
                        child.insert(path, n);
                    }
                }
            }
            Item::User(_) => {
                spawn.clear();
                child.clear();
            }
            _ => {}
        }
    }
    t
}

/// The rows under `n` while it is open, each open row's own rows after it:
/// Enter opens one level.
fn push_open(tree: &AgentTree, n: usize, open: &dyn Fn(usize) -> bool, out: &mut Vec<Entry>) {
    if !open(n) {
        return;
    }
    if let Some(kids) = tree.kids.get(&n) {
        for &k in kids {
            out.push(Entry::Item(k));
            push_open(tree, k, open, out);
        }
    }
}

/// The rows transcript in drawing order: one row per call, in the order
/// the model issued them. A subagent's rows follow its `agent` row only
/// while that row is open.
fn rows_order(s: &PaneState) -> Vec<Entry> {
    let tree = agent_tree(s);
    let expanded = |n: usize| matches!(s.items.get(n), Some(Item::Tool(r)) if r.expanded);
    let mut out = Vec::new();
    for (n, item) in s.items.iter().enumerate() {
        // A strategist line that changed nothing (`0 → 0`) never shows; one
        // that did shows under its call while that row is open.
        if let Item::Note(NoteKind::Compaction, t) = item
            && let Some(changed) = strategist_change(t)
        {
            if !changed {
                continue;
            }
            if let Some(Entry::Item(last)) = out.last()
                && matches!(s.items.get(*last), Some(Item::Tool(_)))
            {
                if expanded(*last) {
                    out.push(Entry::Item(n));
                }
                continue;
            }
        }
        if tree.parent.contains_key(&n) {
            continue;
        }
        out.push(Entry::Item(n));
        push_open(&tree, n, &expanded, &mut out);
    }
    out
}

/// The text a settled bare heredoc call prints, for the quiet transcript
/// (the rows mode keeps the tool row; a failed call keeps its row too).
fn shown_in_quiet<'a>(s: &'a PaneState, r: &ToolRow) -> Option<&'a str> {
    if s.rows_now() || row_kind(s, r) != RowKind::Quiet {
        return None;
    }
    s.shown_out.get(&r.call_id).map(String::as_str)
}

/// A tool row that stays on its own line in the quiet transcript: an ask
/// and its answer, a denial, a `would …` of observe mode, and a command
/// the user ran with `!`.
fn inline_when_quiet(s: &PaneState, r: &ToolRow) -> bool {
    r.asked
        || is_refusal(r)
        || r.call_id.starts_with("user-")
        || shown_in_quiet(s, r).is_some()
        || (row_kind(s, r) == RowKind::Attention && r.verdict.as_deref() != Some("error"))
}

/// The quiet transcript (the default): every tool row of one assistant
/// step, the rows between two other items, folds under one line, and a
/// subagent's rows join the step that started it (the one holding the
/// top agent's last `agent` or `plan` call) wherever they arrive. Asks,
/// their answers, denials and `!` commands keep their own lines;
/// compaction notes are not shown (the drawer has the last one).
fn quiet_order(s: &PaneState) -> Vec<Entry> {
    quiet_entries(s, false)
}

/// The quiet transcript's steps as folds, for the drawer (which lists the
/// passing checks under the call they followed); the transcript itself
/// draws no fold line.
pub(crate) fn quiet_folds(s: &PaneState) -> Vec<Vec<usize>> {
    quiet_entries(s, true)
        .into_iter()
        .filter_map(|e| match e {
            Entry::Fold(rows) => Some(rows),
            _ => None,
        })
        .collect()
}

/// A call the harness itself refused (arguments not accepted, a fence or
/// an approach refusal): its kind is the head of the row's `error: <kind>`
/// outcome. Ordinary tool failures are not.
pub(crate) fn is_refusal(r: &ToolRow) -> bool {
    r.verdict.as_deref() == Some("error")
        && r.outcome.strip_prefix("error: ").is_some_and(|k| {
            k.starts_with("arguments not accepted")
                || k.starts_with("Fence")
                || k.starts_with("EgressDenied")
                || k.starts_with("Approach")
        })
}

/// An image note the harness says (an image that made room for a newer
/// one, or one not sent).
fn is_image_note(t: &str) -> bool {
    t.starts_with("image dropped to make room") || t.starts_with("image not sent")
}

/// A note the quiet transcript leaves out because the drawer (Decisions,
/// Notices) and the audit carry it: a review hold, an image note, and a
/// checkpoint line while the goal goes on. Every `decided:` line and a
/// checkpoint that leads to an ask or ends the goal stay.
fn quiet_hides(s: &PaneState, n: usize, k: NoteKind, t: &str) -> bool {
    match k {
        NoteKind::Decision => {
            if t.starts_with("review · held ") {
                return true;
            }
            // A `decided:` line always stays: the drawer shows only a
            // count, and the answer is what the person wants to read.
            if t.starts_with("decided: ") {
                return false;
            }
            t.starts_with("checkpoint: ") && goal_continues_after(s, n)
        }
        NoteKind::Hint => is_image_note(t),
        _ => false,
    }
}

/// The item after note `n` (other notes skipped) is the goal's own
/// `continue` line: the goal goes on, so the checkpoint led nowhere.
fn goal_continues_after(s: &PaneState, n: usize) -> bool {
    s.items
        .iter()
        .skip(n + 1)
        .find(|i| !matches!(i, Item::Note(..)))
        .is_some_and(
            |i| matches!(i, Item::Muted(m) if m.starts_with("goal ") && m.ends_with("continue")),
        )
}

/// The quiet transcript's one muted line for a finished run of calls:
/// `6 calls · click ×3, snapshot, wait_for, decide`, names as the drawer
/// shows them (`leads`: an MCP server's shared lead dropped), at most
/// [`SUMMARY_COLS`] columns and never wider than `w`. Failed, held and
/// not-run calls are not counted among the calls that ran: they follow as
/// `· 1 failed: read`, `· 1 held`, `· 1 not run`. `None` while a call of
/// the run still runs, or when there is nothing to say.
fn quiet_summary(
    s: &PaneState,
    leads: &std::collections::HashMap<String, String>,
    rows: &[usize],
    w: usize,
    p: Pal,
) -> Option<Line<'static>> {
    let mut counts: Vec<(String, usize)> = Vec::new();
    let mut failed: Vec<String> = Vec::new();
    let (mut ran, mut held, mut not_run) = (0usize, 0usize, 0usize);
    for &n in rows {
        let Some(Item::Tool(r)) = s.items.get(n) else {
            continue;
        };
        if r.verdict.is_none() && !r.waiting && s.running && n >= s.turn_first_item {
            return None;
        }
        let name = match mcp_parts(&r.tool) {
            Some((server, name)) => leads
                .get(&server)
                .and_then(|l| name.strip_prefix(l.as_str()))
                .filter(|n| !n.is_empty())
                .map_or(name.clone(), str::to_string),
            None => govrun_tui::sanitize(base_tool(&r.tool)),
        };
        // A name never carries the summary's own marks (`×`, `,`).
        let name: String = name
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | ':') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        match r.verdict.as_deref() {
            Some("held") => held += 1,
            // A call the stop left without a result never ran.
            Some("not run") | None => not_run += 1,
            v => {
                ran += 1;
                if v == Some("error") && !failed.contains(&name) {
                    failed.push(name.clone());
                }
                match counts.iter_mut().find(|(t, _)| *t == name) {
                    Some(c) => c.1 += 1,
                    None => counts.push((name, 1)),
                }
            }
        }
    }
    if ran + held + not_run == 0 {
        return None;
    }
    let failed_calls = rows
        .iter()
        .filter(|&&n| matches!(s.items.get(n), Some(Item::Tool(r)) if r.verdict.as_deref() == Some("error")))
        .count();
    let times = govrun_tui::glyph("×", "x");
    let names = counts
        .iter()
        .map(|(t, c)| {
            if *c > 1 {
                format!("{t} {times}{c}")
            } else {
                t.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    let mut tail: Vec<String> = Vec::new();
    if failed_calls > 0 {
        tail.push(format!("{failed_calls} failed: {}", failed.join(", ")));
    }
    if held > 0 {
        tail.push(format!("{held} held"));
    }
    if not_run > 0 {
        tail.push(format!("{not_run} not run"));
    }
    let room = SUMMARY_COLS.min(w);
    let tail_text = tail.join(" · ");
    let text = if ran > 0 {
        let head = format!("{ran} {}", if ran == 1 { "call" } else { "calls" });
        let sep = " · ";
        let tail_cols = if tail.is_empty() {
            0
        } else {
            sep.width() + tail_text.width()
        };
        // The names give way first: the tail (failed, held, not run) stays.
        let names_room = room.saturating_sub(head.width() + sep.width() + tail_cols);
        let mut parts = vec![head];
        if names_room >= 2 {
            parts.push(fit(&names, names_room));
        }
        if !tail.is_empty() {
            parts.push(tail_text);
        }
        parts.join(sep)
    } else {
        tail_text
    };
    Some(Line::styled(fit(&text, room), p.fg(MUTED)))
}

/// The widest the quiet transcript's call summary runs.
const SUMMARY_COLS: usize = 60;

fn quiet_entries(s: &PaneState, folds: bool) -> Vec<Entry> {
    let mut step_of: Vec<Option<usize>> = vec![None; s.items.len()];
    let mut steps: Vec<Vec<usize>> = Vec::new();
    let mut open: Option<usize> = None;
    let mut spawn: Option<usize> = None;
    // A subagent's name to the step that started it, for this turn only:
    // names come back in later turns (`explore-1` again once the first is
    // done), so a new user message drops every link.
    let mut child: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for (n, item) in s.items.iter().enumerate() {
        match item {
            Item::Tool(r) => {
                let owner = owner_of(&r.tool);
                let known = (owner != "root")
                    .then(|| child.get(owner).copied())
                    .flatten();
                let step = match known {
                    Some(step) => step,
                    None => {
                        let parent = if owner == "root" { None } else { spawn };
                        let step = match parent.or(open) {
                            Some(step) => step,
                            None => {
                                steps.push(Vec::new());
                                steps.len() - 1
                            }
                        };
                        if owner == "root" || parent.is_none() {
                            open = Some(step);
                        }
                        if owner != "root" {
                            child.insert(owner.to_string(), step);
                        }
                        step
                    }
                };
                if owner == "root" && matches!(r.tool.as_str(), "agent" | "plan") {
                    spawn = Some(step);
                    // `agent explore-1 · started · …` (wait=false) names the
                    // member: its rows belong here, whatever came before.
                    if let Some(name) = started_member(&r.outcome) {
                        child.insert(name.to_string(), step);
                    }
                }
                if !inline_when_quiet(s, r) {
                    steps[step].push(n);
                    step_of[n] = Some(step);
                }
            }
            Item::Note(NoteKind::Compaction, _) => {}
            Item::User(_) => {
                open = None;
                spawn = None;
                child.clear();
            }
            _ => open = None,
        }
    }
    // A passing check folds into its step's line; a failing one stays.
    let folded: std::collections::HashSet<usize> =
        steps.iter().flat_map(|rows| fold_checks(s, rows)).collect();
    let mut out = Vec::new();
    for (n, item) in s.items.iter().enumerate() {
        match item {
            Item::Note(NoteKind::Sensor, _) if folded.contains(&n) => {}
            // A step's rows are not in the quiet transcript: no fold line, the
            // governance column and the status row carry them.
            Item::Tool(_) => match step_of[n] {
                None => out.push(Entry::Item(n)),
                Some(step) if folds && steps[step].first() == Some(&n) => {
                    out.push(Entry::Fold(steps[step].clone()));
                }
                Some(_) => {}
            },
            // What `/compact` said outside a turn is slash output: shown.
            Item::Note(NoteKind::Compaction, _) if !s.compact_inline.contains(&n) => {}
            // Harness lines the drawer and the audit already carry.
            Item::Note(k, text) if quiet_hides(s, n, *k, text) => {}
            _ => out.push(Entry::Item(n)),
        }
    }
    out
}

/// The passing checks (`✓ cargo check · 0.0 s`) that followed a step's
/// last call: they fold into its quiet line. A failing or skipped check
/// is not among them.
pub(crate) fn fold_checks(s: &PaneState, rows: &[usize]) -> Vec<usize> {
    let Some(&last) = rows.iter().max() else {
        return Vec::new();
    };
    s.items
        .iter()
        .enumerate()
        .skip(last + 1)
        .take_while(|(_, i)| matches!(i, Item::Note(NoteKind::Sensor | NoteKind::Compaction, _)))
        .filter(|(_, i)| matches!(i, Item::Note(NoteKind::Sensor, t) if t.starts_with('✓')))
        .map(|(n, _)| n)
        .collect()
}

/// The member an `agent` call started without waiting, from its outcome
/// (`agent explore-1 · started · use agent_wait to collect`).
fn started_member(outcome: &str) -> Option<&str> {
    let rest = outcome.trim().strip_prefix("agent ")?;
    let (name, tail) = rest.split_once(" · ")?;
    tail.starts_with("started").then_some(name.trim())
}

/// What `/transcript` says about the setting.
pub fn transcript_line(rows: bool) -> &'static str {
    if rows {
        "transcript rows · every tool call on its own live row · /transcript quiet folds them"
    } else {
        "transcript quiet · one summary line per run of calls, the calls are in the governance drawer · /transcript rows shows every call"
    }
}

/// A compaction note as the drawer shows it: no `compaction: ` lead and
/// no `this turn` (the row counts the turn's notes itself).
pub(crate) fn compaction_shown(t: &str) -> String {
    let t = t.trim();
    let t = t.strip_prefix("compaction: ").unwrap_or(t);
    shown(&t.replace(" this turn", ""))
}

/// A context-strategist line (`compress · glob results capped and
/// TOON-encoded (12 → 3 rows)`): `Some(false)` when its numbers say nothing
/// changed (`0 → 0`, `N → N`), `Some(true)` otherwise; `None` for any
/// other note.
pub fn strategist_change(t: &str) -> Option<bool> {
    let t = t.trim();
    let t = t.strip_prefix("compaction: ").unwrap_or(t);
    let (word, _) = t.split_once(" · ")?;
    if !matches!(word, "select" | "write" | "compress" | "isolate") {
        return None;
    }
    let numbers = t
        .rfind('(')
        .and_then(|at| t[at + 1..].trim_end().strip_suffix(')'))
        .and_then(|inner| inner.split_once(" → "))
        .and_then(|(a, b)| Some((a.split_whitespace().next()?, b.split_whitespace().next()?)));
    Some(numbers.is_none_or(|(a, b)| a != b))
}

/// A fold's line: `● 7 tool calls · read ×5 · grep ×2 · allowed`, muted.
fn fold_line(
    s: &PaneState,
    rows: &[usize],
    open: bool,
    selected: bool,
    w: usize,
    p: Pal,
) -> Line<'static> {
    let mut counts: Vec<(String, usize)> = Vec::new();
    let mut words: Vec<String> = Vec::new();
    for &n in rows {
        let Some(Item::Tool(r)) = s.items.get(n) else {
            continue;
        };
        // An MCP call counts per server and tool, by its label.
        let name = if mcp_parts(&r.tool).is_some() {
            tool_label(&r.tool)
        } else {
            r.tool.clone()
        };
        match counts.iter_mut().find(|(t, _)| *t == name) {
            Some(c) => c.1 += 1,
            None => counts.push((name, 1)),
        }
        let word = verdict_word(r.verdict.as_deref().unwrap_or(""), s.info.enforced);
        if !words.contains(&word) {
            words.push(word);
        }
    }
    // Most frequent first; ties keep first-seen order.
    counts.sort_by_key(|c| std::cmp::Reverse(c.1));
    let mut names: Vec<String> = counts
        .iter()
        .take(4)
        .map(|(t, c)| format!("{t} {}{c}", govrun_tui::glyph("×", "x")))
        .collect();
    if counts.len() > 4 {
        names.push(govrun_tui::glyph("…", "~").to_string());
    }
    // Calls that did not run are counted apart: `allowed` or `recorded`
    // never speaks for them.
    let not_run = rows
        .iter()
        .filter(|&&n| {
            matches!(s.items.get(n), Some(Item::Tool(r)) if r.verdict.as_deref() == Some("not run"))
        })
        .count();
    words.retain(|w| w != "not run");
    let ran = match words.as_slice() {
        [] => None,
        [one] => Some(one.clone()),
        _ if s.info.enforced => Some("allowed".to_string()),
        _ => Some("recorded".to_string()),
    };
    let word = match ran {
        Some(w) if not_run > 0 => format!("{w} · {not_run} not run"),
        Some(w) => w,
        None => "not run".to_string(),
    };
    // The grid's glyphs: `▸` selected, else `●`; an open fold
    // shows by its rows under it.
    let _ = open;
    let lead = if selected {
        govrun_tui::glyph(GLYPH_SELECTED, ">")
    } else {
        govrun_tui::glyph(GLYPH_RAN, "*")
    };
    let text = format!(
        "{lead} {} tool calls · {} · {word}",
        rows.len(),
        names.join(" · ")
    );
    let text = fit(&text, w);
    if selected {
        // The marker and the rest, one band across the row.
        let cut = text.char_indices().nth(1).map_or(text.len(), |(i, _)| i);
        let mut spans = vec![
            Span::raw(text[..cut].to_string()),
            Span::raw(text[cut..].to_string()),
        ];
        select_row(&mut spans, w, p);
        return Line::from(spans);
    }
    Line::from(Span::styled(text, p.fg(MUTED)))
}

#[cfg(test)]
pub(crate) fn tool_line(
    r: &ToolRow,
    enforced: bool,
    selected: bool,
    w: usize,
    p: Pal,
) -> Line<'static> {
    tool_line_at(r, enforced, selected, w, p, None)
}

/// Who blocked a call, from its outcome's `blocked by <source>: <reason>`
/// lead: `you` for a denial here, `rule 2` for a policy rule, else the
/// source as the gate names it (`hook`, `app`, `default`); `None` when
/// the outcome names nobody.
pub(crate) fn blocked_by(outcome: &str) -> Option<String> {
    let first = shown(outcome.lines().next().unwrap_or(""));
    let rest = first.strip_prefix("blocked by ")?;
    let source = rest.split_once(": ").map_or(rest, |(s, _)| s).trim();
    let who = match source {
        "" => return None,
        "user" => "you",
        // `behaviour rule secret-write` reads `blocked · secret-write`.
        s if s.starts_with("behaviour rule ") => &s["behaviour rule ".len()..],
        s => s.strip_prefix("policy ").unwrap_or(s),
    };
    Some(who.to_string())
}

/// A blocked call's reason in one or two plain words for its live row
/// (`protected`, `secret`, `refused by you`, `policy`); the full reason
/// stays in the expanded view. `None` when the outcome names nobody.
pub(crate) fn plain_blocked(outcome: &str) -> Option<&'static str> {
    let first = shown(outcome.lines().next().unwrap_or("")).to_lowercase();
    let rest = first.strip_prefix("blocked by ")?;
    let (source, reason) = rest.split_once(": ").unwrap_or((rest, ""));
    let secret = ["secret", "credential", "token", "private key", "api key"];
    let has = |s: &str| secret.iter().any(|w| s.contains(w));
    Some(match source.trim() {
        "user" => "refused by you",
        s if s.contains("safety floor") => {
            if has(reason) {
                "secret"
            } else {
                "protected"
            }
        }
        s if s.contains("secret") => "secret",
        s if s.starts_with("policy") || s.contains("rule") => "policy",
        s if s.contains("session") => "session",
        "hook" => "hook",
        "app" => "app",
        "default" => "default",
        _ => "policy",
    })
}

/// The one wording of a blocked call on every row: `blocked · you` for a
/// denial here, `blocked · rule 2` for a rule, `blocked` when the outcome
/// names nobody. The reason stays in the expanded row under it.
pub(crate) fn blocked_word(outcome: &str) -> String {
    match blocked_by(outcome) {
        Some(who) => format!("blocked · {who}"),
        None => "blocked".to_string(),
    }
}

/// A call that never ran: `not run · interrupted` for an ask the turn's
/// stop closed (Ctrl-C), as the column and the drawer word it; plain `not
/// run` otherwise.
pub(crate) fn not_run_word(r: &ToolRow) -> String {
    if r.asked && r.outcome.contains("interrupted") {
        "not run · interrupted".to_string()
    } else {
        "not run".to_string()
    }
}

/// A step of the agent loop, named on the harness's live row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Results read, edits checked, the brief or the context compacted.
    Perceive,
    /// The model call.
    Think,
    /// A tool runs, a file is written, or an ask waits for the user.
    Act,
}

impl Step {
    /// The Warden's pose in this step (an ask, a block or a flag
    /// overrides it).
    pub fn pose(self) -> WardenState {
        match self {
            Step::Perceive => WardenState::Sensor,
            Step::Think => WardenState::Waiting,
            Step::Act => WardenState::Tool,
        }
    }
}

/// The step the pane is in, with what it is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveStep {
    pub step: Step,
    /// `thinking`, `running bash · ls`, `reading 2 tool results`, …
    pub detail: String,
    /// The time so far, where the detail does not carry it.
    pub elapsed: Option<Duration>,
    /// An ask is pending: the detail reads in the warning colour.
    pub ask: bool,
}

/// The transcript's wait line: the dots and the detail, the time at the
/// right edge (`●◦·  thinking        4 s`, `running bash · ls`,
/// `checking · …`). The loop's steps are not named on screen; they only
/// pick the Warden's pose.
pub(crate) fn step_line(
    s: &PaneState,
    live: &LiveStep,
    width: Option<usize>,
    p: Pal,
) -> Line<'static> {
    let mut spans = crate::waiting::waiting_dots(s.wait_tick, s.wait_style(p));
    spans.push(Span::raw("  "));
    let detail_style = if live.ask {
        p.fg(WARNING)
    } else {
        p.fg(SECONDARY)
    };
    let time = crate::waiting::elapsed_text(live.elapsed);
    spans.push(Span::styled(live.detail.clone(), detail_style));
    if let Some(t) = time {
        let used: usize = spans.iter().map(|x| x.content.width()).sum();
        match width {
            Some(w) if used + 3 + t.width() <= w => {
                spans.push(Span::raw(" ".repeat(w - used - t.width())));
                spans.push(Span::styled(t, detail_style));
            }
            _ => spans.push(Span::styled(format!(" · {t}"), detail_style)),
        }
    }
    Line::from(spans)
}

/// The clock a call in flight counts its time on (its row is
/// still, `◦`, with no dots of its own).
#[derive(Debug, Clone, Copy)]
pub(crate) struct WaitCtx {
    pub now: Instant,
}

impl WaitCtx {
    /// The clock as `s` reads it.
    pub(crate) fn of(s: &PaneState, _p: Pal) -> WaitCtx {
        WaitCtx { now: s.now() }
    }
}

/// `docs.rs` from `https://docs.rs/x`: a fetch's host, never the
/// credentials of `https://user:token@host/`.
fn fetch_host(subject: &str) -> String {
    let rest = subject.split("://").nth(1).unwrap_or(subject);
    let authority = rest.split(['/', ' ', '?', '#']).next().unwrap_or(rest);
    authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host)
        .to_string()
}

/// Columns of a sensor command on the status line (`checking · …`).
const SENSOR_COLS: usize = 40;

/// Columns kept for the time at a running row's right edge from its
/// start, so the subject is cut once and never again as the time shows.
const TIME_COLS: usize = 8;

/// The glyph of a call that ran.
pub const GLYPH_RAN: &str = "●";
/// The glyph of a call that was blocked or failed.
pub const GLYPH_BLOCKED: &str = "✗";
/// The glyph of a call still waiting (for an answer, or to finish), or
/// one that never ran (it never left the wait).
pub const GLYPH_WAITING: &str = "◦";
/// The glyph of the selected row.
pub const GLYPH_SELECTED: &str = "▸";

/// A call row's glyph, plain in an ASCII terminal.
fn call_glyph(g: &'static str) -> &'static str {
    match g {
        GLYPH_RAN => govrun_tui::glyph(GLYPH_RAN, "*"),
        GLYPH_BLOCKED => govrun_tui::glyph(GLYPH_BLOCKED, "x"),
        GLYPH_WAITING => govrun_tui::glyph(GLYPH_WAITING, "o"),
        _ => g,
    }
}

/// The least a row's target keeps before its time gives way.
const TARGET_MIN_COLS: usize = 8;

/// A settled call shows its time from this long (`0.1 s`); quicker ones
/// would only ever read `0.0 s`.
pub const ROW_TIME_FROM: Duration = Duration::from_millis(100);

/// A row's time: a settled call's `1.2 s` (from [`ROW_TIME_FROM`]); a
/// call in flight (with `wait`) its whole seconds so far, from two
/// seconds.
fn row_time(r: &ToolRow, wait: Option<WaitCtx>) -> Option<String> {
    if let Some(t) = r.took {
        return (t >= ROW_TIME_FROM).then(|| govrun_tui::took_text(t.as_millis() as u64));
    }
    let wait = wait?;
    if r.verdict.is_some() || r.waiting {
        return None;
    }
    let elapsed = r.started.map(|t| wait.now.saturating_duration_since(t));
    crate::waiting::elapsed_text(elapsed)
}

/// One tool row on the transcript's grid: `<glyph> <tool> ·
/// <target> · <verdict>`, the time right-aligned on the same row. The
/// glyph is `●` ran, `✗` blocked (or failed), `◦` waiting, in flight or
/// never run, `▸` selected; the target is clipped from the left with
/// `…` so the row fits, the time giving way first when it would not. A
/// blocked row reads [`blocked_word`] (`blocked · you`, `blocked · rule
/// 2`) in the transcript and the drawer alike. With `wait`, a call in
/// flight counts its time from its start.
pub(crate) fn tool_line_at(
    r: &ToolRow,
    enforced: bool,
    selected: bool,
    w: usize,
    p: Pal,
    wait: Option<WaitCtx>,
) -> Line<'static> {
    tool_line_tag(r, None, enforced, selected, w, p, wait)
}

/// [`tool_line_at`] with the behaviour rule that asked, noted or stopped
/// after the call named after its word: `asked · test-tamper`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn tool_line_tag(
    r: &ToolRow,
    tag: Option<&str>,
    enforced: bool,
    selected: bool,
    w: usize,
    p: Pal,
    wait: Option<WaitCtx>,
) -> Line<'static> {
    tool_line_lead(r, tag, enforced, selected, w, p, wait, None)
}

#[cfg(test)]
thread_local! {
    static LEADS_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many times [`mcp_shared_leads`] ran on this thread (tests).
#[cfg(test)]
pub(crate) fn leads_calls() -> usize {
    LEADS_CALLS.with(|c| c.get())
}

/// The leading `_` segment every tool of one MCP server shares among
/// `tools` (`browser_` for `browser_click` and `browser_snapshot`), by
/// the server as [`mcp_parts`] shows it: known only once two different
/// tools of the server were seen, and only when each keeps a rest.
pub(crate) fn mcp_shared_leads<'a>(
    tools: impl Iterator<Item = &'a str>,
) -> std::collections::HashMap<String, String> {
    #[cfg(test)]
    LEADS_CALLS.with(|c| c.set(c.get() + 1));
    let mut by: std::collections::HashMap<String, Vec<String>> = Default::default();
    for t in tools {
        if let Some((server, name)) = mcp_parts(t) {
            let names = by.entry(server).or_default();
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    by.into_iter()
        .filter_map(|(server, names)| {
            if names.len() < 2 {
                return None;
            }
            let (head, _) = names[0].split_once('_')?;
            let lead = format!("{head}_");
            names
                .iter()
                .all(|n| n.len() > lead.len() && n.starts_with(&lead))
                .then_some((server, lead))
        })
        .collect()
}

/// An MCP call's label when even `mcp … · <tool>` does not fit: `mcp ·
/// <tool>`, the server gone and the tool's `lead` (shared with the
/// server's other tools) dropped: `mcp · click`.
fn compact_label(tool: &str, lead: Option<&str>) -> Option<String> {
    let (_, name) = mcp_parts(tool)?;
    let name = lead
        .and_then(|l| name.strip_prefix(l))
        .filter(|n| !n.is_empty())
        .map_or(name.clone(), str::to_string);
    Some(format!("{}mcp · {name}", owner_lead(tool)))
}

/// A settled call's state word in its short form, for a row too narrow
/// for the long one: `allowed` is `ok`, `recorded` is `rec`.
fn short_state(state: &str) -> &str {
    match state {
        "allowed" => "ok",
        "recorded" => "rec",
        other => other,
    }
}

/// [`tool_line_tag`], an MCP call's tool named without `lead` (see
/// [`mcp_shared_leads`]) when the row is too narrow for `mcp … · <tool>`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn tool_line_lead(
    r: &ToolRow,
    tag: Option<&str>,
    enforced: bool,
    selected: bool,
    w: usize,
    p: Pal,
    wait: Option<WaitCtx>,
    lead: Option<&str>,
) -> Line<'static> {
    let (glyph, word, style) = match r.verdict.as_deref() {
        None if r.waiting => (GLYPH_WAITING, "waiting for you".to_string(), p.fg(WARNING)),
        None => (GLYPH_WAITING, "running".to_string(), p.fg(MUTED)),
        Some("blocked") => (GLYPH_BLOCKED, blocked_word(&r.outcome), p.fg(DANGER)),
        Some("error") => (GLYPH_BLOCKED, "error".to_string(), p.fg(DANGER)),
        Some("not run") => (GLYPH_WAITING, not_run_word(r), p.fg(MUTED)),
        Some(v) if v.starts_with("would") => (GLYPH_RAN, verdict_word(v, enforced), p.fg(WARNING)),
        // `recorded` (observed) is muted; `allowed` takes the allow colour.
        Some(v) => {
            let word = verdict_word(v, enforced);
            let style = if word == "recorded" {
                p.fg(MUTED)
            } else {
                p.fg(SUCCESS)
            };
            (GLYPH_RAN, word, style)
        }
    };
    let mut word = match tag {
        Some(t) if r.verdict.is_some() && !word.ends_with(t) => format!("{word} · {t}"),
        _ => word,
    };
    let mcp_lead = lead;
    let lead = if selected {
        govrun_tui::glyph(GLYPH_SELECTED, ">")
    } else {
        call_glyph(glyph)
    };
    // The command for bash, else the intent (which can repeat the tool
    // name, `bash · read`); a fetch names its host, never credentials.
    let tool = tool_label(&r.tool);
    let (subject, _) = tool_subject(r);
    let subject = if base_tool(&r.tool) == "fetch" {
        fetch_host(&subject)
    } else if base_tool(&r.tool) == govrun_agent::goal_tool::GOAL_DONE_TOOL {
        // The agent's evidence is prose: it is on the transcript and in
        // the `goal met?` ask; the row says only what the call is.
        "claimed".to_string()
    } else {
        subject
    };
    let sep = " · ";
    // The state word (`blocked`, `not run`, `running`) is never cut: a
    // long tool name gives way first. A built-in one is cut to about a
    // third of the row; an MCP call's server goes first, then the
    // target down to one column, and its tool only after both.
    let mut state = word.split(" · ").next().unwrap_or(&word).to_string();
    let mut want = subject.width().min(TARGET_MIN_COLS);
    let others = |want: usize, state: &str| {
        2 + if subject.is_empty() {
            0
        } else {
            sep.width() + want
        } + sep.width()
            + state.width()
    };
    let tool = if others(want, &state) + tool.width() <= w {
        tool
    } else if let Some(least) = label_least(&r.tool) {
        let room = w.saturating_sub(others(want, &state));
        if least > room && !subject.is_empty() {
            want = want.saturating_sub(least - room).max(1);
        }
        let room = w.saturating_sub(others(want, &state));
        match compact_label(&r.tool, mcp_lead).filter(|_| least > room) {
            // A row waiting for your answer names its server: the tool's
            // name gives way at its end instead.
            Some(_) if r.waiting => fit(&tool_label(&r.tool), room),
            // Even `mcp … · <tool>` does not fit: the server goes, then
            // the tool's shared lead, then the state word shortens; the
            // tool is cut at its end only after all of them.
            Some(compact) => {
                if r.verdict.is_some() {
                    let short = short_state(&state).to_string();
                    if short != state {
                        word = format!("{short}{}", &word[state.len()..]);
                        state = short;
                    }
                }
                fit(&compact, w.saturating_sub(others(want, &state)))
            }
            None => fit_label(&r.tool, w.saturating_sub(others(want, &state))),
        }
    } else {
        fit(&tool, (w / 3).max(4))
    };
    let head = format!("{lead} {tool}");
    let mut tail = word;
    let mut time = row_time(r, wait);
    // A call in flight keeps its time's columns from the start, so its
    // target is cut once and never again as the time shows.
    let in_flight = r.verdict.is_none() && !r.waiting && wait.is_some();
    let slot = |time: &Option<String>| {
        let t = time.as_ref().map_or(0, |t| t.width() + 2);
        if in_flight { t.max(TIME_COLS) } else { t }
    };
    // The decision model's tag, after the verdict and before the time.
    let tag = r.scored.then(|| govrun_tui::theme::decision_tag(p.0));
    // An image the call put into the context: muted `img`.
    let img = r.image.then(|| govrun_tui::theme::image_tag(p.0));
    let tag_w = tag.map_or(0, |t| 1 + t.width()) + img.map_or(0, |t| 1 + t.width());
    let fixed = |tail: &str, time: &Option<String>| {
        head.width()
            + if subject.is_empty() { 0 } else { sep.width() }
            + sep.width()
            + tail.width()
            + tag_w
            + slot(time)
    };
    // The time gives way first, then a long verdict (a blocked call's
    // reason) before the target shrinks under its least.
    if time.is_some() && fixed(&tail, &time) + want > w {
        time = None;
    }
    if fixed(&tail, &time) + want > w {
        // The reason goes first, whole, then the state word is cut only
        // where nothing else is left.
        tail = if fixed(&state, &time) + want <= w {
            state.clone()
        } else {
            let over = fixed(&state, &time) + want - w;
            fit(&state, state.width().saturating_sub(over).max(1))
        };
    }
    let room = w.saturating_sub(fixed(&tail, &time));
    let mut spans = vec![
        Span::styled(format!("{lead} "), style),
        Span::styled(tool, p.fg(TEXT)),
    ];
    if !subject.is_empty() {
        spans.push(Span::styled(sep, p.fg(MUTED)));
        spans.push(Span::styled(fit_left(&subject, room), p.fg(SECONDARY)));
    }
    spans.push(Span::styled(sep, p.fg(MUTED)));
    spans.push(Span::styled(tail, style));
    if let Some(tag) = tag {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(tag, p.fg(govrun_tui::theme::AMBER)));
    }
    if let Some(tag) = img {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(tag, p.fg(MUTED)));
    }
    if let Some(t) = time {
        let used: usize = spans.iter().map(|x| x.content.width()).sum();
        let pad = w.saturating_sub(used + t.width()).max(2);
        spans.push(Span::raw(" ".repeat(pad)));
        spans.push(Span::styled(t, p.fg(MUTED)));
    }
    // Selected: one band across the row, whatever its parts' colours.
    if selected {
        select_row(&mut spans, w, p);
    }
    Line::from(spans)
}

/// A tool row's state, which picks its dot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Dot {
    /// Running: gray, pulsing between two grays.
    Running,
    /// Never ran (interrupted): gray, still.
    Skipped,
    /// Done: green.
    Done,
    /// An ask is open: orange.
    Waiting,
    /// Done with a note (`auto`, a rule's tag, `would block`): orange.
    Noted,
    /// Stopped by the floor, a rule or you: red.
    Blocked,
    /// Ran and failed (non-zero exit, tool error): red.
    Failed,
}

/// The dot's glyph: always `●` with colour; without colour the shape
/// carries the state (`◌` running, `●` done, `◐` waiting, `✕` blocked or
/// failed).
pub(crate) fn dot_glyph(d: Dot, color: bool) -> &'static str {
    use govrun_tui::glyph;
    if color {
        return glyph("●", "*");
    }
    match d {
        Dot::Running | Dot::Skipped => glyph("◌", "o"),
        Dot::Done => glyph("●", "*"),
        Dot::Waiting | Dot::Noted => glyph("◐", "@"),
        Dot::Blocked | Dot::Failed => glyph("✕", "x"),
    }
}

/// The dot's colour from the theme: gray running or queued (`bright` is
/// the pulse's other gray), green done, orange waiting or noted, red
/// blocked or failed.
pub(crate) fn dot_color(d: Dot, bright: bool) -> Color {
    match d {
        Dot::Running if bright => govrun_tui::theme::PULSE,
        Dot::Running | Dot::Skipped => MUTED,
        Dot::Done => SUCCESS,
        Dot::Waiting | Dot::Noted => WARNING,
        Dot::Blocked | Dot::Failed => DANGER,
    }
}

/// The least between two updates of a running row's output line.
const LIVE_EVERY: Duration = Duration::from_millis(250);

/// How long a running dot holds one gray.
const PULSE_MS: u128 = 700;

/// What a row draws besides its text: the clock (none in the cached
/// body), reduced motion, and a subagent row's count of calls.
#[derive(Clone, Copy, Default)]
pub(crate) struct RowCx {
    pub now: Option<Instant>,
    pub reduced: bool,
    pub calls: Option<usize>,
}

/// A time as the rows write it: `6.1s`, `41s`, `1m 05s`.
pub(crate) fn secs_text(d: Duration) -> String {
    let ms = d.as_millis();
    if ms < 10_000 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else if ms < 60_000 {
        format!("{}s", ms / 1000)
    } else {
        format!("{}m {:02}s", ms / 60_000, (ms / 1000) % 60)
    }
}

/// The exit code in a bash outcome (`bash x → exit 1, …`).
fn outcome_exit(outcome: &str) -> Option<i64> {
    let rest = outcome.split("→ exit ").nth(1)?;
    let end = rest.find(|c: char| !c.is_ascii_digit() && c != '-')?;
    rest[..end].parse().ok()
}

/// A row's dot and its state word (`done`, `running`, `waiting · y/n`,
/// `blocked · you`, `failed · exit 1`), with the note an allowed call
/// carries (`auto`, a rule's tag) when it has one.
pub(crate) fn row_state(
    r: &ToolRow,
    enforced: bool,
    tag: Option<&str>,
) -> (Dot, String, Option<String>) {
    match r.verdict.as_deref() {
        None if r.waiting => (Dot::Waiting, "waiting · y/n".to_string(), None),
        None => (Dot::Running, "running".to_string(), None),
        Some("blocked") => {
            let word = match plain_blocked(&r.outcome) {
                Some(w) => format!("blocked · {w}"),
                None => "blocked".to_string(),
            };
            (Dot::Blocked, word, None)
        }
        Some("error") => {
            let word = match outcome_exit(&r.outcome) {
                Some(c) => format!("failed · exit {c}"),
                None => "failed".to_string(),
            };
            (Dot::Failed, word, None)
        }
        Some("not run") => (Dot::Skipped, not_run_word(r), None),
        Some(v) if v.starts_with("would") => (Dot::Noted, verdict_word(v, enforced), None),
        Some(v) => {
            if let Some(c) = outcome_exit(&r.outcome).filter(|c| *c != 0) {
                return (Dot::Failed, format!("failed · exit {c}"), None);
            }
            let word = verdict_word(v, enforced);
            let note = tag.map(str::to_string).or_else(|| {
                word.split_once(" · ")
                    .map(|(_, n)| n.to_string())
                    .filter(|_| word != "allowed")
            });
            match note {
                Some(n) => (Dot::Noted, "done".to_string(), Some(n)),
                None if word == "recorded" => (Dot::Done, word, None),
                None => (Dot::Done, "done".to_string(), None),
            }
        }
    }
}

/// `a/…/z.rs`: the middle cut so a path keeps its start and its file name.
pub(crate) fn fit_mid(s: &str, width: usize) -> String {
    if s.width() <= width {
        return s.to_string();
    }
    if width < 3 {
        return fit(s, width);
    }
    let keep = width - 1;
    let head = keep / 3;
    let tail = keep - head;
    format!(
        "{}{}{}",
        fit(s, head + 1).trim_end_matches(['…', '~']),
        govrun_tui::glyph("…", "~"),
        tail_to_width(s, tail)
    )
}

/// The `+N −M` of an edit or write row, from its diff.
pub(crate) fn change_counts(r: &ToolRow) -> Option<(usize, usize)> {
    let c = r.change.as_ref()?;
    let add = c.diff.iter().filter(|l| l.starts_with('+')).count();
    let del = c.diff.iter().filter(|l| l.starts_with('-')).count();
    (add + del > 0).then_some((add, del))
}

/// The tool name a row shows: lower case, without a subagent's owner.
pub(crate) fn row_tool(r: &ToolRow) -> String {
    if let Some((server, name)) = mcp_parts(&r.tool) {
        return govrun_core::ext::mcp_label(&server, &name);
    }
    let t = govrun_tui::sanitize(base_tool(&r.tool)).to_lowercase();
    match t.as_str() {
        "fetch" => "web".to_string(),
        _ => t,
    }
}

/// The row an ask opens on: `goal met?` on no (yes takes a move or `y`),
/// every other ask on yes.
fn default_at(a: &AskView) -> usize {
    usize::from(a.ask_id == crate::goal::GOAL_ASK)
}

/// What a row names: the command (first line), the path, the pattern or
/// the host; not yet cut to fit.
pub(crate) fn row_target(r: &ToolRow) -> String {
    let (subject, _) = tool_subject(r);
    let subject = if base_tool(&r.tool) == "fetch" {
        fetch_host(&subject)
    } else {
        subject
    };
    subject.lines().next().unwrap_or("").trim().to_string()
}

/// The muted line under a row: a finished call's result, an errored
/// call's first line, a running call's latest output line.
pub(crate) fn result_text(s: &PaneState, r: &ToolRow) -> Option<String> {
    let text = match r.verdict.as_deref() {
        None if r.waiting => return None,
        None => s.live_out.get(&r.call_id).map(|(l, _)| l.clone())?,
        Some("error") => r
            .outcome
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .map(|l| govrun_agent::turn::plain_error(l.strip_prefix("error: ").unwrap_or(l)))?,
        Some("blocked") | Some("not run") => return None,
        Some(v) if v.starts_with("would") => return None,
        // The call's result; for an edit or write, what the diff could not
        // show (`binary file changed`) and a missing checkpoint.
        Some(_) => s.results.get(&r.call_id).cloned().or_else(|| {
            let c = r.change.as_ref()?;
            let parts: Vec<&str> = [c.note.as_str(), c.kept_note.as_str()]
                .into_iter()
                .filter(|t| !t.is_empty())
                .collect();
            (!parts.is_empty()).then(|| parts.join(" · "))
        })?,
    };
    let text = shown(&text);
    (!text.is_empty()).then_some(text)
}

/// One tool row of the rows transcript: `<dot> <tool>  <target>` and, at
/// the right edge, `<state> <time>`. The dot is the state (see [`Dot`]);
/// a call in flight counts whole seconds from its start with `cx.now`.
/// The time and the note give way first when the row is narrow, then the
/// target is cut (a path in its middle, a command at its end).
pub(crate) fn live_row_line(
    r: &ToolRow,
    tag: Option<&str>,
    enforced: bool,
    selected: bool,
    w: usize,
    p: Pal,
    cx: RowCx,
) -> Line<'static> {
    let (dot, word, note) = row_state(r, enforced, tag);
    let pulse_hi = dot == Dot::Running
        && !cx.reduced
        && cx
            .now
            .zip(r.started)
            .is_some_and(|(n, t)| (n.saturating_duration_since(t).as_millis() / PULSE_MS) % 2 == 1);
    let style = p.fg(dot_color(dot, pulse_hi));
    let lead = if selected {
        govrun_tui::glyph(GLYPH_SELECTED, ">")
    } else {
        dot_glyph(dot, p.0)
    };
    let base = base_tool(&r.tool);
    let target = row_target(r);
    let counts = change_counts(r)
        .filter(|_| matches!(base, "edit" | "write" | "patch"))
        .map(|(a, d)| format!("  +{a} {}{d}", govrun_tui::glyph("−", "-")));
    // The right side, widest first: state, time, note, calls.
    let time = match dot {
        Dot::Running => cx
            .now
            .zip(r.started)
            .map(|(n, t)| format!("{}s", n.saturating_duration_since(t).as_secs())),
        Dot::Done | Dot::Noted => r.took.filter(|t| *t >= ROW_TIME_FROM).map(secs_text),
        _ => None,
    };
    let calls = cx
        .calls
        .map(|n| format!("{n} call{}", if n == 1 { "" } else { "s" }));
    // The decision model's tag and an image the call put into the context.
    let marks: String = [
        r.scored.then(|| govrun_tui::theme::decision_tag(p.0)),
        r.image.then(|| govrun_tui::theme::image_tag(p.0)),
    ]
    .into_iter()
    .flatten()
    .map(|t| format!(" {t}"))
    .collect();
    let word = format!("{word}{marks}");
    // A built-in name is cut to a third of the row. An MCP call takes
    // what the target's least and the state word leave, its server
    // giving way before its tool.
    let name = match mcp_parts(&r.tool) {
        Some(_) => {
            let state = word.split(" · ").next().unwrap_or(&word).width();
            let want =
                target.width().min(TARGET_MIN_COLS) + counts.as_ref().map_or(0, |c| c.width());
            let room = w.saturating_sub(2 + 2 + want + 2 + state);
            fit_label(base_tool(&r.tool), room.max((w / 3).max(4)))
        }
        None => fit(&row_tool(r), (w / 3).max(4)),
    };
    let mut full = word.clone();
    if let Some(t) = &time {
        full.push(' ');
        full.push_str(t);
    }
    for extra in note.iter().chain(calls.iter()) {
        full.push_str(" · ");
        full.push_str(extra);
    }
    let left_w = 2 + name.width() + 2;
    let want = target.width().min(TARGET_MIN_COLS) + counts.as_ref().map_or(0, |c| c.width());
    let word_only = word.split(" · ").next().unwrap_or(&word).to_string();
    let right = [full, word.clone(), word_only]
        .into_iter()
        .find(|t| left_w + want + 2 + t.width() <= w)
        .unwrap_or_else(|| fit(&word, w.saturating_sub(left_w + want + 2).max(1)));
    let room = w
        .saturating_sub(left_w + right.width() + 2)
        .saturating_sub(counts.as_ref().map_or(0, |c| c.width()));
    let target = if matches!(base, "read" | "edit" | "write") {
        fit_mid(&target, room)
    } else {
        fit(&target, room)
    };
    let right_style = match dot {
        Dot::Running | Dot::Skipped | Dot::Done => p.fg(MUTED),
        _ => style,
    };
    let mut spans = vec![
        Span::styled(format!("{lead} "), style),
        Span::styled(name, p.fg(TEXT)),
        Span::raw("  "),
        Span::styled(target, p.fg(SECONDARY)),
    ];
    if let Some(c) = counts {
        spans.push(Span::styled(c, p.fg(MUTED)));
    }
    let used: usize = spans.iter().map(|x| x.content.width()).sum();
    let pad = w.saturating_sub(used + right.width()).max(2);
    spans.push(Span::raw(" ".repeat(pad)));
    spans.push(Span::styled(right, right_style));
    if selected {
        select_row(&mut spans, w, p);
    }
    Line::from(spans)
}

/// `s` in `width` columns, its start cut and marked `…` when it is too
/// long (a path keeps its file name).
pub(crate) fn fit_left(s: &str, width: usize) -> String {
    if s.width() <= width {
        return s.to_string();
    }
    if width == 0 {
        return String::new();
    }
    format!(
        "{}{}",
        govrun_tui::glyph("…", "<"),
        tail_to_width(s, width - 1)
    )
}

/// Turns a string with SGR colour escapes into styled spans.
pub fn ansi_spans(s: &str) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut style = Style::default();
    let mut buf = String::new();
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\x1b' {
            buf.push(c);
            continue;
        }
        if !buf.is_empty() {
            spans.push(Span::styled(std::mem::take(&mut buf), style));
        }
        let mut code = String::new();
        let mut last = ' ';
        for n in it.by_ref() {
            if n.is_ascii_alphabetic() {
                last = n;
                break;
            }
            code.push(n);
        }
        if last != 'm' {
            continue;
        }
        let params: Vec<u16> = code
            .trim_start_matches('[')
            .split(';')
            .map(|x| x.parse().unwrap_or(0))
            .collect();
        let mut i = 0;
        while i < params.len() {
            let byte = |k: usize| params.get(k).map(|v| *v as u8).unwrap_or(0);
            match params[i] {
                0 => style = Style::default(),
                1 => style = style.add_modifier(Modifier::BOLD),
                // Faint text reads as the muted colour: never `dim`.
                2 => style = style.fg(govrun_tui::theme::themed(MUTED)),
                39 => style.fg = None,
                49 => style.bg = None,
                n @ (38 | 48) => {
                    let rest: Vec<u8> = (i + 1..params.len().min(i + 6)).map(byte).collect();
                    let (color, used) =
                        govrun_tui::sgr_color(&rest).unwrap_or((govrun_tui::theme::DEFAULT, 0));
                    // The mascot's own colours on the dark theme; on the
                    // light one its greys would vanish, so it takes the
                    // text tone and no background.
                    let light = govrun_tui::theme::light();
                    match govrun_tui::theme::mascot_colour(color, n == 38, light) {
                        Some(c) if n == 38 => style = style.fg(c),
                        Some(c) => style = style.bg(c),
                        None => style.bg = None,
                    }
                    i += used;
                }
                _ => {}
            }
            i += 1;
        }
    }
    if !buf.is_empty() {
        spans.push(Span::styled(buf, style));
    }
    spans
}

/// A call's subject or reason as the pane shows it: one line, secrets
/// redacted, control and bidi characters replaced, and every other
/// character that renders without showing itself (zero-width marks, blank
/// letters, the Braille blank) written as `[U+XXXX]`, as the phone shows
/// it ([`govrun_core::visible::visible`]). Defensive: the agent redacts
/// too, but the pane never draws a raw value.
pub(crate) fn shown(s: &str) -> String {
    let redacted = govrun_core::secrets::redact(&one_line(s)).0;
    govrun_core::visible::visible(&govrun_tui::sanitize(&redacted))
}

/// The one way the drawer draws external text: [`shown`] (secrets redacted,
/// control and bidi characters replaced), then cut to `width` columns.
pub(crate) fn fit_shown(s: &str, width: usize) -> String {
    fit(&shown(s), width)
}

pub(crate) fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `s` cut to `width` columns with `…` when longer.
pub(crate) fn fit(s: &str, width: usize) -> String {
    if s.width() <= width {
        return s.to_string();
    }
    let mut out = String::new();
    let mut w = 0;
    for c in s.chars() {
        let cw = c.width().unwrap_or(0);
        if w + cw + 1 > width {
            break;
        }
        out.push(c);
        w += cw;
    }
    if width > 0 {
        out.push_str(govrun_tui::glyph("…", "~"));
    }
    out
}

/// The end of `s` that fits in `width` columns (the input box scrolls).
/// The input's last line with voice's dim partial after it, cut to
/// `room` columns from the end: (the typed part, the partial part).
pub(crate) fn with_partial(last: &str, partial: Option<&str>, room: usize) -> (String, String) {
    let tail = partial.filter(|p| !p.is_empty()).map(|p| {
        if last.is_empty() || last.ends_with(char::is_whitespace) {
            p.to_string()
        } else {
            format!(" {p}")
        }
    });
    let Some(tail) = tail else {
        return (tail_to_width(last, room), String::new());
    };
    let shown: Vec<char> = tail_to_width(&format!("{last}{tail}"), room)
        .chars()
        .collect();
    let k = tail.chars().count().min(shown.len());
    let cut = shown.len() - k;
    (shown[..cut].iter().collect(), shown[cut..].iter().collect())
}

pub(crate) fn tail_to_width(s: &str, width: usize) -> String {
    let mut out: Vec<char> = Vec::new();
    let mut w = 0;
    for c in s.chars().rev() {
        let cw = c.width().unwrap_or(0);
        if w + cw > width {
            break;
        }
        out.push(c);
        w += cw;
    }
    out.into_iter().rev().collect()
}

/// A word longer than `width` in pieces: each ends at the last `/` that
/// fits (a path wraps between its parts), else at the width.
fn split_long(word: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = word;
    while rest.width() > width {
        // The byte where the first `width` columns end.
        let mut end = 0;
        let mut w = 0;
        for (i, c) in rest.char_indices() {
            let cw = c.width().unwrap_or(0);
            if w + cw > width {
                break;
            }
            w += cw;
            end = i + c.len_utf8();
        }
        let end = end.max(rest.chars().next().map_or(1, char::len_utf8));
        let cut = match rest[..end].rfind('/') {
            Some(at) if at > 0 => at + 1,
            _ => end,
        };
        out.push(rest[..cut].to_string());
        rest = &rest[cut..];
    }
    out.push(rest.to_string());
    out
}

/// Wraps `text` at word boundaries to `width` columns; each source line
/// wraps on its own, and a word longer than the width is split (a path
/// at its `/`, never mid-name when a `/` fits).
/// One line of `/help`'s first screen, coloured by column
/// ([`crate::help_screen::line_parts`]). `line` is the raw
/// `first_screen` row, group column included (a row without a group
/// label starts with blanks that are part of the columns); `indent`
/// spaces go in front of the first span only.
pub(crate) fn help_line(line: &str, indent: usize, p: Pal) -> Line<'static> {
    use crate::help_screen::{Tone, line_parts};
    let spans: Vec<Span<'static>> = line_parts(line)
        .into_iter()
        .enumerate()
        .map(|(i, (t, tone))| {
            let t = if i == 0 {
                format!("{}{t}", " ".repeat(indent))
            } else {
                t
            };
            let style = match tone {
                Tone::Primary => p.fg(TEXT),
                Tone::Secondary => p.fg(SECONDARY),
                Tone::Muted => p.fg(MUTED),
                Tone::Accent => p.fg(ACCENT),
            };
            Span::styled(t, style)
        })
        .collect();
    Line::from(spans)
}

pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut out = Vec::new();
    for src in text.split('\n') {
        let mut line = String::new();
        let mut lw = 0;
        for word in src.split(' ') {
            let ww = word.width();
            if lw > 0 && lw + 1 + ww > width {
                out.push(std::mem::take(&mut line));
                lw = 0;
            }
            if ww > width {
                if lw > 0 {
                    out.push(std::mem::take(&mut line));
                }
                let mut parts = split_long(word, width);
                let last = parts.pop().unwrap_or_default();
                out.extend(parts);
                lw = last.width();
                line = last;
                continue;
            }
            if lw > 0 {
                line.push(' ');
                lw += 1;
            }
            line.push_str(word);
            lw += ww;
        }
        out.push(line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use govrun_agent::ToolCallView;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;

    /// The ask card and the receipt (both through `shown`) escape what the
    /// phone summary escapes: zero-width marks, the Hangul filler, the
    /// Braille blank read as `[U+XXXX]`; bidi controls stay replaced; a
    /// line separator is a line break, so one space.
    #[test]
    fn the_mcp_card_toggles_and_removes() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let ch = |c: char| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
        let card = || {
            crate::list::ListOverlay::new(
                crate::list::ListKind::Mcp,
                "MCP servers",
                vec![
                    crate::list::ListRow::item(
                        "docs",
                        "docs",
                        "docs.example · user · ready · 2 tools",
                    ),
                    crate::list::ListRow::item("notes", "notes", "stdio · user · disabled"),
                ],
            )
        };
        let mut p = PaneState::new(info(false, true));
        // `e` on a ready server turns it off.
        p.open_list(card());
        assert_eq!(
            p.on_key(ch('e')),
            PaneAction::Slash("/mcp disable docs".into())
        );
        assert!(p.list.is_none());
        // ↓ to the disabled one: `e` turns it on.
        p.open_list(card());
        p.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(
            p.on_key(ch('e')),
            PaneAction::Slash("/mcp enable notes".into())
        );
        // `t` tests.
        p.open_list(card());
        assert_eq!(
            p.on_key(ch('t')),
            PaneAction::Slash("/mcp test docs".into())
        );
        // `r` asks y/n: `n` keeps it, `r` then `y` removes.
        p.open_list(card());
        assert_eq!(p.on_key(ch('r')), PaneAction::None);
        assert_eq!(p.hint.as_deref(), Some("remove docs? y/n"));
        assert_eq!(p.on_key(ch('n')), PaneAction::None);
        assert_eq!(p.hint.as_deref(), Some("docs kept"));
        assert!(p.list.is_some());
        assert_eq!(
            p.on_key(ch('y')),
            PaneAction::None,
            "y without r does nothing"
        );
        p.on_key(ch('r'));
        assert_eq!(
            p.on_key(ch('y')),
            PaneAction::Slash("/mcp remove docs".into())
        );
        assert!(p.list.is_none());
    }

    #[test]
    fn shown_escapes_what_the_phone_escapes() {
        let s = super::shown("rm\u{3164}-rf a\u{200b}b \u{2800}x evil\u{202e}txt.sh");
        assert_eq!(s, "rm[U+3164]-rf a[U+200B]b [U+2800]x evil\u{FFFD}txt.sh");
        assert_eq!(super::shown("a\u{2028}b"), "a b");
    }

    #[test]
    fn the_cost_figure_carries_the_star_the_note_explains() {
        let mut p = PaneState::new(info(false, true));
        p.totals.priced = true;
        p.totals.cost_micro_usd = 40_000;
        let line = crate::cost_spend_line(&p);
        assert!(line.starts_with("spend $0.04* · "), "{line}");
        p.totals.priced = false;
        let line = crate::cost_spend_line(&p);
        assert!(line.starts_with("spend price unknown · "), "{line}");
        assert!(govrun_tui::brand::COST_ESTIMATE_NOTE.starts_with("* "));
    }

    #[test]
    fn a_free_model_reads_free_not_zero_dollars() {
        let mut p = PaneState::new(info(false, true));
        p.totals.priced = true;
        p.totals.free = true;
        p.totals.cost_micro_usd = 0;
        let line = crate::cost_spend_line(&p);
        assert!(line.starts_with("spend free · "), "{line}");
        // A paid model that has not run yet still reads as an estimate.
        p.totals.free = false;
        let line = crate::cost_spend_line(&p);
        assert!(line.starts_with("spend $0.00* · "), "{line}");
        // A catalog entry with every price zero is free; a priced one is not.
        let mut m = govrun_provider::Catalog::bundled()
            .get("claude-sonnet-5-5")
            .expect("listed")
            .clone();
        assert!(!crate::wiring::free(&m));
        m.input_per_mtok = 0.0;
        m.output_per_mtok = 0.0;
        m.cache_read_per_mtok = 0.0;
        m.cache_write_per_mtok = 0.0;
        assert!(crate::wiring::free(&m));
    }

    fn info(color: bool, standalone: bool) -> PaneInfo {
        PaneInfo {
            model: "claude-sonnet-5".into(),
            enforced: true,
            standalone,
            session: "a1b2c3d4-5555-6666-7777-888899990000".into(),
            color,
            mascot: true,
            animate: false,
            shift_enter: true,
            mascot_mode: govrun_mascot::ColorMode::None,
            version: "0.1.0".into(),
            connected: false,
            app_installed: false,
            app_configured: true,
            hosted: false,
            tile: false,
            window: 200_000,
            brief: false,
            launcher: false,
            colors16: false,
            caps: None,
        }
    }

    fn view(id: &str, tool: &str, summary: &str) -> ToolCallView {
        ToolCallView {
            result: None,
            call_id: id.into(),
            tool: tool.into(),
            summary: summary.into(),
            bytes_returned: 0,
            subject: String::new(),
            change: None,
            image: false,
            shown: None,
        }
    }

    fn line(pct: u32, used_k: u32) -> String {
        let filled = pct.div_ceil(10) as usize;
        format!(
            "Context {}{} {pct}% · {used_k}k of 200k · compacts at 60% · last compaction never · 3 spilled",
            "▓".repeat(filled),
            "░".repeat(10 - filled)
        )
    }

    /// The pane after one turn: a user turn, streamed text, a recorded
    /// row, a blocked row and a pending ask.
    fn sample() -> PaneState {
        let mut s = PaneState::new(info(true, false));
        // the rows layout (`/transcript rows`); the quiet tests set it off
        s.transcript_rows = true;
        s.begin_turn("run ls and reply in one line");
        s.apply(PaneEvent::Text("Listing the ".into()));
        s.apply(PaneEvent::Text("files now.".into()));
        s.apply(PaneEvent::ToolStarted(view("c1", "bash", "ls")));
        s.apply(PaneEvent::ToolFinished {
            call: view("c1", "bash", "ls"),
            summary: "3 lines".into(),
            verdict: "allow".into(),
        });
        s.apply(PaneEvent::ToolStarted(view("c2", "edit", "src/x.rs")));
        s.apply(PaneEvent::ToolFinished {
            call: view("c2", "edit", "src/x.rs"),
            summary: "blocked by policy rule 1".into(),
            verdict: "blocked".into(),
        });
        s.apply(PaneEvent::Status(StatusLine {
            turn: 1,
            model: "claude-sonnet-5".into(),
            tool_calls: 2,
            input_tokens: 220,
            output_tokens: 40,
            cost_micro_usd: 120_000,
            cache_read_tokens: 780,
            cache_write_tokens: 0,
            context_tokens: 0,
            context_estimated: false,
            repaired: 0,
            from_child: false,
            decision: None,
        }));
        s.apply(PaneEvent::Context(line(41, 82)));
        s.apply(PaneEvent::Ask(AskView {
            ask_id: "a1".into(),
            subject: String::new(),
            tool: "bash".into(),
            summary: "rm -rf build".into(),
            reason: None,
            decision: None,
        }));
        s.input = "next".into();
        s
    }

    fn draw(s: &PaneState, w: u16, h: u16) -> Buffer {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| render(f, f.area(), s)).unwrap();
        t.backend().buffer().clone()
    }

    fn rows(b: &Buffer) -> Vec<String> {
        (0..b.area.height)
            .map(|y| {
                let mut r = String::new();
                let mut x = 0;
                while x < b.area.width {
                    let sym = b[(x, y)].symbol();
                    r.push_str(sym);
                    x += sym.width().max(1) as u16;
                }
                r.trim_end().to_string()
            })
            .collect()
    }

    fn row_with<'a>(rows: &'a [String], needle: &str) -> (usize, &'a String) {
        rows.iter()
            .enumerate()
            .find(|(_, r)| r.contains(needle))
            .unwrap_or_else(|| panic!("no row with {needle:?} in {rows:#?}"))
    }

    #[test]
    fn draws_every_part_at_120x40_and_60x16() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        for (w, h) in [(120u16, 40u16), (60, 16)] {
            let s = sample();
            let b = draw(&s, w, h);
            let r = rows(&b);
            assert!(
                r[0].starts_with("◉ govrun  claude-sonnet-5  approvals on  turn 1")
                    && r[0].contains("waiting"),
                "{w}: {:?}",
                r[0]
            );
            row_with(&r, "› run ls and reply in one line");
            row_with(&r, "Listing the files now.");
            row_with(&r, "● bash  ls");
            let (_, l) = row_with(&r, "edit  src/x.rs");
            assert!(l.contains("blocked · policy"), "{l}");
            // No app connected: no `a`, one space before the keys.
            let (ask_y, ask) = if w >= FULL_COLS {
                row_with(&r, "? bash · rm -rf build · policy: ask")
            } else {
                // The reason, cut last, follows the call.
                let (y, l) = row_with(&r, "? y allow · n deny · bash · rm -rf");
                assert!(l.contains(" · policy: ask"), "{l}");
                (y, l)
            };
            if w >= 100 {
                assert!(ask.contains("policy: ask · y allow · n deny"), "{ask}");
                assert!(!ask.contains("in the app") && !ask.contains("  y"), "{ask}");
            }
            let (ctx_y, _) = row_with(&r, "Context ▓▓▓▓▓░░░░░ 41% · 82k of 200k");
            let (st_y, st) = row_with(&r, "spend $0.12 · ");
            // Enforced: the count reads by mode, as everywhere.
            assert!(st.contains("2 checked · 1 blocked"), "{st}");
            // Fitted to the tile: whole parts dropped, never cut.
            assert!(st.trim_end().width() <= w as usize, "{st}");
            assert!(!st.contains('…'), "{st}");
            if w >= 100 {
                assert!(st.ends_with("memory 0 facts · session a1b2c3d4"), "{st}");
            }
            assert!(ask_y < ctx_y && ctx_y + 1 == st_y, "{r:#?}");
            assert_eq!(st_y + 1, h as usize - 3, "input box under the status line");
            assert!(r[h as usize - 2].contains("› next"), "{r:#?}");
            assert!(r[h as usize - 3].starts_with('╭'));
        }
    }

    #[test]
    fn a_tile_sized_pane_draws_the_compact_layout() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let r = rows(&draw(&sample(), 50, 20));
        assert!(r[0].starts_with("◉ govrun  claude-sonnet-5"), "{:?}", r[0]);
        let (_, ctx) = row_with(&r, "Context ▓▓▓▓▓░░░░░ 41% · 82k of 200k");
        assert!(!ctx.contains("compacts"), "{ctx}");
        row_with(&r, "● bash  ls");
        row_with(&r, "spend $0.12");
        // The call stays whole; the reason joins it only when both fit.
        row_with(&r, "? y allow · n deny · bash · rm -rf build");
        assert!(!r.iter().any(|l| l.contains("widen the pane")));
    }

    #[test]
    fn the_context_line_takes_its_band_colour() {
        let mut s = sample();
        let b = draw(&s, 120, 40);
        let (y, _) = row_with(&rows(&b), "Context");
        assert_eq!(b[(0, y as u16)].fg, MUTED);
        s.apply(PaneEvent::Context(line(88, 176)));
        let b = draw(&s, 120, 40);
        let (y, _) = row_with(&rows(&b), "88% · 176k of 200k");
        assert_eq!(b[(0, y as u16)].fg, DANGER);
        s.apply(PaneEvent::Context(line(70, 140)));
        let b = draw(&s, 120, 40);
        let (y, _) = row_with(&rows(&b), "70%");
        assert_eq!(b[(0, y as u16)].fg, WARNING);
        assert_eq!(context_band(59), "muted");
    }

    #[test]
    fn below_the_minimum_it_asks_to_be_widened() {
        for (w, h) in [(39u16, 30u16), (100, 11)] {
            let r = rows(&draw(&sample(), w, h));
            assert!(r.iter().any(|l| l.contains("widen the pane")), "{w}x{h}");
            assert!(!r.iter().any(|l| l.contains("govrun")));
        }
    }

    #[test]
    fn a_tile_never_draws_the_full_screen() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = sample();
        s.info.standalone = false;
        let r = rows(&draw(&s, 120, 40));
        assert!(!r.iter().any(|l| l.contains("by SecureVector")));
        assert!(r[0].starts_with("◉ govrun"));
    }

    #[test]
    fn a_tiles_command_list_sits_under_the_input_box() {
        govrun_tui::glyphs::force(Some(false));
        for (w, h) in [(80, 24), (120, 40)] {
            let mut s = sample();
            s.info.standalone = false;
            s.input.clear();
            s.on_key(key(KeyCode::Char('/')));
            let r = rows(&draw(&s, w, h));
            let bottom = r.iter().rposition(|l| l.contains('╰')).unwrap();
            let first = r.iter().position(|l| l.contains("/model")).unwrap();
            assert_eq!(first, bottom + 1, "{w}x{h}: list starts under the box");
            assert!(r[first..].iter().filter(|l| !l.is_empty()).count() >= 3);
        }
    }

    #[test]
    fn a_running_sensor_shows_on_the_status_line_then_as_a_row() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        use govrun_agent::observer::SensorView;
        let mut s = PaneState::new(info(false, false));
        let t0 = Instant::now();
        s.now_override = Some(t0);
        s.begin_turn("add a script");
        s.apply_at(
            PaneEvent::SensorStarted {
                command: "cargo clippy -p govrun-view".into(),
            },
            t0,
        );
        s.now_override = Some(t0 + Duration::from_millis(2_300));
        assert!(s.in_flight());
        // The status row carries the strip; the wait line the detail.
        let status = crate::full::status_line_text(&s, 120);
        assert!(!status.contains("checking"), "{status}");
        let r = rows(&draw(&s, 100, 30));
        let (_, l) = row_with(&r, "checking · cargo clippy -p govrun-view");
        assert!(l.trim_end().ends_with("2.3 s"), "{l:?}");

        s.apply(PaneEvent::SensorFinished(SensorView {
            command: "cargo clippy -p govrun-view".into(),
            ok: true,
            elapsed_ms: 4_200,
            first_line: String::new(),
            skipped: false,
        }));
        assert!(s.sensor.is_none());
        s.apply(PaneEvent::SensorFinished(SensorView {
            command: "cargo test -p govrun-view".into(),
            ok: false,
            elapsed_ms: 900,
            first_line: "E0308 · src/a.rs:3 · mismatched types".into(),
            skipped: false,
        }));
        s.apply(PaneEvent::SensorFinished(SensorView {
            command: "cargo test -p govrun-view".into(),
            ok: false,
            elapsed_ms: 0,
            first_line: "skipped · sensor budget 60 s".into(),
            skipped: true,
        }));
        let status = crate::full::status_line_text(&s, 120);
        assert!(!status.contains("checking"), "{status}");
        let r = rows(&draw(&s, 100, 30));
        row_with(&r, "✓ cargo clippy -p govrun-view · 4.2 s");
        row_with(
            &r,
            "✗ cargo test -p govrun-view · E0308 · src/a.rs:3 · mismatched types",
        );
        row_with(&r, "skipped · sensor budget 60 s");
        assert!(!r.iter().any(|l| l.contains("sensor · ✓")));
    }

    #[test]
    fn observer_events_drive_the_rows() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(false, false));
        // the rows layout (`/transcript rows`); the quiet tests set it off
        s.transcript_rows = true;
        s.info.enforced = false;
        s.begin_turn("hi");
        s.apply(PaneEvent::Text("a".into()));
        s.apply(PaneEvent::Text("b".into()));
        assert_eq!(s.items.last(), Some(&Item::Assistant("ab".into())));
        s.apply(PaneEvent::ToolStarted(view("c1", "read", "src/lib.rs")));
        let r = rows(&draw(&s, 80, 20));
        row_with(&r, "read  src/lib.rs");
        assert_eq!(s.state_word, "running read");
        s.apply(PaneEvent::ToolFinished {
            call: view("c1", "read", "src/lib.rs"),
            summary: "40 lines".into(),
            verdict: "allow".into(),
        });
        let tools = s
            .items
            .iter()
            .filter(|i| matches!(i, Item::Tool(_)))
            .count();
        assert_eq!(tools, 1, "the row is replaced, not added");
        let r = rows(&draw(&s, 80, 20));
        let (_, l) = row_with(&r, "● read  src/lib.rs");
        assert!(l.contains("recorded"), "{l}");
        s.apply(PaneEvent::Ask(AskView {
            ask_id: "x".into(),
            subject: String::new(),
            tool: "bash".into(),
            summary: "rm a".into(),
            reason: Some("policy rule 2: delete".into()),
            decision: None,
        }));
        row_with(
            &rows(&draw(&s, 100, 20)),
            "? bash · rm a · policy rule 2: delete",
        );
        s.apply(PaneEvent::Context(line(12, 24)));
        row_with(&rows(&draw(&s, 80, 20)), "Context ##--------");
        s.apply(PaneEvent::TurnDone {
            stop: "end_turn".into(),
            totals: Totals {
                cost_micro_usd: 5,
                turns: 1,
                facts: 2,
                model: "claude-sonnet-5".into(),
                ..Totals::default()
            },
        });
        assert!(!s.running && s.ask.is_none());
        assert_eq!(s.state_word, "ready");
        assert!(status_text(&s).contains("memory 2 facts"));
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn sug_pane() -> PaneState {
        let mut s = PaneState::new(info(true, false));
        s.input.clear();
        s
    }

    fn type_text(s: &mut PaneState, text: &str) {
        for c in text.chars() {
            s.on_key(key(KeyCode::Char(c)));
        }
    }

    fn sug_items(s: &PaneState) -> Vec<&'static str> {
        s.cmd_list()
            .map(|(v, _, _)| v.rows.iter().map(|r| r.name).collect())
            .unwrap_or_default()
    }

    fn sug_at(s: &PaneState) -> usize {
        s.cmd_list().and_then(|(_, at, _)| at).unwrap_or(usize::MAX)
    }

    #[test]
    fn typing_a_slash_opens_the_command_list_and_filters_on_every_key() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = sug_pane();
        type_text(&mut s, "/");
        // Bare `/`: every command, in the `/help all` order.
        let all = sug_items(&s);
        assert_eq!(all.len(), slash::COMMANDS.len());
        assert_eq!(all[0], slash::PALETTE_GROUPS[0].1[0]);
        assert!(s.list.is_none(), "no overlay: the one list");
        let r = rows(&draw(&s, 120, 40));
        assert!(
            r.iter()
                .any(|x| x.trim() == format!("{} more", all.len() - 8)),
            "{r:#?}"
        );
        type_text(&mut s, "mo");
        let (v, at, _) = s.cmd_list().expect("list");
        assert_eq!((at, v.kind), (Some(0), crate::cmdlist::Kind::Commands));
        assert_eq!(v.rows[0].name, "/model");
        // Updates on every key.
        type_text(&mut s, "de");
        assert_eq!(sug_items(&s)[0], "/mode");
        let wide = rows(&draw(&s, 120, 40));
        let line = wide
            .iter()
            .find(|r| r.contains("/mode ") && r.contains('['))
            .expect("row");
        assert!(line.contains("[observe|enforce]"), "{line:?}");
        assert!(line.contains("observe or enforce"), "{line:?}");
    }

    #[test]
    fn arrows_and_ctrl_n_p_move_the_selection_and_the_window_scrolls() {
        let mut s = sug_pane();
        type_text(&mut s, "/");
        let n = sug_items(&s).len();
        assert!(n >= 40);
        for i in 1..=20 {
            s.on_key(key(KeyCode::Down));
            assert_eq!(sug_at(&s), i);
            let (_, at, top) = s.cmd_list().unwrap();
            let at = at.unwrap();
            assert!(at >= top && at < top + crate::cmdlist::VISIBLE);
        }
        s.on_key(ctrl('p'));
        assert_eq!(sug_at(&s), 19);
        s.on_key(ctrl('n'));
        s.on_key(ctrl('n'));
        assert_eq!(sug_at(&s), 21);
        // Round at the top.
        let mut t = sug_pane();
        type_text(&mut t, "/");
        t.on_key(key(KeyCode::Up));
        assert_eq!(sug_at(&t), n - 1);
        // Enter runs the selected one.
        let pick = sug_items(&s)[21];
        let want = if slash::needs_arg(pick) {
            PaneAction::None
        } else {
            PaneAction::Slash(pick.into())
        };
        assert_eq!(s.on_key(key(KeyCode::Enter)), want);
    }

    #[test]
    fn tab_fills_the_selected_command_and_the_list_goes_on_to_its_words() {
        let mut s = sug_pane();
        type_text(&mut s, "/mod");
        s.on_key(key(KeyCode::Tab));
        assert_eq!(s.input, "/model ");
        assert_eq!(sug_items(&s), vec!["cost", "confirm"]);
        s.on_key(key(KeyCode::Tab));
        assert_eq!(s.input, "/model cost ");
        assert_eq!(sug_items(&s), vec!["list", "show", "update", "reset"]);
        // `show` takes an id: Enter fills it and waits.
        s.on_key(key(KeyCode::Down));
        s.on_key(key(KeyCode::Down));
        assert_eq!(s.on_key(key(KeyCode::Enter)), PaneAction::None);
        assert_eq!(s.input, "/model cost show ");
        // A word that takes nothing runs.
        let mut m = sug_pane();
        type_text(&mut m, "/mode ");
        let v = m.cmd_list().unwrap().0;
        assert_eq!(v.kind, crate::cmdlist::Kind::Words);
        assert!(
            v.rows.iter().all(|r| !r.desc.is_empty()),
            "words have meanings"
        );
        // Nothing selected yet: ↓ picks the first, again the next.
        assert_eq!(sug_at(&m), usize::MAX);
        m.on_key(key(KeyCode::Down));
        m.on_key(key(KeyCode::Down));
        assert_eq!(
            m.on_key(key(KeyCode::Enter)),
            PaneAction::Slash("/mode enforce".into())
        );
        // Enter right after the space runs the command alone.
        let mut bare = sug_pane();
        type_text(&mut bare, "/mode ");
        assert_eq!(
            bare.on_key(key(KeyCode::Enter)),
            PaneAction::Slash("/mode".into())
        );
        // Tab on a word that takes nothing: no space, the list stays on it.
        let mut w = sug_pane();
        type_text(&mut w, "/transcript ");
        w.on_key(key(KeyCode::Tab));
        assert_eq!(w.input, "/transcript quiet");
        assert_eq!(
            w.on_key(key(KeyCode::Enter)),
            PaneAction::Slash("/transcript quiet".into())
        );
    }

    #[test]
    fn the_free_text_row_never_puts_its_placeholder_in_the_input() {
        let mut s = sug_pane();
        type_text(&mut s, "/goal ");
        assert_eq!(sug_items(&s), vec!["<what to achieve>", "off"]);
        // Tab on the form row: nothing inserted, the cursor after the space.
        s.on_key(key(KeyCode::Tab));
        assert_eq!(s.input, "/goal ");
        // Picked with ↓ and Enter: the same, nothing runs.
        s.on_key(key(KeyCode::Down));
        assert_eq!(s.on_key(key(KeyCode::Enter)), PaneAction::None);
        assert_eq!(s.input, "/goal ");
        assert!(!s.input.contains('<'));
        // `off` is still the next row and runs.
        s.on_key(key(KeyCode::Down));
        s.on_key(key(KeyCode::Down));
        assert_eq!(
            s.on_key(key(KeyCode::Enter)),
            PaneAction::Slash("/goal off".into())
        );
        // Typed text then Enter sends the command as typed.
        let mut t = sug_pane();
        type_text(&mut t, "/budget ");
        t.on_key(key(KeyCode::Tab));
        type_text(&mut t, "5");
        assert_eq!(
            t.on_key(key(KeyCode::Enter)),
            PaneAction::Slash("/budget 5".into())
        );
    }

    #[test]
    fn the_most_recently_used_command_ranks_first() {
        let mut s = sug_pane();
        type_text(&mut s, "/mo");
        assert_eq!(sug_items(&s)[0], "/model");
        s.input = "/mode observe".into();
        s.on_key(key(KeyCode::Enter));
        s.input.clear();
        type_text(&mut s, "/mo");
        assert_eq!(sug_items(&s)[..2], ["/mode", "/model"]);
        // Plain function: used commands first, newest last wins.
        let mru = vec!["/mode".to_string(), "/model".to_string()];
        assert_eq!(slash::ranked("/mo", &mru)[..2], ["/model", "/mode"]);
        // Kept per repo, one per line, newest last.
        let d = tempfile::tempdir().unwrap();
        let mut r = sug_pane();
        r.files_root = Some(d.path().to_path_buf());
        r.input = "/cost".into();
        r.on_key(key(KeyCode::Enter));
        r.input = "/mode enforce".into();
        r.on_key(key(KeyCode::Enter));
        r.input = "/cost".into();
        r.on_key(key(KeyCode::Enter));
        let disk = std::fs::read_to_string(d.path().join(".govrun/commands-mru")).unwrap();
        assert_eq!(disk, "/mode\n/cost\n");
        let mut again = sug_pane();
        again.files_root = Some(d.path().to_path_buf());
        type_text(&mut again, "/co");
        assert_eq!(sug_items(&again)[0], "/cost");
        // Bare `/` keeps the group order.
        let mut bare = sug_pane();
        bare.files_root = Some(d.path().to_path_buf());
        type_text(&mut bare, "/");
        assert_eq!(sug_items(&bare)[0], slash::PALETTE_GROUPS[0].1[0]);
    }

    #[test]
    fn enter_runs_a_command_that_takes_nothing_and_fills_one_that_needs_more() {
        let mut s = sug_pane();
        type_text(&mut s, "/mo");
        assert_eq!(
            s.on_key(key(KeyCode::Enter)),
            PaneAction::Slash("/model".into())
        );
        // A full command is sent as typed, even when it prefixes others.
        type_text(&mut s, "/mode");
        assert_eq!(
            s.on_key(key(KeyCode::Enter)),
            PaneAction::Slash("/mode".into())
        );
        // ↓ moves the selection first.
        type_text(&mut s, "/mo");
        let second = sug_items(&s)[1];
        s.on_key(key(KeyCode::Down));
        assert_eq!(sug_at(&s), 1);
        assert_eq!(
            s.on_key(key(KeyCode::Enter)),
            PaneAction::Slash(second.into())
        );
        // `/add-dir` needs a path: Enter fills it, the list shows what it takes.
        type_text(&mut s, "/add-d");
        assert_eq!(s.on_key(key(KeyCode::Enter)), PaneAction::None);
        assert_eq!(s.input, "/add-dir ");
        let (v, _, _) = s.cmd_list().unwrap();
        assert_eq!(v.kind, crate::cmdlist::Kind::Info);
        assert_eq!(v.rows[0].hint, "<path>");
        // Typed arguments the list does not know are sent as typed.
        s.input = "/model gpt-x".into();
        assert_eq!(
            s.on_key(key(KeyCode::Enter)),
            PaneAction::Slash("/model gpt-x".into())
        );
    }

    #[test]
    fn a_command_typed_out_with_its_words_runs_as_typed() {
        for line in [
            "/decide delegate",
            "/mode enforce",
            "/model confirm",
            "/model cost",
        ] {
            let mut s = sug_pane();
            type_text(&mut s, line);
            assert_eq!(
                s.on_key(key(KeyCode::Enter)),
                PaneAction::Slash(line.into()),
                "{line}"
            );
        }
        // A word typed out that still needs its argument fills.
        let mut s = sug_pane();
        type_text(&mut s, "/mcp test");
        assert_eq!(s.on_key(key(KeyCode::Enter)), PaneAction::None);
        assert_eq!(s.input, "/mcp test ");
    }

    #[test]
    fn esc_closes_the_list_and_keeps_the_text() {
        let mut e = sug_pane();
        type_text(&mut e, "/mo");
        e.on_key(key(KeyCode::Esc));
        assert_eq!(e.input, "/mo");
        assert!(e.cmd_list().is_none());
        // Typing on opens it again.
        type_text(&mut e, "d");
        assert!(e.cmd_list().is_some());
        // Esc with no list clears the input as before.
        e.on_key(key(KeyCode::Esc));
        e.on_key(key(KeyCode::Esc));
        assert!(e.input.is_empty());
    }

    #[test]
    fn the_list_hides_when_the_input_leaves_the_slash_prefix() {
        let mut s = sug_pane();
        type_text(&mut s, "/mo");
        assert!(s.cmd_list().is_some());
        type_text(&mut s, "xqz");
        assert!(s.cmd_list().is_none(), "matches nothing");
        s.input = "hello /mo".into();
        assert!(s.cmd_list().is_none());
        s.input = "/cost now".into();
        assert!(
            s.cmd_list().is_none(),
            "a space after a command without words"
        );
        s.input.clear();
        assert!(s.cmd_list().is_none());
    }

    #[test]
    fn the_list_fits_a_narrow_width() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = sug_pane();
        type_text(&mut s, "/mo");
        for w in [120usize, 60, 30, 12, 7, 3] {
            let (l, _) = cmd_lines(&s, w, 20, Pal(false)).unwrap();
            for x in &l {
                let t: String = x.spans.iter().map(|x| x.content.to_string()).collect();
                assert!(t.width() <= w, "{w}: {t:?}");
            }
        }
        // Under 60 columns the help column goes.
        let r = rows(&draw(&s, 58, 24));
        let line = r.iter().find(|x| x.contains("/model")).expect("row");
        assert!(!line.contains("pick a model"), "{line:?}");
        let r = rows(&draw(&s, 80, 24));
        let line = r.iter().find(|x| x.contains("/model")).expect("row");
        assert!(line.contains("pick a model"), "{line:?}");
        // Short of rows: the selected row stays.
        let (l, owner) = cmd_lines(&s, 80, 2, Pal(false)).unwrap();
        assert_eq!(l.len(), 2);
        assert!(owner.contains(&Some(0)));
    }

    #[test]
    fn a_click_on_a_command_row_is_enter_on_it() {
        let mut s = PaneState::new(info(true, true));
        type_text(&mut s, "/mo");
        draw(&s, 120, 40);
        let h = s.hits.borrow().clone();
        let r = h.cmdlist.expect("drawn");
        let y = h.cmdlist_rows.iter().position(|o| *o == Some(1)).unwrap();
        let want = sug_items(&s)[1];
        let a = s.on_mouse(mouse_at(left(), r.x + 3, r.y + y as u16));
        assert_eq!(a, PaneAction::Slash(want.into()));
    }

    #[test]
    fn keys_send_recall_cancel_answer_and_expand() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(true, false));
        // the rows layout (`/transcript rows`); the quiet tests set it off
        s.transcript_rows = true;
        for c in "hello".chars() {
            s.on_key(key(KeyCode::Char(c)));
        }
        s.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
        s.on_key(key(KeyCode::Char('x')));
        assert_eq!(
            s.on_key(key(KeyCode::Enter)),
            PaneAction::Submit("hello\nx".into())
        );
        assert!(s.input.is_empty());
        s.on_key(key(KeyCode::Up));
        assert_eq!(s.input, "hello\nx");
        s.on_key(key(KeyCode::Esc));
        assert!(s.input.is_empty());
        s.input = "/com".into();
        s.on_key(key(KeyCode::Tab));
        assert_eq!(s.input, "/compact ");
        assert_eq!(
            s.on_key(key(KeyCode::Enter)),
            PaneAction::Slash("/compact".into())
        );

        // Ctrl-C cancels a running turn; a second within 2 s exits.
        s.begin_turn("go");
        let t0 = Instant::now();
        assert_eq!(s.on_key_at(ctrl('c'), t0), PaneAction::Cancel);
        assert_eq!(
            s.on_key_at(ctrl('c'), t0 + Duration::from_millis(500)),
            PaneAction::Exit { interrupted: true }
        );
        // The turn ended between the two: the pair still cut it.
        let mut cut = PaneState::new(info(true, false));
        cut.begin_turn("go");
        assert_eq!(cut.on_key_at(ctrl('c'), t0), PaneAction::Cancel);
        cut.running = false;
        assert_eq!(
            cut.on_key_at(ctrl('c'), t0 + Duration::from_millis(500)),
            PaneAction::Exit { interrupted: true }
        );
        // Idle: the pair quits as completed, like `/quit`.
        let mut idle = PaneState::new(info(true, false));
        idle.on_key_at(ctrl('c'), t0);
        assert_eq!(
            idle.on_key_at(ctrl('c'), t0 + Duration::from_millis(500)),
            PaneAction::Exit { interrupted: false }
        );
        let mut s2 = PaneState::new(info(true, false));
        s2.transcript_rows = true;
        s2.on_key_at(ctrl('c'), t0);
        assert_eq!(
            s2.on_key_at(ctrl('c'), t0 + Duration::from_secs(3)),
            PaneAction::None
        );
        assert_eq!(
            s2.on_key(ctrl('g')),
            PaneAction::None,
            "Ctrl-G is not the pane's"
        );

        // A pending ask takes y / n.
        s2.apply(PaneEvent::Ask(AskView {
            ask_id: "k".into(),
            subject: String::new(),
            tool: "bash".into(),
            summary: "rm".into(),
            reason: None,
            decision: None,
        }));
        assert_eq!(
            s2.on_key(key(KeyCode::Char('y'))),
            PaneAction::Answer {
                ask_id: "k".into(),
                allow: true
            }
        );
        assert_eq!(
            s2.on_key(key(KeyCode::Char('n'))),
            PaneAction::Answer {
                ask_id: "k".into(),
                allow: false
            }
        );

        // Tab selects a tool row; Enter on it expands it.
        s2.apply(PaneEvent::ToolStarted(view("c", "bash", "seq 60")));
        s2.apply(PaneEvent::ToolFinished {
            call: view("c", "bash", "seq 60"),
            summary: (1..=60)
                .map(|n| n.to_string())
                .collect::<Vec<_>>()
                .join("\n"),
            verdict: "allow".into(),
        });
        s2.on_key(key(KeyCode::Tab));
        s2.on_key(key(KeyCode::Enter));
        let r = rows(&draw(&s2, 100, 80));
        // The facts line first (the bytes returned), then the outcome,
        // two columns in from the row.
        let (fy, _) = row_with(&r, "  0 bytes");
        assert!(r[fy].starts_with("  0 bytes"), "{:?}", r[fy]);
        assert_eq!(r[fy + 1].trim(), "1");
        row_with(&r, "  39");
        row_with(&r, "… 21 more lines · read .govrun/spill/ for the rest");
        assert!(!r.iter().any(|l| l.trim() == "40"));
    }

    #[test]
    fn the_wrapped_transcript_is_cached_per_width_and_content() {
        let mut s = sample();
        let _ = draw(&s, 120, 40);
        assert!(s.transcript_cached(120));
        assert!(!s.transcript_cached(80), "a new width wraps again");
        let _ = draw(&s, 80, 30);
        assert!(s.transcript_cached(80));
        s.apply(PaneEvent::Text(" more".into()));
        assert!(!s.transcript_cached(80), "new content wraps again");
        let r = rows(&draw(&s, 80, 30));
        row_with(&r, "more");
    }

    #[test]
    fn an_unknown_price_says_so_rather_than_zero() {
        let mut s = sample();
        s.totals.priced = false;
        assert!(status_text(&s).starts_with("spend price unknown · "));
    }

    #[test]
    fn wraps_at_word_boundaries() {
        assert_eq!(wrap("one two three", 7), vec!["one two", "three"]);
        assert_eq!(wrap("abcdefghij", 4), vec!["abcd", "efgh", "ij"]);
        assert_eq!(wrap("a\nb", 10), vec!["a", "b"]);
        assert_eq!(context_pct_of(&line(41, 82)), Some(41));
        assert_eq!(verdict_word("allow", false), "recorded");
        let spans = ansi_spans("\x1b[1;38;2;94;173;184mby\x1b[0m x");
        assert_eq!(spans[0].style.fg, Some(Color::Rgb(94, 173, 184)));
        assert_eq!(spans[1].content, " x");
    }

    #[test]
    fn held_keys_do_not_repeat_ctrl_c_or_enter() {
        let rep = |code: KeyCode, m: KeyModifiers| KeyEvent {
            kind: KeyEventKind::Repeat,
            ..KeyEvent::new(code, m)
        };
        let mut s = PaneState::new(info(true, true));
        let t0 = Instant::now();
        assert_eq!(s.on_key_at(ctrl('c'), t0), PaneAction::None);
        // A held Ctrl-C (Windows reports repeats) never makes the second press.
        assert_eq!(
            s.on_key_at(
                rep(KeyCode::Char('c'), KeyModifiers::CONTROL),
                t0 + Duration::from_millis(30)
            ),
            PaneAction::None
        );
        s.input = "go".into();
        assert_eq!(
            s.on_key(rep(KeyCode::Enter, KeyModifiers::NONE)),
            PaneAction::None
        );
        assert_eq!(s.input, "go");
        let none = |_: &str| None::<String>;
        let env = crate::setup::Env {
            var: &none,
            ollama: false,
        };
        let mut card = crate::setup::SetupCard::new(&crate::setup::Choice::default(), &env);
        assert_eq!(
            card.on_key(rep(KeyCode::Enter, KeyModifiers::NONE), &env),
            crate::setup::SetupAction::None
        );
    }

    #[test]
    fn an_uncatalogued_model_is_unpriced_from_the_first_frame() {
        let mut i = info(true, true);
        i.model = "my-local-model".into();
        let s = PaneState::new(i);
        assert!(!s.totals.priced);
        assert!(crate::full::status_line_text(&s, 116).contains("price unknown"));
        assert!(PaneState::new(info(true, true)).totals.priced);
    }

    #[test]
    fn every_arrow_moves_the_model_picker_and_wraps() {
        let mut s = PaneState::new(info(true, true));
        s.open_picker();
        let at = |s: &PaneState| {
            s.picker.as_ref().unwrap().rows[s.picker.as_ref().unwrap().at]
                .id
                .clone()
        };
        let start = at(&s);
        assert_eq!(start, "claude-sonnet-5");
        // Runnable models first, so Down from the current one moves.
        s.on_key(key(KeyCode::Down));
        let next = at(&s);
        assert_ne!(next, start, "Down moves");
        s.on_key(key(KeyCode::Up));
        assert_eq!(at(&s), start, "Up moves back");
        for code in [KeyCode::Right, KeyCode::Char('j'), KeyCode::Tab] {
            s.on_key(key(code));
            assert_eq!(at(&s), next, "{code:?}");
            s.on_key(key(KeyCode::Left));
            assert_eq!(at(&s), start);
        }
        s.on_key(key(KeyCode::Char('k')));
        assert_ne!(at(&s), start);
        // Only runnable rows are ever selected, and a held key moves once.
        let p = s.picker.as_ref().unwrap();
        assert!(p.rows[p.at].runnable);
        let before = at(&s);
        s.on_key(KeyEvent {
            kind: KeyEventKind::Repeat,
            ..key(KeyCode::Down)
        });
        s.on_key(KeyEvent {
            kind: KeyEventKind::Release,
            ..key(KeyCode::Down)
        });
        assert_eq!(at(&s), before);
    }

    #[test]
    fn the_drawer_moves_its_step_selection_with_the_arrows() {
        let mut s = sample();
        s.info.standalone = true;
        s.input.clear();
        s.ask = None;
        s.on_key(key(KeyCode::Char('g')));
        assert!(s.drawer);
        s.on_key(key(KeyCode::Tab));
        // Headers first (the cursor on TOOL CALLS from the start); the
        // steps are stops once TIMELINE is open.
        assert_eq!(s.gov_at, Some(Stop::Header(Sec::Tools)));
        s.on_key(key(KeyCode::Down));
        s.on_key(key(KeyCode::Enter));
        assert!(s.sec_open(Sec::Timeline));
        s.on_key(key(KeyCode::Down));
        assert_eq!(s.tl_sel, Some(0));
        s.on_key(key(KeyCode::Char('k')));
        assert_eq!(s.tl_sel, None);
        assert_eq!(s.gov_at, Some(Stop::Header(Sec::Timeline)));
        s.on_key(key(KeyCode::Down));
        assert_eq!(s.tl_sel, Some(0));
        s.on_key(key(KeyCode::Enter));
        assert_eq!(s.tl_open.len(), 1);
        s.on_key(key(KeyCode::End));
        assert_eq!(s.gov_at, Some(Stop::Header(Sec::Inbox)));
    }

    fn ask_of(id: &str, tool: &str) -> AskView {
        AskView {
            ask_id: id.into(),
            subject: String::new(),
            tool: tool.into(),
            summary: "x".into(),
            reason: None,
            decision: None,
        }
    }

    fn question(id: &str, opts: &[&str]) -> AskView {
        govrun_agent::question::question_view(
            id,
            &govrun_tools::tools::ask_user::Question {
                question: "which module?".into(),
                options: opts.iter().map(|o| o.to_string()).collect(),
                default: None,
            },
        )
    }

    #[test]
    fn the_question_row_names_the_options_and_enter_skips() {
        let mut s = PaneState::new(info(true, false));
        s.apply(PaneEvent::Ask(question("q-c1", &["auth", "billing"])));
        let line = ask_line(&s, s.ask.as_ref().unwrap(), 120, Pal(false));
        let text: String = line.spans.iter().map(|x| x.content.as_ref()).collect();
        assert_eq!(text, "? which module? · 1 auth · 2 billing · Enter skips");
        let narrow = ask_line(&s, s.ask.as_ref().unwrap(), 50, Pal(false));
        let text: String = narrow.spans.iter().map(|x| x.content.as_ref()).collect();
        assert!(
            text.contains("Enter skips") && text.contains("1 auth"),
            "{text}"
        );
        // A policy ask's keys are not on it.
        assert!(!text.contains("allow"), "{text}");
    }

    #[test]
    fn question_keys_pick_type_and_skip() {
        use govrun_tools::tools::ask_user::Reply;
        let reply = |a: PaneAction| match a {
            PaneAction::Reply { reply, .. } => reply,
            other => panic!("{other:?}"),
        };
        let mut s = PaneState::new(info(true, false));
        s.apply(PaneEvent::Ask(question(
            "q-c1",
            &["auth", "billing", "search"],
        )));
        assert_eq!(reply(s.on_key(key(KeyCode::Char('3')))), Reply::Pick(2));
        // A number past the options is text, not a pick.
        let mut s = PaneState::new(info(true, false));
        s.apply(PaneEvent::Ask(question("q-c1", &["auth", "billing"])));
        assert_eq!(s.on_key(key(KeyCode::Char('4'))), PaneAction::None);
        assert_eq!(s.input, "4");
        assert_eq!(
            reply(s.on_key(key(KeyCode::Enter))),
            Reply::Text("4".into())
        );
        // `y`, `n`, `s`, `p` and `a` are letters on a question.
        let mut s = PaneState::new(info(true, false));
        s.apply(PaneEvent::Ask(question("q-c1", &[])));
        for c in "yes".chars() {
            assert_eq!(s.on_key(key(KeyCode::Char(c))), PaneAction::None);
        }
        assert_eq!(
            reply(s.on_key(key(KeyCode::Enter))),
            Reply::Text("yes".into())
        );
        // Enter alone and Esc skip.
        let mut s = PaneState::new(info(true, false));
        s.apply(PaneEvent::Ask(question("q-c1", &["auth", "billing"])));
        assert_eq!(reply(s.on_key(key(KeyCode::Enter))), Reply::Skipped);
        assert_eq!(reply(s.on_key(key(KeyCode::Esc))), Reply::Skipped);
    }

    fn fresh() -> PaneState {
        let mut s = PaneState::new(info(true, false));
        // the rows layout (`/transcript rows`); the quiet tests set it off
        s.transcript_rows = true;
        s.begin_turn("go");
        s
    }

    #[test]
    fn asks_queue_by_member_and_clear_only_with_their_call() {
        let mut s = fresh();
        s.apply(PaneEvent::ToolStarted(view(
            "explore-1:c1",
            "explore-1 · bash",
            "ls",
        )));
        s.apply(PaneEvent::Ask(ask_of("m1", "explore-1 · bash")));
        s.apply(PaneEvent::Ask(ask_of("plan-gate-1", "plan")));
        s.apply(PaneEvent::ToolStarted(view("r1", "bash", "rm x")));
        s.apply(PaneEvent::Ask(ask_of("r1-ask", "bash")));
        // The root's ask does not overwrite the member's; both wait.
        assert_eq!(s.ask.as_ref().unwrap().ask_id, "m1");
        assert_eq!(s.asks_open(), 3);
        // The root's call finishing clears only the root's ask.
        s.apply(PaneEvent::ToolFinished {
            call: view("r1", "bash", "rm x"),
            summary: "done".into(),
            verdict: "allow".into(),
        });
        assert_eq!(s.asks_open(), 2);
        assert_eq!(s.ask.as_ref().unwrap().ask_id, "m1");
        // The root's turn ending leaves the member's ask and the plan gate.
        s.apply(PaneEvent::TurnDone {
            stop: "end_turn".into(),
            totals: Totals::default(),
        });
        assert_eq!(s.asks_open(), 2);
        // Answering the member's shows the plan gate next.
        s.drop_ask("m1");
        assert_eq!(s.ask.as_ref().unwrap().ask_id, "plan-gate-1");
        assert_eq!(s.state_word, "waiting for you");
        s.drop_ask("plan-gate-1");
        assert!(s.ask.is_none() && s.asks_open() == 0);
    }

    #[test]
    fn a_row_waiting_on_an_ask_reads_waiting_until_answered() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = fresh();
        s.apply(PaneEvent::ToolStarted(view("r1", "bash", "bash · read")));
        let mut a = ask_of("r1-ask", "bash");
        a.subject = "bash · ls".into();
        s.apply(PaneEvent::Ask(a));
        let line = |s: &PaneState| {
            let Some(Item::Tool(r)) = s.items.iter().rev().find(|i| matches!(i, Item::Tool(_)))
            else {
                panic!("no row")
            };
            tool_line(r, true, false, 80, Pal(false))
                .spans
                .iter()
                .map(|x| x.content.to_string())
                .collect::<String>()
        };
        assert_eq!(line(&s).trim_end(), "◦ bash · ls · waiting for you");
        // Answered: the call runs on.
        s.drop_ask("r1-ask");
        assert_eq!(line(&s).trim_end(), "◦ bash · ls · running");
    }

    #[test]
    fn a_waiting_row_takes_the_columns_glyph_and_the_strip_keeps_its_prompt() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = fresh();
        s.apply(PaneEvent::ToolStarted(view("r1", "bash", "bash · read")));
        let mut a = ask_of("r1-ask", "bash");
        a.subject = "bash · ls".into();
        s.apply(PaneEvent::Ask(a));
        let Some(Item::Tool(r)) = s.items.iter().rev().find(|i| matches!(i, Item::Tool(_))) else {
            panic!("no row")
        };
        // Transcript and drawer (one row): the waiting glyph `◦`, never `?`.
        let t = tool_line(r, true, false, 80, Pal(false))
            .spans
            .iter()
            .map(|x| x.content.to_string())
            .collect::<String>();
        assert!(t.starts_with("◦ bash · ls"), "{t:?}");
        assert!(!t.contains('?'), "{t:?}");
    }

    #[test]
    fn an_ask_cut_by_ctrl_c_reads_not_run_interrupted_in_the_row_and_the_drawer() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = fresh();
        s.apply(PaneEvent::ToolStarted(view("r1", "bash", "bash · read")));
        let mut a = ask_of("r1-ask", "bash");
        a.subject = "bash · ls".into();
        s.apply(PaneEvent::Ask(a));
        s.drop_ask("r1-ask");
        s.apply(PaneEvent::ToolFinished {
            call: view("r1", "bash", "bash · read"),
            summary: govrun_agent::notes::not_run("interrupted"),
            verdict: "not run".into(),
        });
        let Some(Item::Tool(r)) = s.items.iter().rev().find(|i| matches!(i, Item::Tool(_))) else {
            panic!("no row")
        };
        let t: String = tool_line(r, true, false, 80, Pal(false))
            .spans
            .iter()
            .map(|x| x.content.to_string())
            .collect();
        assert_eq!(t.trim_end(), "◦ bash · ls · not run · interrupted");
        // A call the stop skipped without an ask stays plain `not run`.
        let mut plain = r.clone();
        plain.asked = false;
        assert_eq!(not_run_word(&plain), "not run");
    }

    #[test]
    fn a_selected_tool_row_is_one_band_with_an_accent_marker_and_only_waiting_is_a_pill() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = fresh();
        s.apply(PaneEvent::ToolStarted(view("r1", "bash", "ls")));
        let Some(Item::Tool(r)) = s.items.iter().rev().find(|i| matches!(i, Item::Tool(_))) else {
            panic!("no row")
        };
        let l = tool_line(r, false, true, 40, Pal(true));
        assert_eq!(l.spans[0].content.as_ref(), "▸ ");
        // The marker in the text tone; the accent is the `◆`'s.
        assert_eq!(l.spans[0].style.fg, Some(TEXT));
        assert!(l.spans[0].style.add_modifier.contains(Modifier::BOLD));
        for sp in &l.spans {
            assert_eq!(sp.style.bg, Some(BG_SELECTED), "{sp:?}");
        }
        let w: usize = l.spans.iter().map(|x| x.content.width()).sum();
        assert_eq!(w, 40, "the band reaches the row's end");
        // Unselected: no band, the lead is the verdict glyph.
        let l = tool_line(r, false, false, 40, Pal(true));
        assert!(l.spans.iter().all(|x| x.style.bg.is_none()));
        // The tile header: the mode a word; an ask a word in the ask
        // colour (no filled pill).
        let mut t = sample();
        t.info.color = true;
        t.state_word = "working".into();
        let h = header_line(&t, Pal(true));
        assert!(h.spans.iter().all(|x| x.style.bg.is_none()), "{h:?}");
        t.state_word = "waiting for you".into();
        let h = header_line(&t, Pal(true));
        let pill = h.spans.last().unwrap();
        assert_eq!(pill.style.bg, None);
        assert_eq!(pill.style.fg, Some(WARNING));
        assert_eq!(pill.content.trim(), "waiting for you");
    }

    #[test]
    fn the_dots_use_this_panes_colour_tokens() {
        assert_eq!(govrun_tui::DOT_FULL, TEXT);
        assert_eq!(govrun_tui::DOT_HALF, SECONDARY);
        assert_eq!(govrun_tui::DOT_SMALL, MUTED);
    }

    #[test]
    fn a_model_call_shows_the_dots_until_its_first_token() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let t0 = Instant::now();
        let mut s = PaneState::new(info(false, true));
        s.info.animate = true;
        assert!(!s.wants_tick(), "idle: no tick asked for");
        s.begin_turn_at("go", t0);
        assert!(s.in_flight() && s.wants_tick());
        s.wait_tick = 3;
        s.now_override = Some(t0 + Duration::from_secs(4));
        let r = rows(&draw(&s, 80, 20));
        // The dots own thinking: the wait line has no face; under 100
        // columns the active step stands for `thinking`.
        let (_, l) = row_with(&r, "◦●◦  thinking");
        assert!(!l.contains("._."), "{l:?}");
        // The status line: the face (held, eyes up), then the counts.
        let st = crate::full::status_line_text(&s, 116);
        assert!(st.starts_with(" ._.  0 checked"), "{st}");
        // The first token replaces the line.
        s.apply_at(PaneEvent::Text("Hello".into()), t0 + Duration::from_secs(4));
        let r = rows(&draw(&s, 80, 20));
        assert!(!r.iter().any(|l| l.contains("thinking")), "{r:#?}");
        assert!(!s.in_flight());
        // Still (`GOVRUN_MASCOT=still`): one frame, no tick asked for.
        let mut still = PaneState::new(info(false, true));
        still.begin_turn_at("go", t0);
        assert!(still.in_flight() && !still.wants_tick());
        for tick in [0, 3, 6, 9] {
            still.wait_tick = tick;
            let r = rows(&draw(&still, 80, 20));
            row_with(&r, "●◦·  thinking");
            assert!(!r.iter().any(|l| l.contains("perceive")), "{r:#?}");
        }
    }

    #[test]
    fn a_tool_row_rolls_then_settles_with_its_time() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let t0 = Instant::now();
        let mut s = fresh();
        s.info.animate = true;
        s.apply_at(PaneEvent::ToolStarted(view("c1", "bash", "cargo test")), t0);
        s.wait_tick = 6;
        s.now_override = Some(t0 + Duration::from_secs(12));
        let r = rows(&draw(&s, 80, 30));
        // A gray dot row, its seconds counting at the right.
        let (_, l) = row_with(&r, "● bash  cargo test");
        assert!(l.trim_end().ends_with("running 12s"), "{l:?}");
        assert!(s.wants_tick());
        // The drawer draws the same row.
        s.now_override = Some(t0 + Duration::from_millis(12_400));
        s.apply_at(
            PaneEvent::ToolFinished {
                call: view("c1", "bash", "cargo test"),
                summary: "ok".into(),
                verdict: "allow".into(),
            },
            t0 + Duration::from_millis(12_400),
        );
        let r = rows(&draw(&s, 80, 30));
        let (_, l) = row_with(&r, "● bash  cargo test");
        assert!(l.trim_end().ends_with("done 12s"), "{l:?}");
        // A fetch reads `fetching <host>`.
        s.apply_at(
            PaneEvent::ToolStarted(view("c2", "fetch", "https://docs.rs/ratatui/latest")),
            t0,
        );
        let r = rows(&draw(&s, 80, 30));
        row_with(&r, "● web  docs.rs");
        // A quick call keeps its row as before.
        assert_eq!(fetch_host("docs.rs"), "docs.rs");
    }

    #[test]
    fn the_quiet_transcript_shows_a_live_row_while_a_tool_runs_and_drops_it_after() {
        govrun_tui::glyphs::force(Some(false));
        let t0 = Instant::now();
        let mut s = PaneState::new(info(false, true));
        s.transcript_rows = false;
        s.begin_turn_at("show me a diagram", t0);
        s.apply_at(PaneEvent::CallStarted, t0);
        s.apply_at(PaneEvent::Text("I will make a diagram:".into()), t0);
        s.apply_at(
            PaneEvent::ToolStarted(view("c1", "bash", "python3 main.py")),
            t0,
        );
        s.now_override = Some(t0 + Duration::from_secs(3));
        let r = rows(&draw(&s, 80, 20));
        let (_, l) = row_with(&r, "bash · python3 main.py");
        assert!(l.trim_end().ends_with("3 s"), "{l:?}");
        // The quiet transcript draws no tool row of its own.
        assert!(
            !r.iter()
                .any(|l| l.contains("● bash") || l.contains("◦ bash"))
        );
        s.apply_at(
            PaneEvent::ToolFinished {
                call: view("c1", "bash", "python3 main.py"),
                summary: "ok".into(),
                verdict: "allowed".into(),
            },
            t0 + Duration::from_secs(4),
        );
        s.now_override = Some(t0 + Duration::from_secs(5));
        let r = rows(&draw(&s, 80, 20));
        assert!(!r.iter().any(|l| l.contains("python3 main.py")), "{r:#?}");
        // Rows mode keeps its own tool rows.
        s.set_transcript_rows(true);
        let r = rows(&draw(&s, 80, 20));
        assert!(r.iter().any(|l| l.contains("python3 main.py")), "{r:#?}");
    }

    #[test]
    fn streamed_text_appears_as_it_arrives() {
        let t0 = Instant::now();
        let mut s = PaneState::new(info(false, true));
        s.begin_turn_at("go", t0);
        s.apply_at(PaneEvent::CallStarted, t0);
        s.apply_at(PaneEvent::Text("First part ".into()), t0);
        let r = rows(&draw(&s, 80, 20));
        row_with(&r, "First part");
        s.apply_at(PaneEvent::Text("and the rest.".into()), t0);
        let r = rows(&draw(&s, 80, 20));
        row_with(&r, "First part and the rest.");
    }

    #[test]
    fn a_heredoc_to_stdout_is_shown_in_the_quiet_transcript() {
        govrun_tui::glyphs::force(Some(false));
        let t0 = Instant::now();
        let mut s = PaneState::new(info(false, true));
        s.transcript_rows = false;
        s.begin_turn_at("show me a diagram", t0);
        let mut v = view("c1", "bash", "cat heredoc");
        v.shown = Some("## Layout\n- **left** rail\n- right column".into());
        s.apply_at(PaneEvent::ToolStarted(v.clone()), t0);
        s.apply_at(
            PaneEvent::ToolFinished {
                call: v,
                summary: "ok".into(),
                verdict: "allowed".into(),
            },
            t0,
        );
        let r = rows(&draw(&s, 80, 20));
        row_with(&r, "shown by the agent through a shell command");
        row_with(&r, "Layout");
        row_with(&r, "left rail");
        assert!(
            !r.iter().any(|l| l.contains("##") || l.contains("**")),
            "{r:#?}"
        );
        // Rows mode draws the call as a row, not the text.
        s.set_transcript_rows(true);
        let r = rows(&draw(&s, 80, 20));
        assert!(
            !r.iter().any(|l| l.contains("shown by the agent")),
            "{r:#?}"
        );
    }

    #[test]
    fn an_estimated_status_after_the_answer_never_reopens_thinking() {
        // An endpoint that reports no usage: the status after the call is
        // still an estimate. Only the call-started event opens the dots.
        let t0 = Instant::now();
        let mut s = PaneState::new(info(false, true));
        s.begin_turn_at("go", t0);
        s.apply_at(PaneEvent::CallStarted, t0);
        s.apply_at(PaneEvent::Text("The answer.".into()), t0);
        let estimated = StatusLine {
            turn: 1,
            context_tokens: 300,
            context_estimated: true,
            ..StatusLine::default()
        };
        s.apply_at(PaneEvent::Status(estimated.clone()), t0);
        assert!(s.call_started.is_none());
        s.now_override = Some(t0 + Duration::from_secs(9));
        let r = rows(&draw(&s, 80, 20));
        assert!(!r.iter().any(|l| l.contains("thinking")), "{r:#?}");
        // The next call opens it again, on its own event.
        s.apply_at(PaneEvent::Status(estimated), t0);
        assert!(s.call_started.is_none());
        s.apply_at(PaneEvent::CallStarted, t0);
        assert!(s.call_started.is_some());
    }

    #[test]
    fn in_flight_frames_patch_the_rows_without_rewrapping_the_body() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = fresh();
        s.info.animate = true;
        for i in 0..250 {
            s.items.push(Item::User(format!("question {i} ").repeat(8)));
            s.items
                .push(Item::Assistant(format!("answer {i} ").repeat(12)));
        }
        s.apply(PaneEvent::ToolStarted(view("c1", "bash", "cargo test")));
        let before = REBUILDS.with(|c| c.get());
        let _ = s.transcript_owned(80);
        let first = REBUILDS.with(|c| c.get());
        assert_eq!(first, before + 1, "one build of the body");
        for tick in 0..24 {
            s.wait_tick = tick;
            let (lines, _) = s.transcript_owned(80);
            let text: Vec<String> = lines
                .iter()
                .map(|l| l.spans.iter().map(|x| x.content.as_ref()).collect())
                .collect();
            assert!(
                text.iter().any(|l| l.contains("● bash  cargo test")),
                "tick {tick}"
            );
        }
        assert_eq!(REBUILDS.with(|c| c.get()), first, "no rewrap per frame");
    }

    #[test]
    fn a_running_row_keeps_its_dots_selected_its_cut_and_no_credentials() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let t0 = Instant::now();
        let mut s = fresh();
        let long = format!("cargo test {}", "x".repeat(80));
        s.apply_at(PaneEvent::ToolStarted(view("c1", "bash", &long)), t0);
        let Some(Item::Tool(r)) = s.items.last().cloned() else {
            panic!("no row")
        };
        let wait = |secs: u64| WaitCtx {
            now: t0 + Duration::from_secs(secs),
        };
        let text = |l: Line| {
            l.spans
                .iter()
                .map(|x| x.content.to_string())
                .collect::<String>()
        };
        // Selected: the band and `▸` (no dots on a row).
        let sel = text(tool_line_at(&r, true, true, 60, Pal(false), Some(wait(0))));
        assert!(sel.starts_with("▸ bash"), "{sel:?}");
        // The subject is cut the same before and after the time shows.
        let a = text(tool_line_at(&r, true, false, 60, Pal(false), Some(wait(1))));
        let b = text(tool_line_at(&r, true, false, 60, Pal(false), Some(wait(3))));
        let cut = |t: &str| t.split('…').next().unwrap_or("").to_string();
        assert_eq!(cut(&a), cut(&b), "{a:?} {b:?}");
        assert!(b.trim_end().ends_with("3 s"), "{b:?}");
        // A credentialed URL shows its host only.
        assert_eq!(
            fetch_host("https://user:tok3n@api.example.com/x"),
            "api.example.com"
        );
        assert_eq!(fetch_host("https://docs.rs/ratatui"), "docs.rs");
    }

    #[test]
    fn a_member_finishing_clears_its_ask() {
        let mut s = fresh();
        s.apply(PaneEvent::ToolStarted(view(
            "explore-1:c1",
            "explore-1 · bash",
            "ls",
        )));
        s.apply(PaneEvent::Ask(ask_of("m1", "explore-1 · bash")));
        s.apply(PaneEvent::ToolFinished {
            call: view("explore-1:c1", "explore-1 · bash", "ls"),
            summary: "denied".into(),
            verdict: "blocked".into(),
        });
        assert!(s.ask.is_none());
    }

    #[test]
    fn an_open_list_takes_the_keys_and_the_ask_waits() {
        let mut s = fresh();
        s.apply(PaneEvent::ToolStarted(view("r1", "bash", "rm x")));
        s.apply(PaneEvent::Ask(ask_of("r1-ask", "bash")));
        s.open_list(
            crate::list::ListOverlay::new(
                crate::list::ListKind::Model { save: false },
                "pick a model",
                vec![crate::list::ListRow::item("m", "m", "")],
            )
            .filtering(),
        );
        for c in ['y', 'n'] {
            let a = s.on_key(key(KeyCode::Char(c)));
            assert!(!matches!(a, PaneAction::Answer { .. }), "{c} answered");
        }
        assert!(s.ask.is_some());
        let line = crate::full::status_line_text(&s, 200);
        assert!(line.contains("1 ask waiting"), "{line}");
        // Closed, the ask takes y again.
        s.list = None;
        s.input.clear();
        assert!(!crate::full::status_line_text(&s, 200).contains("ask waiting"));
        assert!(matches!(
            s.on_key(key(KeyCode::Char('y'))),
            PaneAction::Answer { allow: true, .. }
        ));
    }

    #[test]
    fn a_cell_range_reads_as_drawn() {
        let lines: Vec<String> = vec![
            "hello world   ".into(),
            "中文 ok".into(),
            "last line".into(),
        ];
        // One row, columns 6..=10.
        assert_eq!(range_text(&lines, 10, (10, 6), (10, 10)), "world");
        // Several rows, trailing spaces trimmed, reversed ends ordered.
        assert_eq!(
            range_text(&lines, 10, (12, 3), (10, 6)),
            "world\n中文 ok\nlast"
        );
        // A wide glyph is two cells: column 2 is the second glyph.
        assert_eq!(range_text(&lines, 10, (11, 2), (11, 3)), "文");
        assert_eq!(range_text(&lines, 10, (11, 1), (11, 1)), "中");
        assert_eq!(word_at("say hello now", 5), Some((4, 8)));
        assert_eq!(word_at("say hello now", 3), None);
    }

    fn with_text(s: &PaneState, top: usize) {
        *s.hits.borrow_mut() = Hits {
            transcript: Rect::new(0, 2, 40, 5),
            top,
            lines_from: 0,
            lines: (0..30).map(|i| format!("line number {i}")).collect(),
            ..Hits::default()
        };
    }

    #[test]
    fn a_right_press_copies_the_message_under_the_pointer() {
        let mut s = PaneState::new(info(false, true));
        s.items.push(Item::User("first question".into()));
        s.items.push(Item::User("second question".into()));
        with_text(&s, 10);
        // Screen row 3 is the transcript's second row: the second item.
        s.hits.borrow_mut().rows = vec![Some(0), Some(1)];
        let a = s.on_mouse(mouse_at(MouseEventKind::Down(MouseButton::Right), 5, 3));
        match a {
            PaneAction::Copy(t) => assert!(t.contains("second question"), "{t:?}"),
            other => panic!("expected a copy, got {other:?}"),
        }
        assert_eq!(s.selected, Some(1));
        // A right press on an empty row copies nothing.
        let a = s.on_mouse(mouse_at(MouseEventKind::Down(MouseButton::Right), 5, 5));
        assert_eq!(a, PaneAction::None);
    }

    #[test]
    fn a_drag_selects_and_copies_and_a_click_does_not() {
        let mut s = PaneState::new(info(false, true));
        with_text(&s, 10);
        // A plain click: no copy, no highlight left.
        assert_eq!(s.on_mouse(mouse_at(left(), 2, 3)), PaneAction::None);
        assert_eq!(
            s.on_mouse(mouse_at(MouseEventKind::Up(MouseButton::Left), 2, 3)),
            PaneAction::None
        );
        assert!(s.text_sel.is_none());
        // Press, drag, release: the text between, copied; the highlight stays.
        s.last_press = None;
        s.on_mouse(mouse_at(left(), 5, 2));
        s.on_mouse(mouse_at(MouseEventKind::Drag(MouseButton::Left), 5, 3));
        let a = s.on_mouse(mouse_at(MouseEventKind::Up(MouseButton::Left), 5, 3));
        assert_eq!(a, PaneAction::Copy("number 10\nline n".into()));
        assert!(s.text_sel.is_some());
        // Esc clears it.
        s.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(s.text_sel.is_none());
    }

    /// A pane with one tool row on screen row 2 (the transcript's first).
    fn one_tool_row() -> PaneState {
        let mut s = PaneState::new(info(false, true));
        s.transcript_rows = true;
        s.begin_turn("go");
        s.apply(PaneEvent::ToolStarted(view("r1", "bash", "bash · ls")));
        let at = s.items.len() - 1;
        // Idle, drawer shut: Tab picks a row and Enter sends.
        s.running = false;
        s.drawer = false;
        with_text(&s, 0);
        s.hits.borrow_mut().rows = vec![Some(at)];
        s
    }

    #[test]
    fn typing_y_after_a_click_goes_to_the_input() {
        let mut s = one_tool_row();
        s.on_mouse(mouse_at(left(), 2, 2));
        s.on_mouse(mouse_at(MouseEventKind::Up(MouseButton::Left), 2, 2));
        assert!(s.selected.is_some());
        assert_eq!(s.on_key(key(KeyCode::Char('y'))), PaneAction::None);
        assert_eq!(s.input, "y");
        // Sending the line lets go of the row.
        assert!(matches!(
            s.on_key(key(KeyCode::Enter)),
            PaneAction::Submit(_)
        ));
        assert_eq!(s.selected, None);
    }

    #[test]
    fn y_right_after_selecting_still_copies() {
        let mut s = one_tool_row();
        s.on_key(key(KeyCode::Tab));
        assert!(s.selected.is_some());
        assert!(matches!(
            s.on_key(key(KeyCode::Char('y'))),
            PaneAction::Copy(_)
        ));
        assert!(s.input.is_empty());
        // A right press selects and arms it too.
        let mut s = one_tool_row();
        assert!(matches!(
            s.on_mouse(mouse_at(MouseEventKind::Down(MouseButton::Right), 2, 2)),
            PaneAction::Copy(_)
        ));
        assert!(matches!(
            s.on_key(key(KeyCode::Char('y'))),
            PaneAction::Copy(_)
        ));
    }

    #[test]
    fn typing_any_letter_disarms_the_copy_key() {
        let mut s = one_tool_row();
        s.on_key(key(KeyCode::Tab));
        s.on_key(key(KeyCode::Char('a')));
        s.on_key(key(KeyCode::Char('y')));
        assert_eq!(s.input, "ay");
        // Emptied again, `y` still types: only a new selection arms it.
        s.on_key(key(KeyCode::Backspace));
        s.on_key(key(KeyCode::Backspace));
        assert_eq!(s.on_key(key(KeyCode::Char('y'))), PaneAction::None);
        assert_eq!(s.input, "y");
    }

    #[test]
    fn a_drag_past_the_top_scrolls_and_extends() {
        let mut s = PaneState::new(info(false, true));
        s.scroll_max.set(Some(100));
        with_text(&s, 10);
        s.on_mouse(mouse_at(left(), 0, 4));
        s.on_mouse(mouse_at(MouseEventKind::Drag(MouseButton::Left), 0, 0));
        assert_eq!(s.scroll, 1);
        assert_eq!(s.text_sel.unwrap().b.0, 9);
    }

    fn mouse_at(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn left() -> MouseEventKind {
        MouseEventKind::Down(MouseButton::Left)
    }

    /// The picker as drawn at the top of an 80x20 rect at (0, 2): the
    /// title and a blank row, then one row per model.
    fn picker_hits(s: &PaneState) {
        let n = s.picker.as_ref().unwrap().rows.len();
        let mut h = s.hits.borrow_mut();
        h.picker = Some(Rect::new(0, 2, 80, 20));
        h.picker_rows = [None, None].into_iter().chain((0..n).map(Some)).collect();
    }

    #[test]
    fn a_click_on_a_picker_row_picks_that_model() {
        let mut s = PaneState::new(info(true, true));
        s.open_picker();
        picker_hits(&s);
        let p = s.picker.as_ref().unwrap();
        let second = p.rows.iter().filter(|r| r.runnable).nth(1).unwrap();
        let i = p.rows.iter().position(|r| r.id == second.id).unwrap();
        let id = second.id.clone();
        let a = s.on_mouse(mouse_at(left(), 5, 2 + 2 + i as u16));
        assert_eq!(a, PaneAction::Slash(format!("/model {id}")));
        assert!(s.picker.is_none());
    }

    #[test]
    fn the_wheel_over_the_picker_moves_the_selection() {
        let mut s = PaneState::new(info(true, true));
        s.open_picker();
        picker_hits(&s);
        let start = s.picker.as_ref().unwrap().at;
        let v = s.version;
        s.on_mouse(mouse_at(MouseEventKind::ScrollDown, 5, 6));
        assert_ne!(s.picker.as_ref().unwrap().at, start);
        assert!(s.version > v);
        s.on_mouse(mouse_at(MouseEventKind::ScrollUp, 5, 6));
        assert_eq!(s.picker.as_ref().unwrap().at, start);
        // The transcript under it does not scroll.
        assert_eq!(s.scroll, 0);
    }

    #[test]
    fn a_click_outside_the_picker_closes_it() {
        let mut s = PaneState::new(info(true, true));
        s.open_picker();
        picker_hits(&s);
        let a = s.on_mouse(mouse_at(left(), 5, 30));
        assert_eq!(a, PaneAction::None);
        assert!(s.picker.is_none());
    }

    /// The palette as `list_lines` draws it into a 80x20 rect at (0, 2).
    fn list_hits(s: &PaneState) {
        let (_, owner) = crate::full::list_lines_owned(s.list.as_ref().unwrap(), 80, 20, Pal(true));
        let mut h = s.hits.borrow_mut();
        h.list = Some(Rect::new(0, 2, 80, 20));
        h.list_rows = owner;
    }

    #[test]
    fn a_click_on_a_palette_item_runs_it() {
        let mut s = PaneState::new(info(true, true));
        s.list = Some(crate::choices::palette(""));
        assert!(s.list.is_some());
        list_hits(&s);
        let h = s.hits.borrow().clone();
        let (y, i) = h
            .list_rows
            .iter()
            .enumerate()
            .filter_map(|(y, o)| o.map(|i| (y, i)))
            .nth(1)
            .unwrap();
        let cmd = s.list.as_ref().unwrap().rows[i].key.clone();
        let a = s.on_mouse(mouse_at(left(), 5, 2 + y as u16));
        assert_eq!(a, PaneAction::Slash(cmd));
        assert!(s.list.is_none());
    }

    #[test]
    fn a_click_on_a_list_header_keeps_the_list_open() {
        let mut s = PaneState::new(info(true, true));
        s.list = Some(crate::choices::palette(""));
        list_hits(&s);
        let l = s.list.as_ref().unwrap().clone();
        let h = s.hits.borrow().clone();
        // The first header sits under the title and blank row, owned by none.
        let y = (0..h.list_rows.len())
            .find(|y| h.list_rows[*y].is_none() && *y >= 2)
            .unwrap();
        assert!(l.rows.iter().any(|r| r.header));
        let a = s.on_mouse(mouse_at(left(), 5, 2 + y as u16));
        assert_eq!(a, PaneAction::None);
        assert_eq!(s.list.as_ref(), Some(&l));
        // The wheel over it moves the selection.
        s.on_mouse(mouse_at(MouseEventKind::ScrollDown, 5, 2 + y as u16));
        assert_ne!(s.list.as_ref().unwrap().at, l.at);
    }

    #[test]
    fn a_click_on_a_disabled_list_row_does_not_pick_it() {
        let mut s = PaneState::new(info(true, true));
        let mut off = crate::list::ListRow::item("off", "off", "not in this build");
        off.enabled = false;
        s.open_list(crate::list::ListOverlay::new(
            crate::list::ListKind::Model { save: false },
            "pick a model",
            vec![crate::list::ListRow::item("on", "on", ""), off],
        ));
        list_hits(&s);
        let h = s.hits.borrow().clone();
        let y = h.list_rows.iter().position(|o| *o == Some(1)).unwrap();
        let before = s.list.clone();
        let items = s.items.len();
        let a = s.on_mouse(mouse_at(left(), 5, 2 + y as u16));
        assert_eq!(a, PaneAction::None);
        assert_eq!(s.list, before, "the arrows skip it, so the click does");
        assert_eq!(s.items.len(), items);
    }

    #[test]
    fn enter_on_a_model_without_its_key_says_so_inside_the_open_list() {
        let mut s = PaneState::new(info(true, true));
        let why = crate::choices::key_unset_line("kimi-k3", "MOONSHOT_API_KEY");
        let mut row =
            crate::list::ListRow::item("kimi-k3", "Kimi K3", "key: MOONSHOT_API_KEY not set");
        row.enabled = false;
        row.why = why.clone();
        s.open_list(crate::list::ListOverlay::new(
            crate::list::ListKind::Model { save: false },
            "pick a model",
            vec![row],
        ));
        let a = s.on_key(key(KeyCode::Enter));
        assert_eq!(a, PaneAction::None);
        let l = s.list.as_ref().expect("the list stays open");
        assert_eq!(
            l.footer,
            vec![why.clone()],
            "the reason shows inside the list"
        );
        assert!(
            matches!(s.items.last(), Some(Item::Info(line)) if *line == why),
            "and in the transcript: {:?}",
            s.items.last()
        );
    }

    /// Draws `s` on a short screen, so the overlays scroll.
    fn draw_short(s: &PaneState) {
        let mut t = Terminal::new(TestBackend::new(80, 16)).unwrap();
        t.draw(|f| render(f, f.area(), s)).unwrap();
    }

    #[test]
    fn a_click_on_a_scrolled_picker_picks_the_row_drawn_there() {
        let mut s = PaneState::new(info(true, true));
        s.open_picker();
        s.on_key(key(KeyCode::End));
        let p = s.picker.as_ref().unwrap();
        let last = p.at;
        let id = p.rows[last].id.clone();
        draw_short(&s);
        let h = s.hits.borrow().clone();
        let r = h.picker.unwrap();
        assert!(!h.picker_rows.contains(&Some(0)), "the window scrolled");
        let y = h.picker_rows.iter().position(|o| *o == Some(last)).unwrap();
        let a = s.on_mouse(mouse_at(left(), 5, r.y + y as u16));
        assert_eq!(a, PaneAction::Slash(format!("/model {id}")));
    }

    #[test]
    fn a_short_tile_still_draws_and_picks_a_model() {
        let mut s = PaneState::new(info(true, true));
        s.open_picker();
        let mut t = Terminal::new(TestBackend::new(80, 12)).unwrap();
        t.draw(|f| render(f, f.area(), &s)).unwrap();
        let h = s.hits.borrow().clone();
        let r = h.picker.unwrap();
        assert!(r.height > h.transcript.height, "it covers the input rows");
        let (y, i) = h
            .picker_rows
            .iter()
            .enumerate()
            .find_map(|(y, o)| o.map(|i| (y, i)))
            .expect("a model row is drawn");
        let id = s.picker.as_ref().unwrap().rows[i].id.clone();
        let b = t.backend().buffer();
        let drawn: String = (0..b.area.width)
            .map(|x| b[(x, r.y + y as u16)].symbol().to_string())
            .collect();
        assert!(drawn.contains(&id), "{drawn}");
        let a = s.on_mouse(mouse_at(left(), 5, r.y + y as u16));
        assert_eq!(a, PaneAction::Slash(format!("/model {id}")));
    }

    #[test]
    fn a_click_on_a_scrolled_list_picks_the_row_drawn_there() {
        let mut s = PaneState::new(info(true, true));
        s.list = Some(crate::choices::palette(""));
        s.on_key(key(KeyCode::End));
        let l = s.list.as_ref().unwrap();
        let cmd = l.rows[l.at].key.clone();
        let at = l.at;
        draw_short(&s);
        let h = s.hits.borrow().clone();
        let r = h.list.unwrap();
        let first = l.rows.iter().position(|r| !r.header).unwrap();
        assert!(!h.list_rows.contains(&Some(first)), "the window scrolled");
        let y = h.list_rows.iter().position(|o| *o == Some(at)).unwrap();
        let a = s.on_mouse(mouse_at(left(), 5, r.y + y as u16));
        assert_eq!(a, PaneAction::Slash(cmd));
    }

    fn call(s: &mut PaneState, id: &str, tool: &str, summary: &str, verdict: &str) {
        s.apply(PaneEvent::ToolStarted(view(id, tool, summary)));
        s.apply(PaneEvent::ToolFinished {
            call: view(id, tool, summary),
            summary: "ok".into(),
            verdict: verdict.into(),
        });
    }

    #[test]
    fn the_approval_line_redacts_secrets_and_replaces_bidi_overrides() {
        let key = "AKIAFAKEFAKEFAKEFAKE";
        let a = AskView {
            ask_id: "a1".into(),
            subject: String::new(),
            tool: "bash\u{202e}".into(),
            summary: format!("bash · aws s3 ls --key {key}"),
            reason: Some(format!("rule 2: uses {key} \u{202e}exe.txt")),
            decision: None,
        };
        for width in [FULL_COLS - 1, 200] {
            let t: String = approval_line(&a, width, true, Pal(false))
                .spans
                .iter()
                .map(|x| x.content.to_string())
                .collect();
            assert!(!t.contains(key), "{t}");
            assert!(!t.contains('\u{202e}'), "{t:?}");
            assert!(t.contains("[redacted:aws]"), "{t}");
            if width >= FULL_COLS {
                assert!(t.contains("uses [redacted:aws]"), "{t}");
            }
        }
    }

    #[test]
    fn tool_lines_redact_secrets_and_replace_bidi_characters() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let key = "AKIAFAKEFAKEFAKEFAKE";
        let row = ToolRow {
            call_id: "c1".into(),
            tool: "bash".into(),
            summary: format!("bash · aws s3 ls --key {key} \u{202e}txt.exe"),
            verdict: Some("blocked".into()),
            outcome: format!("blocked by rule 2: uses {key} \u{2066}here"),
            expanded: false,
            bytes: 0,
            subject: String::new(),
            asked: false,
            scored: false,
            waiting: false,
            started: None,
            took: None,
            change: None,
            image: false,
        };
        let text = |l: Line| {
            l.spans
                .iter()
                .map(|x| x.content.to_string())
                .collect::<String>()
        };
        let t = text(tool_line(&row, true, false, 200, Pal(false)));
        assert!(!t.contains(key), "{t}");
        assert!(t.contains("[redacted:aws]"), "{t}");
        assert!(!t.contains('\u{202e}') && !t.contains('\u{2066}'), "{t:?}");
        assert!(t.starts_with("✗ bash · aws s3 ls"), "{t}");
        assert_eq!(blocked_word(&row.outcome), "blocked · rule 2");
    }

    #[test]
    fn a_long_path_in_an_expanded_error_wraps_at_a_slash() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let path = "/tmp/worker-0/-home-user/fc4f1f88-fe44-5cd3-b640-c41d5e90eba3/scratchpad/example-folder/repo/main.rs";
        let text = format!("error: NotFound: not found: {path}");
        let lines = wrap(&text, 90);
        assert_eq!(lines[0], "error: NotFound: not found:");
        assert_eq!(lines.concat().replace("found:/", "found: /"), text);
        for l in &lines[1..] {
            assert!(l.width() <= 90, "{l}");
        }
        // Every break falls after a `/`.
        for l in &lines[1..lines.len() - 1] {
            assert!(l.ends_with('/'), "{lines:#?}");
        }
        assert_eq!(lines.last().unwrap(), "repo/main.rs");
        // A word with no `/` that fits still splits at the width.
        assert_eq!(wrap("abcdefgh", 3), vec!["abc", "def", "gh"]);
        // In the expanded row: no line ends mid-name.
        let mut s = fresh();
        s.apply(PaneEvent::ToolStarted(view("c1", "read", "main.rs")));
        s.apply(PaneEvent::ToolFinished {
            call: view("c1", "read", "main.rs"),
            summary: text.clone(),
            verdict: "error".into(),
        });
        for i in &mut s.items {
            if let Item::Tool(r) = i {
                r.expanded = true;
            }
        }
        let r = rows(&draw(&s, 100, 40));
        let body: Vec<String> = r
            .iter()
            .map(|l| {
                l.trim_matches(|c: char| c == '│' || c.is_whitespace())
                    .to_string()
            })
            .collect();
        assert!(
            body.iter().any(|l| l == "error: NotFound: not found:"),
            "{r:#?}"
        );
        let at = body
            .iter()
            .position(|l| l.starts_with("/tmp/"))
            .expect("path");
        assert!(body[at].ends_with('/'), "{r:#?}");
        assert_eq!(body[at + 1], "main.rs", "{r:#?}");
    }

    #[test]
    fn cache_share_counts_openai_cached_input_once() {
        // Providers report `input` without the cached part (OpenAI's
        // prompt_tokens minus cached_tokens), so 700 + 300 is the prompt.
        let mut s = fresh();
        s.status.input_tokens = 700;
        s.status.cache_read_tokens = 300;
        assert_eq!(s.cache_pct(), Some(30));
    }

    fn caps_for(vars: &'static [(&'static str, &'static str)]) -> govrun_tui::TermCaps {
        govrun_tui::TermCaps::from_env(
            &move |k: &str| {
                vars.iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| v.to_string())
            },
            true,
        )
    }

    #[test]
    fn no_truecolor_reaches_a_256_colour_terminal() {
        let caps = caps_for(&[("TERM", "xterm-256color")]);
        for standalone in [true, false] {
            let mut s = sample();
            s.info.standalone = standalone;
            s.info.caps = Some(caps);
            // The drawer and the keys overlay paint their own colours too.
            for open in [false, true] {
                s.drawer = open && standalone;
                let b = draw(&s, 120, 40);
                for y in 0..b.area.height {
                    for x in 0..b.area.width {
                        let c = &b[(x, y)];
                        for col in [c.fg, c.bg, c.underline_color] {
                            assert!(
                                !matches!(col, Color::Rgb(..)),
                                "{standalone} {open} ({x},{y}) {col:?}"
                            );
                        }
                    }
                }
            }
        }
        // Truecolor keeps 24-bit colour.
        let mut s = sample();
        s.info.caps = Some(caps_for(&[
            ("TERM", "xterm-256color"),
            ("COLORTERM", "truecolor"),
        ]));
        let b = draw(&s, 120, 40);
        assert!(
            (0..b.area.width).any(|x| matches!(b[(x, 0)].fg, Color::Rgb(..))),
            "truecolor stays"
        );
    }

    #[test]
    fn the_tile_status_line_drops_whole_parts_to_fit() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let s = sample();
        let full = status_text(&s);
        assert!(
            full.ends_with("memory 0 facts · session a1b2c3d4"),
            "{full}"
        );
        for w in [25usize, 30, 40, 50, 60, 80] {
            let t = status_text_fit(&s, w);
            assert!(t.width() <= w, "{w}: {t}");
            assert!(!t.contains('…'), "{w}: {t}");
            // Every part it keeps is whole.
            for part in t.split(" · ") {
                assert!(full.contains(part), "{w}: {part}");
            }
            // The count by mode goes last, as one part.
            assert!(t.contains("2 checked · 1 blocked"), "{w}: {t}");
            assert!(
                !t.ends_with("· memory") && !t.contains("· memory 0 ·"),
                "{t}"
            );
        }
        assert_eq!(status_text_fit(&s, 200), full);
        let t = status_text_fit(&s, 50);
        assert!(!t.contains("memory") && !t.contains("session"), "{t}");
    }

    fn remembered(s: &mut PaneState, origin: govrun_govern::AskOrigin) {
        s.remember.insert(
            "a1".into(),
            govrun_govern::AskInfo {
                origin,
                key: "bash".into(),
                target: String::new(),
            },
        );
    }

    #[test]
    fn s_and_p_keep_an_answer_and_the_floor_asks_every_time() {
        use govrun_govern::AskOrigin;
        let mut s = sample();
        s.input.clear();
        // No origin known (a plan gate, a member's ask): answered once.
        assert_eq!(s.on_key(key(KeyCode::Char('s'))), PaneAction::None);
        assert_eq!(s.hint.as_deref(), Some(crate::remember::ONCE_ONLY));
        remembered(&mut s, AskOrigin::Policy(1, Box::default()));
        assert_eq!(
            s.on_key(key(KeyCode::Char('s'))),
            PaneAction::Remember {
                ask_id: "a1".into(),
                project: false
            }
        );
        assert_eq!(
            s.on_key(key(KeyCode::Char('p'))),
            PaneAction::Remember {
                ask_id: "a1".into(),
                project: true
            }
        );
        // The safety floor: neither key answers, the line says why.
        remembered(&mut s, AskOrigin::Floor);
        for c in ['s', 'p'] {
            s.hint = None;
            assert_eq!(s.on_key(key(KeyCode::Char(c))), PaneAction::None);
            assert_eq!(s.hint.as_deref(), Some("the safety floor asks every time"));
        }
        assert!(s.ask.is_some(), "still waiting");
    }

    #[test]
    fn a_shown_rule_waits_for_y_or_enter_and_any_other_key_cancels() {
        let mut s = sample();
        s.input.clear();
        remembered(&mut s, govrun_govern::AskOrigin::Policy(1, Box::default()));
        // `p` only asks the driver to show the rule: nothing is written.
        assert!(matches!(
            s.on_key(key(KeyCode::Char('p'))),
            PaneAction::Remember { project: true, .. }
        ));
        for k in [KeyCode::Esc, KeyCode::Char('x'), KeyCode::Char('n')] {
            s.confirm_rule = Some("a1".into());
            assert_eq!(s.on_key(key(k)), PaneAction::None, "{k:?}");
            assert_eq!(s.hint.as_deref(), Some("not written"));
            assert!(s.confirm_rule.is_none() && s.ask.is_some());
        }
        for k in [KeyCode::Char('y'), KeyCode::Enter] {
            s.confirm_rule = Some("a1".into());
            assert_eq!(
                s.on_key(key(k)),
                PaneAction::ConfirmRule {
                    ask_id: "a1".into()
                }
            );
        }
        // Typing a line while the ask shows never reaches `p`.
        s.input = "ex".into();
        assert!(!matches!(
            s.on_key(key(KeyCode::Char('p'))),
            PaneAction::Remember { .. } | PaneAction::ConfirmRule { .. }
        ));
    }

    #[test]
    fn the_ask_line_lists_s_and_p_at_80_and_120_columns_but_not_for_the_floor() {
        use govrun_govern::AskOrigin;
        let mut s = sample();
        remembered(&mut s, AskOrigin::Policy(1, Box::default()));
        let r = rows(&draw(&s, 120, 40));
        let (_, l) = row_with(&r, "y once · s this session · p this project · n no");
        assert!(l.contains("bash · rm -rf build"), "{l}");
        let r = rows(&draw(&s, 80, 40));
        let (_, l) = row_with(&r, "? y once · s session · p project · n no · bash");
        assert!(l.trim_end().chars().count() <= 80, "{l}");
        remembered(&mut s, AskOrigin::Floor);
        let r = rows(&draw(&s, 120, 40));
        let (_, l) = row_with(&r, "? bash · rm -rf build");
        assert!(
            l.contains("y allow · n deny") && !l.contains("p this project"),
            "{l}"
        );
        let r = rows(&draw(&s, 80, 40));
        let (_, l) = row_with(&r, "? y allow · n deny · bash");
        assert!(!l.contains("s session"), "{l}");
    }

    #[test]
    fn a_without_an_app_says_how_to_answer_here() {
        let mut s = sample();
        s.input.clear();
        s.on_key(key(KeyCode::Char('a')));
        assert_eq!(
            s.hint.as_deref(),
            Some("no app connected · y allows, n denies")
        );
        s.info.connected = true;
        s.on_key(key(KeyCode::Char('a')));
        assert_eq!(
            s.hint.as_deref(),
            Some("answer it in the app's Approval inbox")
        );
    }

    fn full(enforced: bool) -> PaneState {
        let mut i = info(false, true);
        i.enforced = enforced;
        let mut s = PaneState::new(i);
        // the rows layout (`/transcript rows`); the quiet tests set it off
        s.transcript_rows = true;
        s.begin_turn("go");
        s
    }

    fn ask_for(id: &str, subject: &str) -> AskView {
        AskView {
            ask_id: id.into(),
            tool: "bash".into(),
            summary: "bash · read".into(),
            subject: subject.into(),
            reason: Some("policy rule 2: shell".into()),
            decision: None,
        }
    }

    #[test]
    fn an_asked_or_blocked_row_names_the_command_everywhere_not_the_shape() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = full(true);
        s.apply(PaneEvent::ToolStarted(view("c1", "bash", "bash · read")));
        s.apply(PaneEvent::Ask(ask_for("a1", "bash · ls -la")));
        // Asking: the row, the drawer's inbox and the timeline say `ls -la`.
        let r = rows(&draw(&s, 120, 40));
        let (_, l) = row_with(&r, "bash  ls -la");
        assert!(l.contains("waiting · y/n"), "{l}");
        assert!(!r.iter().any(|l| l.contains("bash · read")), "{r:#?}");
        s.open_drawer();
        let d: Vec<String> = crate::full::drawer_lines(&s, 70, 60, Pal(false))
            .0
            .iter()
            .map(|l| l.spans.iter().map(|x| x.content.as_ref()).collect())
            .collect();
        // Each drawer row ends in its `HH:MM`.
        let words = |l: &String| {
            l.trim_end()
                .trim_end_matches(|c: char| c.is_ascii_digit() || c == ':')
                .trim_end()
                .to_string()
        };
        assert!(d.iter().any(|l| words(l) == "  bash · ls -la"), "{d:#?}");
        // Denied: the blocked row keeps the command; expanded, the shape
        // is a fact under it.
        s.answered("a1", false);
        s.apply(PaneEvent::ToolFinished {
            call: view("c1", "bash", "bash · read"),
            summary: "blocked by user: denied".into(),
            verdict: "blocked".into(),
        });
        s.drawer = false;
        let r = rows(&draw(&s, 120, 40));
        let (_, row) = row_with(&r, "bash  ls -la");
        assert!(row.contains("blocked · refused by you"), "{row:?}");
        assert!(!r.iter().any(|l| l.contains("blocked by")), "{r:#?}");
        let Some(Item::Tool(t)) = s.items.iter().find(|i| matches!(i, Item::Tool(_))) else {
            panic!()
        };
        assert_eq!(tool_subject(t).0, "ls -la");
        // One wording: the drawer's TOOL CALLS says it too; the reason
        // stays in the expanded row under it.
        let d: Vec<String> = crate::full::drawer_lines(&s, 70, 60, Pal(false))
            .0
            .iter()
            .map(|l| l.spans.iter().map(|x| x.content.as_ref()).collect())
            .collect();
        assert!(
            d.iter()
                .any(|l| words(l) == "  ✗ bash · ls -la · blocked · you"),
            "{d:#?}"
        );
        assert!(
            expanded_lines(t)
                .iter()
                .any(|l| l == "blocked by user: denied"),
            "{:?}",
            expanded_lines(t)
        );
        assert!(
            expanded_lines(t)[0].contains("shape read"),
            "{:?}",
            expanded_lines(t)
        );
        assert_eq!(
            crate::full::resolved_line(&s, &s.resolved[0]),
            "bash · ls -la · asked → blocked · you"
        );
        // The timeline's expanded step says the command too.
        let tl = s.timeline.last().unwrap();
        let (l, _) = crate::timeline::lines(
            &crate::timeline::View {
                tl,
                now: s.now(),
                selected: None,
                expanded: &[0],
                browsing: None,
            },
            100,
            crate::timeline::Look {
                pal: Pal(false),
                glyphs: true,
                enforced: true,
            },
        );
        let text: Vec<String> = l
            .iter()
            .map(|l| l.spans.iter().map(|x| x.content.as_ref()).collect())
            .collect();
        assert!(
            text.iter().any(|l| l.contains("bash · ls -la · blocked")),
            "{text:#?}"
        );
    }

    #[test]
    fn a_row_the_gate_blocked_without_an_ask_names_the_command_not_the_shape() {
        // Enforce mode, a deny rule: no ask, the call never ran. The row,
        // the expanded facts and the timeline still say `rm -rf build`.
        let mut s = full(true);
        let named = ToolCallView {
            result: None,
            subject: "bash · rm -rf build".into(),
            ..view("c1", "bash", "bash · delete")
        };
        s.apply(PaneEvent::ToolStarted(named.clone()));
        s.apply(PaneEvent::ToolFinished {
            call: named,
            summary: "blocked by policy rule 2: deletes".into(),
            verdict: "blocked".into(),
        });
        let r = rows(&draw(&s, 120, 40));
        let (_, row) = row_with(&r, "bash  rm -rf build");
        assert!(row.contains("blocked"), "{row:?}");
        assert!(!r.iter().any(|l| l.contains("bash · delete ·")), "{r:#?}");
        let Some(Item::Tool(t)) = s.items.iter().find(|i| matches!(i, Item::Tool(_))) else {
            panic!()
        };
        assert_eq!(tool_subject(t).0, "rm -rf build");
        assert!(
            expanded_lines(t)[0].contains("shape delete"),
            "{:?}",
            expanded_lines(t)
        );
        assert_eq!(calls_text(&s), "1 checked · 1 blocked");
        let tl = s.timeline.last().unwrap();
        let (l, _) = crate::timeline::lines(
            &crate::timeline::View {
                tl,
                now: s.now(),
                selected: None,
                expanded: &[0],
                browsing: None,
            },
            100,
            crate::timeline::Look {
                pal: Pal(false),
                glyphs: true,
                enforced: true,
            },
        );
        let text: Vec<String> = l
            .iter()
            .map(|l| l.spans.iter().map(|x| x.content.as_ref()).collect())
            .collect();
        assert!(
            text.iter()
                .any(|l| l.contains("bash · rm -rf build · blocked")),
            "{text:#?}"
        );
        // An allowed call keeps its rows as they were: the subject is not
        // used where the shape and the outcome already name it.
        let mut s = full(false);
        s.apply(PaneEvent::ToolStarted(ToolCallView {
            result: None,
            subject: "read · src/lib.rs".into(),
            ..view("c2", "read", "src/lib.rs")
        }));
        s.apply(PaneEvent::ToolFinished {
            call: ToolCallView {
                result: None,
                subject: "read · src/lib.rs".into(),
                ..view("c2", "read", "src/lib.rs")
            },
            summary: "read src/lib.rs → 12 lines".into(),
            verdict: "allow".into(),
        });
        let Some(Item::Tool(t)) = s.items.iter().find(|i| matches!(i, Item::Tool(_))) else {
            panic!()
        };
        assert!(t.subject.is_empty());
    }

    #[test]
    fn every_call_that_reached_the_gate_counts_once_on_every_screen() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        // Observed: an errored call counts; the drawer's heading agrees.
        let mut s = full(false);
        for (id, v) in [
            ("a", "allow"),
            ("b", "allow"),
            ("c", "allow"),
            ("d", "allow"),
        ] {
            call(&mut s, id, "read", "x.rs", v);
        }
        call(&mut s, "e", "read", "y.rs", "error");
        assert_eq!(calls_text(&s), "5 recorded");
        assert!(crate::full::status_facts_text(&s, 200).starts_with("5 recorded"));
        let d: Vec<String> = crate::full::drawer_lines(&s, 70, 60, Pal(false))
            .0
            .iter()
            .map(|l| l.spans.iter().map(|x| x.content.as_ref()).collect())
            .collect();
        assert!(
            d.iter().any(|l| l.starts_with("▾ Tool Calls (5)")),
            "{d:#?}"
        );
        // Enforced: an ask interrupted before an answer is checked, never
        // blocked (`not run · interrupted`), as the column, the exit line
        // and `govrun agents` say; a call after it that never reached the
        // gate is not counted.
        let mut s = full(true);
        s.apply(PaneEvent::ToolStarted(view("c1", "bash", "bash · read")));
        s.apply(PaneEvent::Ask(ask_for("a1", "bash · ls")));
        for id in ["c1", "c2"] {
            s.apply(PaneEvent::ToolFinished {
                call: view(id, "bash", "{\"command\":\"ls\"}"),
                summary: "not run: interrupted".into(),
                verdict: "not run".into(),
            });
        }
        s.apply(PaneEvent::TurnDone {
            stop: "interrupted".into(),
            totals: Totals::default(),
        });
        assert_eq!(calls_text(&s), "1 checked · 0 blocked");
        assert_eq!(checked_calls(&s), 1);
        // The status line names a block only when one happened.
        assert!(crate::full::status_facts_text(&s, 200).starts_with("1 checked · context"));
        let exit = crate::exit_line(&s, "repo", "a1b2c3d4-5555", crate::Finish::Interrupted);
        assert!(exit.contains(" · 1 checked · 0 blocked"), "{exit}");
        let d: Vec<String> = crate::full::drawer_lines(&s, 70, 60, Pal(false))
            .0
            .iter()
            .map(|l| l.spans.iter().map(|x| x.content.as_ref()).collect())
            .collect();
        assert!(
            d.iter().any(|l| l.starts_with("1 checked · 0 blocked")),
            "{d:#?}"
        );
        assert!(
            d.iter()
                .any(|l| l.starts_with("▸ Tool Calls (1 · 1 not run)")
                    || l.starts_with("▾ Tool Calls (1 · 1 not run)")),
            "{d:#?}"
        );
    }

    fn tool_rows(s: &PaneState) -> Vec<usize> {
        (0..s.items.len())
            .filter(|&n| matches!(s.items.get(n), Some(Item::Tool(_))))
            .collect()
    }

    fn spans_text(l: &Line<'_>) -> String {
        l.spans.iter().map(|x| x.content.as_ref()).collect()
    }

    #[test]
    fn an_mcp_call_reads_mcp_server_tool_on_every_screen() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mcp = "mcp__github__create_issue";
        let mut s = full(false);
        // While it runs: the state word and the live step.
        s.apply(PaneEvent::ToolStarted(view(
            "m0",
            mcp,
            "github.create_issue",
        )));
        assert_eq!(s.state_word, "running mcp github · create_issue");
        assert_eq!(
            live(&s),
            (Step::Act, "running mcp github · create_issue".into(), false)
        );
        s.apply(PaneEvent::ToolFinished {
            call: view("m0", mcp, "github.create_issue"),
            summary: "github.create_issue · 12 bytes".into(),
            verdict: "allow".into(),
        });
        call(&mut s, "b", "bash", "bash · ls", "allow");
        call(&mut s, "m1", mcp, "github.create_issue", "allow");
        call(
            &mut s,
            "m2",
            "mcp__github__delete_repo",
            "github.delete_repo",
            "allow",
        );
        // The governance row: the label, no repeated `server.tool`.
        let idx = tool_rows(&s);
        let Some(Item::Tool(r)) = s.items.get(idx[0]) else {
            panic!("no row");
        };
        let t = spans_text(&tool_line(r, false, false, 120, Pal(false)));
        assert!(t.contains(" mcp github · create_issue · recorded"), "{t:?}");
        assert!(
            !t.contains("mcp__") && !t.contains("github.create_issue"),
            "{t:?}"
        );
        // The rows transcript.
        let r = rows(&draw(&s, 120, 40));
        assert!(
            r.iter().any(|l| l.contains("mcp github · create_issue")),
            "{r:#?}"
        );
        assert!(
            !r.iter()
                .any(|l| l.contains("mcp__") || l.contains("github.create_issue")),
            "{r:#?}"
        );
        // A fold groups per server and tool.
        let fold = spans_text(&fold_line(&s, &idx, false, false, 200, Pal(false)));
        assert!(
            fold.contains("mcp github · create_issue ×2")
                && fold.contains("mcp github · delete_repo ×1")
                && fold.contains("bash ×1"),
            "{fold:?}"
        );
        // The header counts the external calls among the recorded ones.
        let d: Vec<String> = crate::full::drawer_lines(&s, 70, 60, Pal(false))
            .0
            .iter()
            .map(spans_text)
            .collect();
        assert!(
            d.iter()
                .any(|l| l.starts_with("▾ Tool Calls (4 · 3 external)")
                    || l.starts_with("▸ Tool Calls (4 · 3 external)")),
            "{d:#?}"
        );
    }

    #[test]
    fn an_mcp_label_keeps_the_tool_and_lets_the_server_give_way() {
        govrun_tui::glyphs::force(Some(false));
        assert_eq!(tool_label("bash"), "bash");
        assert_eq!(
            tool_label("mcp__github__create_issue"),
            "mcp github · create_issue"
        );
        assert_eq!(
            tool_label("explore-1 · mcp__github__create_issue"),
            "explore-1 · mcp github · create_issue"
        );
        let long = "mcp__github-enterprise-server__create_issue";
        assert_eq!(
            fit_label(long, 80),
            "mcp github-enterprise-server · create_issue"
        );
        assert_eq!(fit_label(long, 26), "mcp github… · create_issue");
        assert_eq!(fit_label(long, 20), "mcp … · create_issue");
        assert_eq!(fit_label(long, 14), "mcp … · creat…");
        for w in 1..50 {
            assert!(fit_label(long, w).width() <= w, "{w}");
        }
    }

    #[test]
    fn an_mcp_name_is_escaped_in_its_label() {
        govrun_tui::glyphs::force(Some(false));
        let evil = "mcp__ev\u{202e}il\u{200b}__q\u{1b}[2J";
        let mut s = full(false);
        call(&mut s, "x", evil, "", "allow");
        let idx = tool_rows(&s);
        let Some(Item::Tool(r)) = s.items.get(idx[0]) else {
            panic!("no row");
        };
        for t in [
            tool_label(evil),
            spans_text(&tool_line(r, false, false, 120, Pal(false))),
        ] {
            assert!(
                t.contains("mcp ev\u{FFFD}il[U+200B] · q\u{FFFD}[2J"),
                "{t:?}"
            );
            assert!(
                !t.contains('\u{202e}') && !t.contains('\u{200b}') && !t.contains('\u{1b}'),
                "{t:?}"
            );
        }
    }

    #[test]
    fn an_mcp_ask_names_the_server_and_the_tool() {
        let a = AskView {
            ask_id: "a1".into(),
            tool: "mcp__github__delete_repo".into(),
            summary: "github.delete_repo".into(),
            subject: "mcp__github__delete_repo · ".into(),
            reason: Some("policy: ask".into()),
            decision: None,
        };
        for w in [200u16, 60] {
            let t = spans_text(&approval_line(&a, w, false, Pal(false)));
            assert!(t.contains("mcp github · delete_repo"), "{w}: {t:?}");
            assert!(
                !t.contains("mcp__")
                    && !t.contains("github.delete_repo")
                    && !t.contains("·  ·")
                    && !t.contains("· ·"),
                "{w}: {t:?}"
            );
        }
    }

    fn mcp_ask(tool: &str, reason: Option<&str>) -> AskView {
        let base = tool.rsplit(" · ").next().unwrap_or(tool);
        let (server, name) = govrun_core::ext::mcp_tool_parts(base).unwrap();
        AskView {
            ask_id: "a1".into(),
            tool: tool.into(),
            summary: format!("{server}.{name}"),
            subject: format!("{base} · "),
            reason: reason.map(str::to_string),
            decision: None,
        }
    }

    #[test]
    fn a_subagent_mcp_ask_reads_its_owner_and_label_everywhere() {
        let tool = "explore-1 · mcp__github__delete_repo";
        let a = mcp_ask(tool, Some("policy: ask"));
        let clean = |t: &str| {
            !t.contains("mcp__") && !t.contains("github.delete_repo") && !t.contains("· ·")
        };
        // The ask card, wide and compact.
        for w in [200u16, 80] {
            let t = spans_text(&approval_line(&a, w, false, Pal(false)));
            assert!(
                t.contains("explore-1 · mcp github · delete_repo · policy: ask"),
                "{w}: {t:?}"
            );
            assert!(clean(&t), "{w}: {t:?}");
        }
        // The drawer's inbox row and its answered line.
        assert_eq!(
            crate::full::ask_row(&a),
            "explore-1 · mcp github · delete_repo"
        );
        let s = full(false);
        let r = Resolved {
            tool: tool.into(),
            summary: "mcp__github__delete_repo · ".into(),
            call: None,
            allowed: true,
            scored: false,
            rule: None,
        };
        assert_eq!(
            crate::full::resolved_line(&s, &r),
            "explore-1 · mcp github · delete_repo · asked → allowed by you"
        );
        // The live step while it waits.
        let mut s = full(false);
        s.apply(PaneEvent::Ask(a.clone()));
        let (_, detail, _) = live(&s);
        assert_eq!(
            detail,
            "ask · explore-1 · mcp github · delete_repo · policy: ask"
        );
        assert_eq!(s.thinking_tail().0, detail);
    }

    #[test]
    fn a_subagent_mcp_row_does_not_repeat_its_model_facing_name() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = full(false);
        call(
            &mut s,
            "x",
            "explore-1 · mcp__github__x",
            "github.x",
            "allow",
        );
        let n = tool_rows(&s)[0];
        if let Some(Item::Tool(r)) = s.items.get_mut(n) {
            r.subject = "mcp__github__x · ".into();
        }
        let Some(Item::Tool(r)) = s.items.get(n) else {
            panic!("no row");
        };
        let t = spans_text(&tool_line(r, false, false, 120, Pal(false)));
        assert!(
            t.contains(" explore-1 · mcp github · x · recorded"),
            "{t:?}"
        );
        assert!(!t.contains("mcp__github__x"), "{t:?}");
    }

    #[test]
    fn the_ask_line_keeps_its_reason_and_the_row_keeps_its_call() {
        govrun_tui::glyphs::force(Some(false));
        let tool = "mcp__playwright-enterprise__browser_evaluate_script";
        let a = mcp_ask(tool, Some("policy: ask"));
        for w in [40usize, 60, 80] {
            // The live ask line.
            let mut s = full(false);
            s.apply(PaneEvent::ToolStarted(view(
                "c1",
                tool,
                "playwright-enterprise.browser_evaluate_script",
            )));
            s.apply(PaneEvent::Ask(a.clone()));
            let r = rows(&draw(&s, w as u16, 30));
            assert!(r.iter().all(|l| l.width() <= w), "{w}: {r:#?}");
            assert!(
                r.iter()
                    .any(|l| l.contains("ask · mcp ") && l.contains("policy: ask")),
                "{w}: {r:#?}"
            );
            assert!(!r.iter().any(|l| l.contains("mcp__")), "{w}: {r:#?}");
            // The ask card's compact form: the keys, then the call. The
            // reason is on the live line above, so the call wins the row.
            let t = spans_text(&approval_line(&a, w as u16, false, Pal(false)));
            assert!(t.width() <= w, "{w}: {t:?}");
            assert!(
                t.contains("y allow · n deny") && t.contains("browser_ev"),
                "{w}: {t:?}"
            );
            if w >= 80 {
                assert!(t.contains("browser_evaluate_script"), "{w}: {t:?}");
            }
        }
    }

    #[test]
    fn the_compact_ask_row_names_the_call_before_the_reason() {
        // Room for all three: the reason shows.
        assert_eq!(
            ask_row_text("bash", "echo built", "shell asks", 40),
            "bash · echo built · shell asks"
        );
        // Not enough room: the call stays whole, the reason goes (the
        // live line above the row still carries it).
        assert_eq!(
            ask_row_text("bash", "echo built", "shell asks", 20),
            "bash · echo built"
        );
        // Tighter still: the call is cut, never swapped for the reason.
        let t = ask_row_text("bash", "echo built", "shell asks", 12);
        assert!(t.starts_with("bash · echo"), "{t:?}");
        assert!(!t.contains("shell"), "{t:?}");
    }

    #[test]
    fn the_quiet_live_row_names_a_running_tool() {
        govrun_tui::glyphs::force(Some(false));
        let row = |tool: &str, summary: &str| ToolRow {
            call_id: "c1".into(),
            tool: tool.into(),
            summary: summary.into(),
            verdict: None,
            outcome: String::new(),
            expanded: false,
            bytes: 0,
            subject: String::new(),
            asked: false,
            scored: false,
            waiting: false,
            started: None,
            took: None,
            change: None,
            image: false,
        };
        // A built-in tool reads as it always did, separator and all.
        assert_eq!(quiet_detail(&row("bash", "")), "bash · ");
        assert_eq!(quiet_detail(&row("bash", "bash · ls")), "bash · ls");
        let mcp = "mcp__github__create_issue";
        assert_eq!(
            quiet_detail(&row(mcp, "github.create_issue")),
            "mcp github · create_issue"
        );
        assert_eq!(
            quiet_detail(&row(mcp, "github.create_issue · #42")),
            "mcp github · create_issue · #42"
        );
        // On screen, in the quiet transcript.
        let mut s = full(false);
        s.transcript_rows = false;
        s.apply(PaneEvent::ToolStarted(view(
            "c1",
            mcp,
            "github.create_issue · #42",
        )));
        let r = rows(&draw(&s, 120, 30));
        assert!(
            r.iter()
                .any(|l| l.contains("mcp github · create_issue · #42")),
            "{r:#?}"
        );
    }

    #[test]
    fn a_long_mcp_tool_is_whole_on_a_wide_rows_transcript() {
        govrun_tui::glyphs::force(Some(false));
        let long = "mcp__github-enterprise-server__create_pull_request_review_comment";
        let mut s = full(false);
        call(
            &mut s,
            "a",
            long,
            "github-enterprise-server.create_pull_request_review_comment",
            "allow",
        );
        call(
            &mut s,
            "b",
            "bash",
            "bash · cargo test --workspace --all-targets --locked --no-fail-fast",
            "allow",
        );
        let r = rows(&draw(&s, 120, 40));
        assert!(
            r.iter()
                .any(|l| l.contains("mcp ") && l.contains("create_pull_request_review_comment")),
            "{r:#?}"
        );
        assert!(r.iter().all(|l| l.width() <= 120), "{r:#?}");
    }

    #[test]
    fn the_gate_word_is_the_one_word_on_the_row_the_timeline_and_the_drawer() {
        let mut s = full(false);
        call(&mut s, "a", "bash", "rm -rf build", "would deny");
        call(&mut s, "b", "bash", "curl x", "would ask");
        let r = rows(&draw(&s, 120, 40));
        let (_, l) = row_with(&r, "bash  rm -rf build");
        assert!(l.contains("would block"), "{l}");
        let (_, l) = row_with(&r, "bash  curl x");
        assert!(l.contains("would ask"), "{l}");
        assert!(!r.iter().any(|l| l.contains("would deny")), "{r:#?}");
        let tl = s.timeline.last().unwrap();
        let facts = crate::timeline::facts(tl, s.now(), false, None);
        assert!(facts.ends_with("1 would block · 1 would ask"), "{facts}");
        let d: Vec<String> = crate::full::drawer_lines(&s, 90, 60, Pal(false))
            .0
            .iter()
            .map(|l| l.spans.iter().map(|x| x.content.as_ref()).collect())
            .collect();
        assert!(
            d.iter().any(|l| l.contains("rm -rf build · would block")),
            "{d:#?}"
        );
        assert!(d.iter().any(|l| l.contains("curl x · would ask")), "{d:#?}");
    }

    #[test]
    fn a_small_context_reads_in_tokens_and_only_a_larger_estimate_shows_over_a_measure() {
        let mut s = full(false);
        s.info.window = 1_000_000;
        let status = |tokens: u64, estimated: bool| StatusLine {
            turn: 1,
            model: "claude-sonnet-5".into(),
            context_tokens: tokens,
            context_estimated: estimated,
            ..StatusLine::default()
        };
        s.apply(PaneEvent::Status(status(336, false)));
        assert_eq!(s.context_reading().unwrap().0, "336 tokens of 1M");
        assert!(crate::full::status_line_text(&s, 200).contains("0% of 1M"));
        assert_eq!(tokens_text(999), "999 tokens");
        assert_eq!(tokens_text(0), "0");
        assert_eq!(context_tokens(0, 1_000_000), "0 tokens of 1M");
        assert_eq!(context_tokens(260, 1_000_000), "260 tokens of 1M");
        assert_eq!(context_tokens(82_000, 200_000), "82k of 200k");
        assert_eq!(tokens_text(82_000), "82k");
        // The next call's in-flight estimate shows over the measure while
        // it runs (never below it: a smaller estimate is ignored), and the
        // call's own measurement replaces it.
        s.apply(PaneEvent::Status(status(4_000, true)));
        assert_eq!(s.context_reading().unwrap().0, "~4k of 1M");
        s.apply(PaneEvent::Status(status(1_200, false)));
        assert_eq!(s.context_reading().unwrap().0, "1k of 1M");
        s.apply(PaneEvent::Status(status(900, true)));
        assert_eq!(s.context_reading().unwrap().0, "1k of 1M");
    }

    // ---- steering ----

    fn type_line(s: &mut PaneState, t: &str) -> PaneAction {
        s.input = t.to_string();
        s.on_key(key(KeyCode::Enter))
    }

    fn shown(s: &PaneState) -> Vec<String> {
        s.transcript(80).iter().map(|l| l.to_string()).collect()
    }

    #[test]
    fn enter_while_running_queues_the_line_clears_the_input_and_tags_it() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(false, true));
        s.begin_turn("fix the tests");
        assert_eq!(type_line(&mut s, "also run clippy"), PaneAction::None);
        assert!(s.input.is_empty());
        assert_eq!(s.steer.len(), 1);
        assert_eq!(s.queued, vec!["also run clippy".to_string()]);
        assert_eq!(s.hint.as_deref(), Some(STEER_HINT));
        let t = shown(&s);
        assert!(
            t.iter()
                .any(|l| l.starts_with("› also run clippy") && l.ends_with("queued")),
            "{t:#?}"
        );
        // A slash command still runs as before.
        assert_eq!(
            type_line(&mut s, "/cost"),
            PaneAction::Slash("/cost".into())
        );
        assert_eq!(s.steer.len(), 1);
    }

    #[test]
    fn the_ninth_queued_line_is_refused_with_a_hint() {
        let mut s = PaneState::new(info(false, true));
        s.begin_turn("go");
        for i in 0..govrun_agent::STEER_MAX {
            type_line(&mut s, &format!("line {i}"));
        }
        assert_eq!(s.steer.len(), 8);
        type_line(&mut s, "one more");
        assert_eq!(s.steer.len(), 8);
        assert_eq!(s.input, "one more", "kept to send later");
        assert!(
            s.hint.as_deref().unwrap().contains("8 lines queued"),
            "{:?}",
            s.hint
        );
    }

    #[test]
    fn esc_on_an_empty_input_takes_the_last_queued_line_back() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(false, true));
        s.begin_turn("go");
        type_line(&mut s, "first");
        type_line(&mut s, "second");
        s.on_key(key(KeyCode::Esc));
        assert_eq!(s.steer.take_all(), vec!["first".to_string()]);
        assert_eq!(s.queued, vec!["first".to_string()]);
        let t = shown(&s);
        assert!(
            t.iter()
                .any(|l| l.starts_with("› second") && l.ends_with("dropped")),
            "{t:#?}"
        );
    }

    #[test]
    fn the_queued_tag_goes_when_the_turn_takes_the_line() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(false, true));
        s.begin_turn("go");
        type_line(&mut s, "and the docs");
        // The loop drains the queue, then says so.
        assert_eq!(s.steer.take_all().len(), 1);
        s.apply(PaneEvent::Steered("and the docs".into()));
        assert!(s.queued.is_empty());
        let t = shown(&s);
        assert!(t.iter().any(|l| l.trim_end() == "› and the docs"), "{t:#?}");
        assert!(!t.iter().any(|l| l.contains("queued")), "{t:#?}");
    }

    #[test]
    fn a_turn_ending_with_lines_queued_hands_them_on_and_a_stop_gives_them_back() {
        let mut s = PaneState::new(info(false, true));
        s.begin_turn("go");
        type_line(&mut s, "next one");
        s.apply(PaneEvent::TurnDone {
            stop: "end_turn".into(),
            totals: s.totals.clone(),
        });
        assert_eq!(s.steer_turn.as_deref(), Some("next one"));
        assert!(s.steer.is_empty() && s.queued.is_empty());
        // Stopped by you: back in the input, no new turn.
        let mut s = PaneState::new(info(false, true));
        s.begin_turn("go");
        type_line(&mut s, "keep me");
        s.apply(PaneEvent::TurnDone {
            stop: "interrupted".into(),
            totals: s.totals.clone(),
        });
        assert!(s.steer_turn.is_none());
        assert_eq!(s.input, "keep me");
    }

    // ---- review fixes ----

    #[test]
    fn a_stop_puts_queued_lines_in_front_of_a_half_typed_one() {
        let mut s = PaneState::new(info(false, true));
        s.begin_turn("go");
        type_line(&mut s, "first");
        type_line(&mut s, "second");
        s.input = "thi".into();
        s.apply(PaneEvent::TurnDone {
            stop: "interrupted".into(),
            totals: s.totals.clone(),
        });
        assert_eq!(s.input, "first\nsecond\nthi");
        assert!(
            s.hint.as_deref().unwrap().contains("before your text"),
            "{:?}",
            s.hint
        );
        assert!(s.steer.is_empty() && s.queued.is_empty());
    }

    #[test]
    fn a_reader_scrolled_up_stays_put_when_a_call_starts() {
        let mut s = PaneState::new(info(false, true));
        s.begin_turn("go");
        for k in 0..50 {
            s.apply(PaneEvent::Text(format!("line {k}\n")));
        }
        let _ = rows(&draw(&s, 80, 24));
        s.on_key(key(KeyCode::PageUp));
        assert_eq!(s.scroll, 10);
        s.apply(PaneEvent::ToolStarted(view("c1", "write", "q.py")));
        assert_eq!(s.scroll, 10, "the reader keeps the place");
    }

    #[test]
    fn a_reader_scrolled_up_keeps_the_same_text_as_wrapped_rows_arrive() {
        let mut s = PaneState::new(info(false, true));
        // The rows inline (the quiet transcript draws none).
        s.transcript_rows = true;
        s.begin_turn("go");
        for k in 0..60 {
            s.apply(PaneEvent::Text(format!("line {k}\n")));
        }
        let _ = rows(&draw(&s, 80, 24));
        s.on_key(key(KeyCode::PageUp));
        let before = rows(&draw(&s, 80, 24));
        let at = |r: &[String], t: &str| r.iter().position(|l| l.contains(t));
        let marker = before
            .iter()
            .find_map(|l| l.split_whitespace().skip_while(|w| *w != "line").nth(1))
            .map(|n| format!("line {n}"))
            .expect("a line on screen");
        let y = at(&before, &marker);
        // Two tool rows arrive, one long enough to wrap.
        let long = "x".repeat(150);
        s.apply(PaneEvent::ToolStarted(view("c1", "read", &long)));
        s.apply(PaneEvent::ToolStarted(view("c2", "read", "b.rs")));
        let after = rows(&draw(&s, 80, 24));
        assert_eq!(at(&after, &marker), y, "{before:#?}\n{after:#?}");
        assert!(s.scroll_offset() > 10);
        // A key folds the arrived rows in; PageDown moves from there.
        s.on_key(key(KeyCode::PageDown));
        assert_eq!(s.scroll_grown.get(), 0);
        // At the bottom it keeps following.
        let mut f = PaneState::new(info(false, true));
        f.begin_turn("go");
        for k in 0..60 {
            f.apply(PaneEvent::Text(format!("line {k}\n")));
        }
        let _ = rows(&draw(&f, 80, 24));
        f.apply(PaneEvent::ToolStarted(view("c1", "read", "a.rs")));
        let _ = rows(&draw(&f, 80, 24));
        assert_eq!(f.scroll_offset(), 0);
    }

    #[test]
    fn a_steered_line_with_no_queued_match_removes_nothing() {
        let mut s = PaneState::new(info(false, true));
        s.begin_turn("go");
        type_line(&mut s, "mine");
        s.apply(PaneEvent::Steered("someone else".into()));
        assert_eq!(s.queued, vec!["mine".to_string()]);
    }

    #[test]
    fn a_limit_wait_takes_the_thinking_line_and_esc_stops_it() {
        let line = "waiting for the limit to reset · resumes at 14:05 · Esc stops waiting";
        let mut s = PaneState::new(info(false, true));
        s.begin_turn("go");
        s.apply(PaneEvent::CallStarted);
        s.apply(PaneEvent::LimitWait(Some(line.into())));
        assert_eq!(s.thinking_tail().0, line);
        assert_eq!(s.wait_word(), line);
        let l = s.live_step(true).unwrap();
        assert_eq!(l.detail, line);
        // Once as a notice, then only on the live line; never
        // in the transcript.
        s.apply(PaneEvent::LimitWait(Some(line.into())));
        let noted = s.notices.iter().filter(|n| n.text == line).count();
        assert_eq!(noted, 1);
        assert!(
            !s.items
                .iter()
                .any(|i| matches!(i, Item::Note(NoteKind::Budget, t) if t == line))
        );
        assert_eq!(s.on_key(key(KeyCode::Esc)), PaneAction::Cancel);
        s.apply(PaneEvent::LimitWait(None));
        assert_eq!(s.thinking_tail().0, "thinking");
        assert_ne!(s.on_key(key(KeyCode::Esc)), PaneAction::Cancel);
        // A child waiting shows as a count for the governance drawer.
        s.apply(PaneEvent::ChildLimitWait {
            child: "explore-1".into(),
            waiting: true,
        });
        assert_eq!(s.children_waiting.len(), 1);
        s.apply(PaneEvent::ChildLimitWait {
            child: "explore-1".into(),
            waiting: false,
        });
        assert!(s.children_waiting.is_empty());
    }

    #[test]
    fn a_pending_ask_shows_in_the_tail_without_a_model_call() {
        let mut s = PaneState::new(info(false, true));
        s.begin_turn("go");
        s.apply(PaneEvent::ToolStarted(view("c1", "bash", "rm -rf build")));
        s.apply(PaneEvent::Ask(AskView {
            ask_id: "a1".into(),
            tool: "bash".into(),
            summary: "rm -rf build".into(),
            subject: "bash · rm -rf build".into(),
            reason: None,
            decision: None,
        }));
        assert!(s.call_started.is_none());
        assert_eq!(s.thinking_tail().0, "ask · bash · rm -rf build");
        let r = rows(&draw(&s, 80, 24));
        row_with(&r, "ask · bash · rm -rf build");
    }

    #[test]
    fn reduced_motion_never_ticks_and_an_old_rows_leaves_the_face_alone() {
        let mut s = PaneState::new(info(false, true));
        s.info.animate = true;
        s.reduced_motion = true;
        s.begin_turn("go");
        assert!(s.in_flight() && !s.wants_tick());
        // A verdict-less row from an earlier round (an interrupted turn).
        let mut s = PaneState::new(info(false, true));
        s.begin_turn("go");
        s.apply(PaneEvent::ToolStarted(view("c1", "bash", "sleep 9")));
        s.model_round += 1;
        s.call_started = None;
        assert_ne!(s.warden().0, govrun_mascot::WardenState::Tool);
    }

    // ---- steps, one face per surface, steering surfaces ----

    fn live(s: &PaneState) -> (Step, String, bool) {
        let l = s.live_step(false).expect("a live step");
        (l.step, l.detail, l.ask)
    }

    fn step_text(s: &PaneState, p: Pal) -> String {
        let l = s.live_step(false).unwrap();
        step_line(s, &l, None, p).to_string()
    }

    #[test]
    fn every_pane_state_maps_to_its_step_detail_and_pose() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let t0 = Instant::now();
        let mut s = PaneState::new(info(false, true));
        // Idle: no step, the rest pose.
        assert!(s.live_step(false).is_none());
        assert_eq!(s.warden().0, WardenState::Idle);
        // think: the model call, eyes up and held.
        s.begin_turn_at("go", t0);
        s.now_override = Some(t0 + Duration::from_secs(4));
        let l = s.live_step(false).unwrap();
        assert_eq!((l.step, l.detail.as_str()), (Step::Think, "thinking"));
        assert_eq!(l.elapsed, Some(Duration::from_secs(4)));
        assert_eq!(s.warden().0, WardenState::Waiting);
        // With the tail: the brand facts rotate in, as today.
        s.now_override = Some(t0 + TAIL_EVERY + Duration::from_secs(1));
        let tail = s.live_step(true).unwrap();
        assert_eq!(tail.step, Step::Think);
        assert!(tail.detail.contains("gate:"), "{}", tail.detail);
        s.now_override = None;
        // act: a tool runs, eyes down.
        s.apply(PaneEvent::ToolStarted(view("c1", "bash", "ls")));
        assert_eq!(live(&s), (Step::Act, "running bash · ls".into(), false));
        assert_eq!(s.warden().0, WardenState::Tool);
        // perceive: its result back, not yet sent.
        s.apply(PaneEvent::ToolFinished {
            call: view("c1", "bash", "ls"),
            summary: "ok".into(),
            verdict: "allowed".into(),
        });
        assert_eq!(
            live(&s),
            (Step::Perceive, "reading 1 tool result".into(), false)
        );
        assert_eq!(s.warden().0, WardenState::Sensor);
        s.apply(PaneEvent::ToolStarted(view("c2", "read", "a.rs")));
        s.apply(PaneEvent::ToolFinished {
            call: view("c2", "read", "a.rs"),
            summary: "ok".into(),
            verdict: "allowed".into(),
        });
        assert_eq!(live(&s).1, "reading 2 tool results");
        // act: a file written.
        s.apply(PaneEvent::ToolStarted(view("c3", "edit", "src/x.rs")));
        assert_eq!(live(&s), (Step::Act, "writing src/x.rs".into(), false));
        s.apply(PaneEvent::ToolFinished {
            call: view("c3", "edit", "src/x.rs"),
            summary: "ok".into(),
            verdict: "allowed".into(),
        });
        // perceive: a sensor checks the edit.
        s.apply(PaneEvent::SensorStarted {
            command: "cargo check -p govrun-core".into(),
        });
        let (step, detail, _) = live(&s);
        assert_eq!(step, Step::Perceive);
        assert!(
            detail.starts_with("checking · cargo check -p govrun-core · "),
            "{detail}"
        );
        assert_eq!(s.warden().0, WardenState::Sensor);
        s.sensor = None;
        // perceive: compaction, the brief.
        s.state_word = "compacting".into();
        assert_eq!(
            live(&s),
            (Step::Perceive, "compacting context".into(), false)
        );
        let mut b = PaneState::new(info(false, true));
        b.begin_turn_at("go", t0);
        b.call_started = None;
        assert_eq!(live(&b), (Step::Perceive, "reading brief".into(), false));
        // act: an ask pending, in the warning colour, the ask face.
        s.apply(PaneEvent::Ask(AskView {
            ask_id: "a1".into(),
            tool: "fetch".into(),
            summary: "fetch".into(),
            subject: "api.example.com".into(),
            reason: None,
            decision: None,
        }));
        assert_eq!(live(&s), (Step::Act, "ask · api.example.com".into(), true));
        assert_eq!(s.warden().0, WardenState::Ask);
        // act: a `!command` the user ran.
        let mut r = PaneState::new(info(false, true));
        r.begin_run("ls -la");
        r.apply(PaneEvent::ToolStarted(view("c9", "bash", "ls -la")));
        assert_eq!(
            live(&r),
            (Step::Act, "running ls -la · by you".into(), false)
        );
        // Idle again after the turn: no strip anywhere.
        s.drop_ask("a1");
        s.apply(PaneEvent::TurnDone {
            stop: "end_turn".into(),
            totals: s.totals.clone(),
        });
        assert!(s.live_step(true).is_none());
        let st = crate::full::status_line_text(&s, 116);
        assert!(!st.contains("perceive") && !st.contains("●"), "{st}");
    }

    #[test]
    fn the_wait_line_has_the_dots_and_the_detail_and_the_status_row_never_names_the_steps() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let t0 = Instant::now();
        let mut s = PaneState::new(info(false, true));
        s.begin_turn_at("go", t0);
        s.now_override = Some(t0 + Duration::from_secs(4));
        assert_eq!(step_text(&s, Pal(true)), "●◦·  thinking · 4 s");
        // The status row: the face and the counts; no step words, no dots,
        // no detail, at any width.
        let gutters = 2 * crate::full::GUTTER as usize;
        for cols in [120usize, 99, 83, 79] {
            let st = crate::full::status_line_text(&s, cols - gutters);
            assert!(st.starts_with(" ._.  0 checked"), "{cols}: {st}");
            for gone in ["perceive", "think", "act ", "›", "●", "◦"] {
                assert!(!st.contains(gone), "{cols}: {st}");
            }
        }
        // A tool: the wait line says it; the strip never appears.
        s.apply(PaneEvent::ToolStarted(view("c1", "bash", "ls")));
        assert_eq!(step_text(&s, Pal(true)), "●◦·  running bash · ls");
        let r = rows(&draw(&s, 120, 30));
        assert!(!r.iter().any(|l| l.contains("perceive")), "{r:#?}");
    }

    #[test]
    fn the_wait_line_carries_the_dots_and_never_the_face() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let t0 = Instant::now();
        let mut s = PaneState::new(info(false, true));
        s.begin_turn_at("go", t0);
        s.now_override = Some(t0 + Duration::from_secs(4));
        let t = shown(&s);
        let last = t.last().unwrap();
        assert!(last.starts_with("●◦·  thinking"), "{last:?}");
        assert!(!last.contains("perceive"), "{last:?}");
        assert!(!last.contains("._."), "{last:?}");
        let face = govrun_mascot::strip(WardenState::Waiting, 0, govrun_mascot::ColorMode::None);
        // The status row heads with the face in every state; idle too.
        let st = crate::full::status_line_text(&s, 116);
        assert!(st.starts_with(&face.rows[0]), "{st}");
        let idle = PaneState::new(info(false, true));
        assert!(crate::full::status_line_text(&idle, 116).starts_with(" o_o  "));
    }

    #[test]
    fn idle_ticks_only_for_the_blink_and_never_with_reduced_motion() {
        // Idle blinks once every six seconds: the blink tick itself, else 0.
        let mut s = PaneState::new(info(false, true));
        s.info.animate = true;
        s.reduced_motion = false;
        let blink = govrun_mascot::BLINK_EVERY - 1;
        assert_eq!(s.idle_tick(0), 0);
        assert_eq!(s.idle_tick(blink - 1), 0);
        assert_eq!(s.idle_tick(blink), blink);
        assert_eq!(s.idle_tick(blink + 1), 0);
        assert_eq!(
            s.idle_tick(blink + govrun_mascot::BLINK_EVERY),
            blink + govrun_mascot::BLINK_EVERY
        );
        s.wait_tick = blink;
        let frame = crate::full::status_line_text(&s, 116);
        assert!(frame.starts_with(" -_- "), "the blink: {frame}");
        s.reduced_motion = true;
        assert_eq!(s.idle_tick(blink), 0);
        s.reduced_motion = false;
        s.info.animate = false;
        assert_eq!(s.idle_tick(blink), 0);
    }

    #[test]
    fn the_running_placeholder_says_how_to_steer() {
        let mut s = PaneState::new(info(false, true));
        s.begin_turn("go");
        assert_eq!(
            crate::full::running_placeholder(&s),
            "Enter queues the next message · Ctrl-C stops"
        );
        let r = rows(&draw(&s, 120, 30));
        row_with(&r, "Enter queues the next message · Ctrl-C stops");
    }

    #[test]
    fn the_steer_hint_clears_when_the_line_goes_in_and_at_turn_end() {
        let mut s = PaneState::new(info(false, true));
        s.begin_turn("go");
        type_line(&mut s, "and the docs");
        assert_eq!(s.hint.as_deref(), Some(STEER_HINT));
        s.apply(PaneEvent::Steered("and the docs".into()));
        assert_eq!(s.hint, None, "taken by the turn");
        // Ended before it was taken: cleared at the turn end too.
        for end in 0..3 {
            let mut s = PaneState::new(info(false, true));
            s.begin_turn("go");
            s.hint = Some(STEER_HINT.to_string());
            match end {
                0 => s.apply(PaneEvent::TurnDone {
                    stop: "end_turn".into(),
                    totals: s.totals.clone(),
                }),
                1 => s.apply(PaneEvent::RunDone {
                    totals: s.totals.clone(),
                }),
                _ => s.apply(PaneEvent::Fatal("boom".into())),
            }
            assert_ne!(s.hint.as_deref(), Some(STEER_HINT), "end {end}");
        }
        // Another hint stays.
        let mut s = PaneState::new(info(false, true));
        s.begin_turn("go");
        s.hint = Some("something else".into());
        s.apply(PaneEvent::TurnDone {
            stop: "end_turn".into(),
            totals: s.totals.clone(),
        });
        assert_eq!(s.hint.as_deref(), Some("something else"));
    }

    #[test]
    fn the_dots_slow_to_two_hertz_while_an_ask_waits() {
        let mut s = PaneState::new(info(false, true));
        s.begin_turn("go");
        assert_eq!(s.live_tick(7), 7);
        s.apply(PaneEvent::Ask(AskView {
            ask_id: "a1".into(),
            tool: "bash".into(),
            summary: "ls".into(),
            subject: "bash · ls".into(),
            reason: None,
            decision: None,
        }));
        let ticks: Vec<u32> = (0..13).map(|t| s.live_tick(t)).collect();
        assert_eq!(ticks, [0, 0, 0, 0, 0, 0, 6, 6, 6, 6, 6, 6, 12]);
    }

    #[test]
    fn a_tool_name_with_control_bytes_never_reaches_the_state_word() {
        let mut s = PaneState::new(info(false, true));
        s.begin_turn("go");
        s.apply(PaneEvent::ToolStarted(view("c1", "ba\u{1b}[2Jsh", "ls")));
        assert!(s.state_word.starts_with("running "), "{}", s.state_word);
        assert!(!s.state_word.contains('\u{1b}'), "{:?}", s.state_word);
    }

    #[test]
    fn enter_with_text_while_an_ask_is_open_queues_and_never_answers() {
        let mut s = PaneState::new(info(false, true));
        s.begin_turn("go");
        s.apply(PaneEvent::ToolStarted(view("c1", "bash", "rm -rf build")));
        s.apply(PaneEvent::Ask(AskView {
            ask_id: "a1".into(),
            tool: "bash".into(),
            summary: "rm -rf build".into(),
            subject: "bash · rm -rf build".into(),
            reason: None,
            decision: None,
        }));
        let a = type_line(&mut s, "actually, keep the build");
        assert!(!matches!(a, PaneAction::Answer { .. }), "{a:?}");
        assert_eq!(s.queued, vec!["actually, keep the build".to_string()]);
        assert_eq!(s.steer.len(), 1);
        assert!(s.ask.is_some(), "the ask stays open");
        assert_eq!(s.hint.as_deref(), Some(STEER_ASK_HINT));
        // The line going in keeps the ask's hint while the ask is open.
        s.apply(PaneEvent::Steered("actually, keep the build".into()));
        assert_eq!(s.hint.as_deref(), Some(STEER_ASK_HINT));
        // Shift-, Alt- or Ctrl-Enter on an empty line never answers.
        for m in [
            KeyModifiers::SHIFT,
            KeyModifiers::ALT,
            KeyModifiers::CONTROL,
        ] {
            let a = s.on_key(KeyEvent::new(KeyCode::Enter, m));
            assert!(!matches!(a, PaneAction::Answer { .. }), "{m:?}: {a:?}");
            s.input.clear();
            assert!(s.ask.is_some());
        }
        // A plain Enter on an empty line answers it.
        assert!(matches!(
            s.on_key(key(KeyCode::Enter)),
            PaneAction::Answer { .. }
        ));
    }

    #[test]
    fn the_small_model_notice_shows_once_at_the_welcome() {
        const NOTE: &str = "this model is small for tool use: expect mistakes · /model switches";
        let count = |s: &PaneState| {
            s.items
                .iter()
                .filter(|i| matches!(i, Item::Muted(m) if m == NOTE))
                .count()
        };
        let mut s = PaneState::new(info(true, false));
        s.small_model_notice(Some(NOTE));
        assert_eq!(count(&s), 1);
        // A whole turn later, and asked again, it is still one line.
        s.begin_turn("go");
        s.apply(PaneEvent::Text("done".into()));
        s.apply(PaneEvent::TurnDone {
            stop: "end_turn".into(),
            totals: Totals::default(),
        });
        s.small_model_notice(Some(NOTE));
        assert_eq!(count(&s), 1);
        // A large model gets none.
        let mut big = PaneState::new(info(true, false));
        big.small_model_notice(None);
        assert_eq!(count(&big), 0);
    }

    #[test]
    fn a_key_line_and_the_switch_it_let_through_are_one_notice() {
        let t0 = Instant::now();
        let mut s = PaneState::new(info(true, false));
        s.now_override = Some(t0);
        s.notice(crate::keycard::key_set_line("OPENAI_API_KEY"));
        s.now_override = Some(t0 + Duration::from_millis(40));
        s.notice("model gpt-5-mini · window 400k");
        assert_eq!(s.notices.len(), 1);
        assert_eq!(
            s.notice_shown(),
            Some("model gpt-5-mini · window 400k · OPENAI_API_KEY for this session, not saved")
        );
        // A later switch, with no key line before it, is its own notice.
        s.notice("model claude-haiku-4-5 · window 200k");
        assert_eq!(s.notices.len(), 2);
    }

    #[test]
    fn replay_shows_notices_in_the_history_not_the_transcript() {
        let mut s = PaneState::new(info(true, false));
        s.stamp_override = Some("10:02".into());
        s.apply(PaneEvent::Replay {
            rows: vec![crate::observer::ReplayRow {
                user: "ask".into(),
                answer: "answer".into(),
            }],
            turns: 4,
        });
        // The conversation comes back; the line about it does not.
        assert_eq!(
            s.items,
            vec![Item::User("ask".into()), Item::Assistant("answer".into())]
        );
        // It is in the notice history, with its time, and on the row.
        let n = s.notices.back().expect("a notice");
        assert_eq!(n.text, "resumed · 4 turns · showing the last 1");
        assert_eq!(n.stamp, "10:02");
        assert_eq!(s.notice_shown(), Some(n.text.as_str()));
        assert!(s.gov_sections().contains(&Sec::Notices));
    }

    #[test]
    fn a_replay_puts_the_earlier_turns_back_and_says_so_in_a_notice() {
        let mut s = PaneState::new(info(true, false));
        let before = s.items.len();
        let rows = (1..=3)
            .map(|k| crate::observer::ReplayRow {
                user: format!("ask {k}"),
                answer: format!("answer {k}"),
            })
            .collect();
        s.apply(PaneEvent::Replay { rows, turns: 3 });
        let want = [
            Item::User("ask 1".into()),
            Item::Assistant("answer 1".into()),
            Item::User("ask 2".into()),
            Item::Assistant("answer 2".into()),
            Item::User("ask 3".into()),
            Item::Assistant("answer 3".into()),
        ];
        assert_eq!(s.items[before..], want[..]);
        // The line about them is a notice.
        assert_eq!(s.notice_shown(), Some("resumed · 3 turns"));
        // Fewer rows than turns: the line says how many are shown.
        s.apply(PaneEvent::Replay {
            rows: vec![crate::observer::ReplayRow {
                user: "ask 9".into(),
                answer: String::new(),
            }],
            turns: 9,
        });
        assert_eq!(s.items[before + 6..], [Item::User("ask 9".into())]);
        assert_eq!(
            s.notice_shown(),
            Some("resumed · 9 turns · showing the last 1")
        );
        // A control character and a bidi override in the log are
        // replaced; the answer's line break stays.
        let at = s.items.len();
        s.apply(PaneEvent::Replay {
            rows: vec![crate::observer::ReplayRow {
                user: "ask \u{1b}[2Jme".into(),
                answer: "one \u{202e}evil\ntwo".into(),
            }],
            turns: 1,
        });
        assert_eq!(
            s.items[at..at + 2],
            [
                Item::User("ask \u{fffd}[2Jme".into()),
                Item::Assistant("one \u{fffd}evil\ntwo".into()),
            ]
        );
    }

    fn help_row_spans(row_start: &str, indent: usize) -> (String, Vec<(String, Option<Color>)>) {
        let row = crate::help_screen::first_screen(118, false)
            .into_iter()
            .find(|l| l.trim_start().starts_with(row_start) || l.contains(row_start))
            .expect("row");
        let line = help_line(&row, indent, p_on());
        let spans = line
            .spans
            .iter()
            .map(|s| (s.content.to_string(), s.style.fg))
            .collect();
        (row, spans)
    }

    fn p_on() -> Pal {
        Pal(true)
    }

    #[test]
    fn help_row_without_a_group_label_keeps_its_colours_on_their_columns() {
        use crate::help_screen::{GROUP_W, TEXT_COL};
        let (row, spans) = help_row_spans("/mode ", 2);
        let p = p_on();
        assert!(row.starts_with(&" ".repeat(GROUP_W)), "{row:?}");
        assert_eq!(spans.len(), 3, "{spans:?}");
        assert_eq!(spans[0].0, format!("  {}", " ".repeat(GROUP_W)));
        assert_eq!(spans[0].1, p.fg(SECONDARY).fg);
        assert_eq!(spans[1].0.len(), TEXT_COL - GROUP_W);
        assert!(spans[1].0.starts_with("/mode"), "{spans:?}");
        assert_eq!(spans[1].1, p.fg(TEXT).fg);
        assert_eq!(spans[2].1, p.fg(MUTED).fg);
        assert!(spans[2].0.starts_with("observe"), "{spans:?}");
    }

    #[test]
    fn help_setup_row_is_secondary_then_muted_with_no_text_span() {
        let (_row, spans) = help_row_spans("setup:", 2);
        let p = p_on();
        assert_eq!(spans.len(), 2, "{spans:?}");
        assert_eq!(spans[0].1, p.fg(SECONDARY).fg);
        assert_eq!(spans[1].1, p.fg(MUTED).fg);
        assert!(spans.iter().all(|s| s.1 != p.fg(TEXT).fg));
    }

    #[test]
    fn help_floor_row_keeps_its_trailing_star_and_indent_goes_on_the_first_span() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let (_row, spans) = help_row_spans("floor", 2);
        let p = p_on();
        let last = spans.last().expect("span");
        assert_eq!(last.0, " ★");
        assert_eq!(last.1, p.fg(ACCENT).fg);
        assert!(spans[0].0.starts_with("  "));
        assert!(spans[1].0.starts_with("floor"), "{spans:?}");
        assert_eq!(spans[1].1, p.fg(TEXT).fg);
    }

    // ---- input history ----

    fn typed(s: &mut PaneState, text: &str) {
        for c in text.chars() {
            s.on_key(key(KeyCode::Char(c)));
        }
    }

    fn history_pane(lines: &[&str]) -> PaneState {
        let mut s = PaneState::new(info(false, true));
        s.history = lines.iter().map(|l| l.to_string()).collect();
        s
    }

    #[test]
    fn up_recalls_the_previous_input_and_down_returns_to_the_draft() {
        let mut s = history_pane(&["one", "two", "three"]);
        typed(&mut s, "dr");
        // A prefix that matches nothing walks nothing.
        s.on_key(key(KeyCode::Up));
        assert_eq!(s.input, "dr");
        s.input.clear();
        s.on_key(key(KeyCode::Up));
        assert_eq!(s.input, "three");
        assert_eq!(
            s.hint.as_deref(),
            Some("history 3/3 \u{b7} \u{2191} older \u{b7} \u{2193} newer \u{b7} Enter sends")
        );
        s.on_key(key(KeyCode::Up));
        assert_eq!(s.input, "two");
        s.on_key(key(KeyCode::Down));
        s.on_key(key(KeyCode::Down));
        assert_eq!(s.input, "", "past the newest, the empty draft");
        assert!(s.history_pos.is_none() && s.hint.is_none());
    }

    #[test]
    fn a_prefix_narrows_the_recall() {
        let mut s = history_pane(&["git status", "cargo test", "git diff", "ls"]);
        typed(&mut s, "git");
        s.on_key(key(KeyCode::Up));
        assert_eq!(s.input, "git diff");
        assert!(s.hint.as_deref().unwrap().starts_with("history 2/2"));
        s.on_key(key(KeyCode::Up));
        assert_eq!(s.input, "git status");
        s.on_key(key(KeyCode::Up));
        assert_eq!(s.input, "git status", "stays on the oldest match");
        s.on_key(key(KeyCode::Down));
        s.on_key(key(KeyCode::Down));
        assert_eq!(s.input, "git", "the draft comes back");
    }

    #[test]
    fn typing_ends_the_walk() {
        let mut s = history_pane(&["alpha", "beta"]);
        s.on_key(key(KeyCode::Up));
        typed(&mut s, "!");
        assert_eq!(s.input, "beta!");
        assert!(s.history_pos.is_none() && s.history_draft.is_none());
        // The next Up starts a fresh walk narrowed by what is typed.
        s.on_key(key(KeyCode::Up));
        assert_eq!(s.input, "beta!");
    }

    #[test]
    fn history_is_loaded_from_the_repository_file_and_appended_on_send() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join(".govrun")).unwrap();
        std::fs::write(d.path().join(".govrun/history"), "first\nsecond\n").unwrap();
        let mut s = PaneState::new(info(false, true));
        s.files_root = Some(d.path().to_path_buf());
        s.load_history();
        assert_eq!(s.history, ["first", "second"]);
        typed(&mut s, "third");
        s.on_key(key(KeyCode::Enter));
        let saved = std::fs::read_to_string(d.path().join(".govrun/history")).unwrap();
        assert_eq!(saved, "first\nsecond\nthird\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let m = std::fs::metadata(d.path().join(".govrun/history")).unwrap();
            assert_eq!(m.permissions().mode() & 0o777, 0o600);
        }
        let mut s2 = PaneState::new(info(false, true));
        s2.files_root = Some(d.path().to_path_buf());
        s2.load_history();
        assert_eq!(s2.history.last().map(String::as_str), Some("third"));
    }

    #[test]
    fn history_skips_empty_consecutive_duplicates_and_secrets_and_caps_at_500() {
        let d = tempfile::tempdir().unwrap();
        let mut s = PaneState::new(info(false, true));
        s.files_root = Some(d.path().to_path_buf());
        for line in [
            "hello",
            "hello",
            "   ",
            "!",
            "curl https://bob:hunter2hunter2@example.com/x",
            "/cost",
        ] {
            s.remember(line);
        }
        assert_eq!(s.history, ["hello", "/cost"]);
        for i in 0..520 {
            s.remember(&format!("line {i}"));
        }
        assert_eq!(s.history.len(), 500);
        assert_eq!(s.history.last().map(String::as_str), Some("line 519"));
        let disk = crate::history::load(d.path());
        assert_eq!(disk.len(), 500);
        assert_eq!(disk[0], "line 20");
    }

    #[test]
    fn up_recalls_even_with_the_drawer_open_when_typing() {
        let mut s = history_pane(&["earlier"]);
        s.open_drawer();
        typed(&mut s, "e");
        s.on_key(key(KeyCode::Up));
        assert_eq!(s.input, "earlier");
    }

    #[test]
    fn an_empty_input_with_an_ask_waiting_still_moves_the_ask_list() {
        let mut s = history_pane(&["earlier"]);
        s.ask = Some(ask_for("a1", "rm -rf x"));
        let before = s.ask_at;
        s.on_key(key(KeyCode::Down));
        assert_ne!(s.ask_at, before);
        assert!(s.input.is_empty(), "no recall");
        // Typing a line first sends the arrows to the history.
        typed(&mut s, "e");
        s.on_key(key(KeyCode::Up));
        assert_eq!(s.input, "earlier");
    }

    #[test]
    fn history_clear_empties_the_file() {
        let d = tempfile::tempdir().unwrap();
        let mut s = PaneState::new(info(false, true));
        s.files_root = Some(d.path().to_path_buf());
        s.remember("keep me out");
        assert!(
            !std::fs::read_to_string(d.path().join(".govrun/history"))
                .unwrap()
                .is_empty()
        );
        s.clear_history();
        assert!(s.history.is_empty());
        assert_eq!(
            std::fs::read_to_string(d.path().join(".govrun/history")).unwrap(),
            ""
        );
    }

    // ---- live tool rows ----------------------------------------------------

    fn row(tool: &str, verdict: Option<&str>) -> ToolRow {
        ToolRow {
            call_id: "c".into(),
            tool: tool.into(),
            summary: "x".into(),
            verdict: verdict.map(str::to_string),
            outcome: String::new(),
            expanded: false,
            bytes: 0,
            subject: String::new(),
            asked: false,
            scored: false,
            image: false,
            waiting: false,
            started: None,
            took: None,
            change: None,
        }
    }

    fn line_text(l: &Line) -> String {
        l.spans.iter().map(|x| x.content.as_ref()).collect()
    }

    #[test]
    fn a_narrow_row_waiting_for_your_answer_keeps_its_server() {
        govrun_tui::glyphs::force(Some(false));
        let mut r = row("mcp__playwright__browser_click", None);
        r.waiting = true;
        let t = line_text(&tool_line_lead(
            &r,
            None,
            true,
            false,
            40,
            Pal(false),
            None,
            Some("browser_"),
        ));
        assert!(t.contains("mcp playwright"), "{t:?}");
        assert!(t.width() <= 40, "{t:?}");
    }

    #[test]
    fn a_local_destination_is_read_as_a_browser_reads_the_url() {
        assert!(local_dests("http://evil.com\\@127.0.0.1:8766/").is_empty());
        assert_eq!(
            local_dests("http://me@127.0.0.1:8766/x"),
            [("127.0.0.1".to_string(), 8766)]
        );
        assert!(local_dests("http://127.0.0.1.evil.com/").is_empty());
    }

    #[test]
    fn an_errored_rows_line_never_shows_error_type_prefixes() {
        let s = fresh();
        let mut r = row("mcp__playwright__browser_wait_for", Some("error"));
        // As older sessions logged it.
        r.outcome = "error: Io: io: interrupted: the MCP call was cancelled".into();
        assert_eq!(
            result_text(&s, &r).as_deref(),
            Some("stopped by you · the MCP call was cancelled")
        );
        r.outcome = "error: Io: io: permission denied".into();
        assert_eq!(result_text(&s, &r).as_deref(), Some("permission denied"));
        r.outcome = "error: stopped by you · the MCP call was cancelled".into();
        assert_eq!(
            result_text(&s, &r).as_deref(),
            Some("stopped by you · the MCP call was cancelled")
        );
        // Other errors read as before.
        r.outcome = "error: Timeout: timed out".into();
        assert_eq!(result_text(&s, &r).as_deref(), Some("Timeout: timed out"));
    }

    #[test]
    fn each_state_has_its_dot_colour_and_glyph() {
        govrun_tui::glyphs::force(Some(false));
        let mut waiting = row("bash", None);
        waiting.waiting = true;
        let mut failed = row("bash", Some("allow"));
        failed.outcome = "bash x → exit 1, 0 bytes, 0 stderr lines".into();
        let cases = [
            (row("bash", None), Dot::Running, MUTED, "◌"),
            (row("bash", Some("allow")), Dot::Done, SUCCESS, "●"),
            (waiting, Dot::Waiting, WARNING, "◐"),
            (row("bash", Some("allow (auto)")), Dot::Noted, WARNING, "◐"),
            (row("bash", Some("blocked")), Dot::Blocked, DANGER, "✕"),
            (failed, Dot::Failed, DANGER, "✕"),
        ];
        for (r, dot, color, glyph) in cases {
            let (d, _, _) = row_state(&r, true, None);
            assert_eq!(d, dot, "{r:?}");
            assert_eq!(dot_color(d, false), color);
            // No colour: the shape carries the state.
            assert_eq!(dot_glyph(d, false), glyph);
            assert_eq!(dot_glyph(d, true), "●");
        }
        // The running dot pulses between two grays; reduced motion holds one.
        assert_ne!(
            dot_color(Dot::Running, true),
            dot_color(Dot::Running, false)
        );
        let t0 = Instant::now();
        let mut r = row("bash", None);
        r.started = Some(t0);
        let fg = |now: Duration, reduced: bool| {
            let cx = RowCx {
                now: Some(t0 + now),
                reduced,
                calls: None,
            };
            live_row_line(&r, None, true, false, 60, Pal(true), cx).spans[0]
                .style
                .fg
        };
        assert_ne!(
            fg(Duration::ZERO, false),
            fg(Duration::from_millis(800), false)
        );
        assert_eq!(
            fg(Duration::ZERO, true),
            fg(Duration::from_millis(800), true)
        );
    }

    #[test]
    fn state_words_and_notes() {
        let mut r = row("bash", Some("allow"));
        r.outcome = "bash x → exit 2, 0 bytes, 0 stderr lines".into();
        assert_eq!(row_state(&r, true, None).1, "failed · exit 2");
        assert_eq!(row_state(&row("bash", Some("allow")), true, None).1, "done");
        let (d, w, note) = row_state(&row("bash", Some("allow (auto)")), true, None);
        assert_eq!(
            (d, w.as_str(), note.as_deref()),
            (Dot::Noted, "done", Some("auto"))
        );
        let (_, _, note) = row_state(&row("bash", Some("allow")), true, Some("test-tamper"));
        assert_eq!(note.as_deref(), Some("test-tamper"));
        let mut b = row("read", Some("blocked"));
        b.outcome = "blocked by policy rule 2: no".into();
        assert_eq!(row_state(&b, true, None).1, "blocked · policy");
        for (o, w) in [
            ("blocked by user: denied", "blocked · refused by you"),
            (
                "blocked by the safety floor: writes ~/.ssh",
                "blocked · protected",
            ),
            (
                "blocked by the safety floor: reads a secret key",
                "blocked · secret",
            ),
            (
                "blocked by behaviour rule secret-write: x",
                "blocked · secret",
            ),
            ("blocked by default: no gate", "blocked · default"),
        ] {
            let mut b = row("bash", Some("blocked"));
            b.outcome = o.into();
            assert_eq!(row_state(&b, true, None).1, w, "{o}");
        }
        assert_eq!(secs_text(Duration::from_millis(6_100)), "6.1s");
        assert_eq!(secs_text(Duration::from_secs(41)), "41s");
        assert_eq!(secs_text(Duration::from_secs(65)), "1m 05s");
    }

    #[test]
    fn rows_cut_a_command_at_its_end_a_path_in_its_middle_and_show_edit_counts() {
        govrun_tui::glyphs::force(Some(false));
        let mut bash = row("bash", Some("allow"));
        bash.summary = format!("bash · {}", "cargo test --workspace ".repeat(8));
        bash.took = Some(Duration::from_millis(6_100));
        let l = line_text(&live_row_line(
            &bash,
            None,
            true,
            false,
            50,
            Pal(true),
            RowCx::default(),
        ));
        assert_eq!(l.width(), 50, "{l:?}");
        assert!(
            l.starts_with("● bash  cargo test") && l.contains('…'),
            "{l:?}"
        );
        assert!(l.ends_with("done 6.1s"), "{l:?}");
        let mut read = row("read", Some("allow"));
        read.summary = format!("read {}main.rs", "src/deep/nested/module/".repeat(5));
        let l = line_text(&live_row_line(
            &read,
            None,
            true,
            false,
            50,
            Pal(true),
            RowCx::default(),
        ));
        assert!(
            l.contains("src/") && l.contains('…') && l.contains("main.rs"),
            "{l:?}"
        );
        assert_eq!(fit_mid("abcdefghijklmnop", 9).width(), 9);
        let mut edit = row("edit", Some("allow"));
        edit.summary = "edit src/api/routes.ts".into();
        edit.change = Some(Box::new(govrun_tools::FileChange {
            path: "src/api/routes.ts".into(),
            diff: vec!["@@ line 1".into(), "-a".into(), "+b".into(), "+c".into()],
            omitted: 0,
            note: String::new(),
            checkpoint: None,
            kept_note: String::new(),
        }));
        assert_eq!(change_counts(&edit), Some((2, 1)));
        let l = line_text(&live_row_line(
            &edit,
            None,
            true,
            false,
            70,
            Pal(true),
            RowCx::default(),
        ));
        assert!(l.contains("edit  src/api/routes.ts  +2 −1"), "{l:?}");
        // Without colour the state is a glyph.
        let mut b = row("bash", Some("blocked"));
        b.summary = "bash x".into();
        let l = line_text(&live_row_line(
            &b,
            None,
            true,
            false,
            40,
            Pal(false),
            RowCx::default(),
        ));
        assert!(l.starts_with("✕ bash"), "{l:?}");
    }

    #[test]
    fn a_running_row_counts_whole_seconds_and_a_live_line_is_throttled() {
        let t0 = Instant::now();
        let mut s = fresh();
        s.apply_at(PaneEvent::ToolStarted(view("c1", "bash", "cargo test")), t0);
        s.set_live_line("c1", "compiling a", t0);
        s.set_live_line("c1", "compiling b", t0 + Duration::from_millis(100));
        assert_eq!(s.live_out["c1"].0, "compiling a");
        s.set_live_line("c1", "compiling c", t0 + Duration::from_millis(300));
        assert_eq!(s.live_out["c1"].0, "compiling c");
        let Some(Item::Tool(r)) = s.items.last().cloned() else {
            panic!()
        };
        assert_eq!(result_text(&s, &r).as_deref(), Some("compiling c"));
        let cx = RowCx {
            now: Some(t0 + Duration::from_secs(4)),
            ..RowCx::default()
        };
        let l = line_text(&live_row_line(&r, None, true, false, 60, Pal(true), cx));
        assert!(l.ends_with("running 4s"), "{l:?}");
        // Settled: the final result line replaces it.
        let mut done = view("c1", "bash", "cargo test");
        done.result = Some("212 passed · 0 failed".into());
        s.apply_at(
            PaneEvent::ToolFinished {
                call: done,
                summary: "bash cargo test → exit 0, 1 bytes, 0 stderr lines".into(),
                verdict: "allow".into(),
            },
            t0 + Duration::from_secs(6),
        );
        let Some(Item::Tool(r)) = s.items.last().cloned() else {
            panic!()
        };
        assert_eq!(
            result_text(&s, &r).as_deref(),
            Some("212 passed · 0 failed")
        );
        assert!(s.live_out.is_empty());
    }

    /// One step of every row state, as plain text.
    fn step_sample(w: usize) -> Vec<String> {
        govrun_tui::glyphs::force(Some(false));
        let t0 = Instant::now();
        let mut s = PaneState::new(info(false, true));
        s.begin_turn("run the tests and fix the route");
        s.apply(PaneEvent::Text(
            "I'll run the tests, then fix the route.".into(),
        ));
        let fin = |s: &mut PaneState,
                   id: &str,
                   tool: &str,
                   sum: &str,
                   out: &str,
                   v: &str,
                   res: Option<&str>| {
            s.apply_at(PaneEvent::ToolStarted(view(id, tool, sum)), t0);
            let mut c = view(id, tool, sum);
            c.result = res.map(str::to_string);
            s.apply_at(
                PaneEvent::ToolFinished {
                    call: c,
                    summary: out.into(),
                    verdict: v.into(),
                },
                t0 + Duration::from_millis(6_100),
            );
        };
        s.apply_at(PaneEvent::ToolStarted(view("a", "bash", "cargo build")), t0);
        fin(
            &mut s,
            "b",
            "bash",
            "npm test",
            "bash npm test → exit 0, 9 bytes, 0 stderr lines",
            "allow",
            Some("212 passed · 0 failed"),
        );
        let mut e = view("c", "edit", "src/api/routes.ts");
        e.change = Some(Box::new(govrun_tools::FileChange {
            path: "src/api/routes.ts".into(),
            diff: (0..12)
                .map(|i| format!("+n{i}"))
                .chain((0..3).map(|i| format!("-o{i}")))
                .collect(),
            omitted: 0,
            note: String::new(),
            checkpoint: None,
            kept_note: String::new(),
        }));
        s.apply_at(
            PaneEvent::ToolStarted(view("c", "edit", "src/api/routes.ts")),
            t0,
        );
        s.apply_at(
            PaneEvent::ToolFinished {
                call: e,
                summary: "ok".into(),
                verdict: "allow".into(),
            },
            t0 + Duration::from_millis(900),
        );
        s.apply_at(
            PaneEvent::ToolStarted(view("d", "bash", "mkdir ~/new-reactapp")),
            t0,
        );
        s.apply(PaneEvent::Ask(ask_for("k", "mkdir ~/new-reactapp")));
        fin(
            &mut s,
            "r",
            "read",
            "~/.ssh/id_rsa",
            "blocked by the safety floor: protected path",
            "blocked",
            None,
        );
        s.apply_at(
            PaneEvent::ToolStarted(view("g", "agent", "review the route change")),
            t0,
        );
        for (i, f) in ["src/api/routes.ts", "src/api/index.ts"].iter().enumerate() {
            let id = format!("g:{i}");
            let tool = "review-1 · read";
            let mut v = view(&id, tool, f);
            v.result = Some("184 lines".into());
            s.apply_at(PaneEvent::ToolStarted(view(&id, tool, f)), t0);
            s.apply_at(
                PaneEvent::ToolFinished {
                    call: v,
                    summary: "ok".into(),
                    verdict: "allow".into(),
                },
                t0 + Duration::from_millis(500),
            );
        }
        s.apply_at(
            PaneEvent::ToolFinished {
                call: view("g", "agent", "review the route change"),
                summary: "ok".into(),
                verdict: "allow".into(),
            },
            t0 + Duration::from_secs(41),
        );
        s.now_override = Some(t0 + Duration::from_secs(4));
        let b = draw(&s, w as u16, 30);
        rows(&b)
    }

    #[test]
    fn a_step_of_rows_at_80_and_120_columns() {
        for w in [80usize, 120] {
            let r = step_sample(w);
            let text = r.join("\n");
            for want in [
                "  ◌ bash  cargo build",
                "running 4s",
                "  │ 212 passed · 0 failed",
                "edit  src/api/routes.ts  +12 −3",
                "waiting · y/n",
                "blocked · protected",
                "agent  review the route change",
                "2 calls",
            ] {
                assert!(text.contains(want), "{w}: missing {want:?} in\n{text}");
            }
            assert!(r.iter().all(|l| l.width() <= w), "{w}");
            if let Ok(dir) = std::env::var("GOVRUN_ROWS_OUT") {
                let from = r
                    .iter()
                    .position(|l| l.contains("› run the tests"))
                    .unwrap_or(0);
                let to = r
                    .iter()
                    .position(|l| l.contains("ask · mkdir"))
                    .unwrap_or(r.len());
                let step = r[from..to].join("\n");
                let _ = std::fs::write(format!("{dir}/rows-{w}.txt"), step + "\n");
            }
        }
    }

    #[test]
    fn rows_are_the_default_and_a_subagents_rows_nest_when_opened() {
        assert!(PaneState::new(info(false, true)).transcript_rows);
        let mut s = fresh();
        s.apply(PaneEvent::ToolStarted(view("g", "agent", "review")));
        s.apply(PaneEvent::ToolStarted(view("g:1", "rev-1 · read", "a.rs")));
        s.apply(PaneEvent::ToolFinished {
            call: view("g:1", "rev-1 · read", "a.rs"),
            summary: "ok".into(),
            verdict: "allow".into(),
        });
        assert_eq!(transcript_order(&s), vec![Entry::Item(0), Entry::Item(1)]);
        if let Some(Item::Tool(r)) = s.items.get_mut(1) {
            r.expanded = true;
        }
        assert_eq!(transcript_order(&s).len(), 3);
        let lines: Vec<String> = s.transcript(80).iter().map(line_text).collect();
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("  ") && l.contains("read  a.rs")),
            "{lines:#?}"
        );
    }

    #[test]
    fn three_levels_of_subagent_rows_nest_and_enter_opens_one_level() {
        let mut s = fresh();
        let done = |s: &mut PaneState, id: &str, tool: &str, summary: &str| {
            s.apply(PaneEvent::ToolStarted(view(id, tool, summary)));
            s.apply(PaneEvent::ToolFinished {
                call: view(id, tool, summary),
                summary: "ok".into(),
                verdict: "allow".into(),
            });
        };
        done(&mut s, "a", "agent", "plan the work");
        done(&mut s, "a:1", "one-1 · read", "a.rs");
        done(&mut s, "a:2", "one-1 · agent", "go deeper");
        done(&mut s, "a:3", "one-1 · two-1 · agent", "deeper still");
        done(&mut s, "a:4", "one-1 · two-1 · three-1 · read", "b.rs");
        done(&mut s, "a:5", "one-1 · two-1 · three-1 · grep", "fn main");
        let tree = agent_tree(&s);
        let (top, l1, l2, l3) = (1, 3, 4, 5);
        assert_eq!(tree.kids.get(&top).map(Vec::len), Some(2));
        assert_eq!(tree.kids.get(&l1).map(Vec::len), Some(1));
        assert_eq!(tree.kids.get(&l2).map(Vec::len), Some(2));
        assert_eq!(
            [top, l1, l2, l3].map(|n| tree.depth(n)),
            [0, 1, 2, 3],
            "{:?}",
            tree.parent
        );
        let open = |s: &mut PaneState, n: usize| {
            if let Some(Item::Tool(r)) = s.items.get_mut(n) {
                r.expanded = true;
            }
        };
        // Collapsed: the top row alone, `· 2 calls`.
        assert_eq!(transcript_order(&s).len(), 2);
        // Enter on each opens one level.
        open(&mut s, top);
        assert_eq!(transcript_order(&s).len(), 4);
        open(&mut s, l1);
        assert_eq!(transcript_order(&s).len(), 5);
        open(&mut s, l2);
        assert_eq!(transcript_order(&s).len(), 7);
        for w in [80, 120] {
            let lines: Vec<String> = s.transcript(w).iter().map(line_text).collect();
            let at = |want: &str| {
                lines
                    .iter()
                    .find(|l| l.contains(want))
                    .unwrap_or_else(|| panic!("{w}: no {want:?} in {lines:#?}"))
                    .clone()
            };
            let lead = |l: &str| l.len() - l.trim_start().len();
            let base = lead(&at("plan the work"));
            assert_eq!(lead(&at("a.rs")), base + 2, "{lines:#?}");
            assert_eq!(lead(&at("go deeper")), base + 2, "{lines:#?}");
            assert_eq!(lead(&at("deeper still")), base + 4, "{lines:#?}");
            assert_eq!(lead(&at("b.rs")), base + 6, "{lines:#?}");
            assert_eq!(lead(&at("fn main")), base + 6, "{lines:#?}");
            assert!(at("plan the work").contains("2 calls"), "{lines:#?}");
            assert!(at("go deeper").contains("1 call"), "{lines:#?}");
            assert!(at("deeper still").contains("2 calls"), "{lines:#?}");
            assert!(lines.iter().all(|l| l.width() <= w), "{w}");
            if let Ok(dir) = std::env::var("GOVRUN_ROWS_OUT") {
                let _ = std::fs::write(format!("{dir}/nested-{w}.txt"), lines.join("\n") + "\n");
            }
        }
    }

    #[test]
    fn a_live_event_reaches_the_row_masked_and_the_final_line_replaces_it() {
        let t0 = Instant::now();
        let mut s = fresh();
        s.apply_at(PaneEvent::ToolStarted(view("c1", "bash", "make")), t0);
        // A line for a call that is not running is dropped.
        s.apply_at(
            PaneEvent::ToolLive {
                call_id: "zz".into(),
                line: "late".into(),
            },
            t0,
        );
        assert!(s.live_out.is_empty());
        s.apply_at(
            PaneEvent::ToolLive {
                call_id: "c1".into(),
                line: format!("key AKIA{} \x1b[31mred\x07", "QWERTYUIOPASDFGH"),
            },
            t0,
        );
        let Some(Item::Tool(r)) = s.items.last().cloned() else {
            panic!()
        };
        let t = result_text(&s, &r).unwrap();
        assert!(
            !t.contains(&format!("AKIA{}", "QWERTYUIOPASDFGH"))
                && !t.contains('\x1b')
                && !t.contains('\x07'),
            "{t}"
        );
        let rows: Vec<String> = s.transcript(80).iter().map(line_text).collect();
        assert!(rows.iter().any(|l| l.contains("│ key ")), "{rows:#?}");
        let mut done = view("c1", "bash", "make");
        done.result = Some("exit 2 · error".into());
        s.apply_at(
            PaneEvent::ToolFinished {
                call: done,
                summary: "bash make → exit 2, 1 bytes, 0 stderr lines".into(),
                verdict: "allow".into(),
            },
            t0 + Duration::from_secs(1),
        );
        let rows: Vec<String> = s.transcript(80).iter().map(line_text).collect();
        assert!(
            rows.iter().any(|l| l.contains("│ exit 2 · error")),
            "{rows:#?}"
        );
        assert!(!rows.iter().any(|l| l.contains("│ key ")), "{rows:#?}");
    }

    fn space() -> KeyEvent {
        key(KeyCode::Char(' '))
    }

    #[test]
    fn voice_hold_records_after_the_repeats_and_takes_back_its_spaces() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut s = PaneState::new(info(false, true));
        s.voice.on = true;
        for c in "fix".chars() {
            s.on_key_at(key(KeyCode::Char(c)), at(0));
        }
        assert_eq!(s.on_key_at(space(), at(10)), PaneAction::None);
        assert_eq!(s.input, "fix ");
        assert_eq!(s.on_key_at(space(), at(510)), PaneAction::None);
        assert_eq!(s.hint.as_deref(), Some(crate::voice::KEEP_HOLDING));
        assert_eq!(s.on_key_at(space(), at(590)), PaneAction::None);
        assert_eq!(s.input, "fix   ");
        assert_eq!(s.on_key_at(space(), at(670)), PaneAction::None);
        assert_eq!(s.input, "fix    ");
        assert_eq!(s.on_key_at(space(), at(750)), PaneAction::VoiceStart);
        assert_eq!(s.input, "fix");
        assert_eq!(s.hint.as_deref(), Some(crate::voice::LISTENING));
        assert!(s.voice.busy());
        // Held: repeats keep it going, nothing typed; a letter waits.
        assert_eq!(s.on_key_at(space(), at(830)), PaneAction::None);
        assert_eq!(
            s.on_key_at(key(KeyCode::Char('x')), at(840)),
            PaneAction::None
        );
        assert_eq!(s.input, "fix");
        assert_eq!(s.voice_tick(at(980)), PaneAction::None);
        assert_eq!(s.voice_tick(at(1140)), PaneAction::VoiceStop);
        s.voice.phase = crate::voice::Phase::Transcribing;
        // Keys typed while transcribing type; the words go after them.
        s.on_key_at(key(KeyCode::Char(',')), at(1180));
        s.on_key_at(space(), at(1190));
        assert_eq!(s.input, "fix, ");
        s.voice_insert("the failing test");
        assert_eq!(s.input, "fix, the failing test");
        assert!(!s.voice.busy() && s.hint.is_none());
    }

    #[test]
    fn a_failed_voice_start_gives_back_the_held_spaces() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut s = PaneState::new(info(false, true));
        s.voice.on = true;
        s.input = "go".into();
        for ms in [0, 500, 580, 660] {
            s.on_key_at(space(), at(ms));
        }
        assert_eq!(s.on_key_at(space(), at(740)), PaneAction::VoiceStart);
        assert_eq!(s.input, "go");
        s.voice_start_failed(Some("no microphone".into()));
        assert_eq!(s.input, "go    ");
        assert!(!s.voice.busy());
        assert_eq!(s.hint.as_deref(), Some("no microphone"));
    }

    #[test]
    fn voice_never_starts_from_typing_or_a_tap() {
        let t0 = Instant::now();
        let mut s = PaneState::new(info(false, true));
        s.voice.on = true;
        for (i, c) in "a b c  d e".chars().enumerate() {
            let a = s.on_key_at(
                key(KeyCode::Char(c)),
                t0 + Duration::from_millis(i as u64 * 70),
            );
            assert_eq!(a, PaneAction::None, "{i}");
        }
        assert_eq!(s.input, "a b c  d e");
        assert!(!s.voice.busy());
        // One space between words never even shows the warmup.
        let mut s = PaneState::new(info(false, true));
        s.voice.on = true;
        for (i, c) in "a b c d".chars().enumerate() {
            s.on_key_at(
                key(KeyCode::Char(c)),
                t0 + Duration::from_millis(i as u64 * 70),
            );
            assert!(s.hint.is_none(), "{i}");
        }
        // Voice off: Space is a space, however it comes.
        let mut s = PaneState::new(info(false, true));
        for i in 0..10 {
            s.on_key_at(space(), t0 + Duration::from_millis(500 + i * 50));
        }
        assert_eq!(s.input, " ".repeat(10));
    }

    #[test]
    fn esc_or_ctrl_c_cancels_voice_and_restores_the_input() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        for cancel in [
            key(KeyCode::Esc),
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
        ] {
            let mut s = PaneState::new(info(false, true));
            s.voice.on = true;
            s.input = "keep this".into();
            for (i, ms) in [0, 500, 580, 660, 740].into_iter().enumerate() {
                let a = s.on_key_at(space(), at(ms));
                assert_eq!(a == PaneAction::VoiceStart, i == 4);
            }
            assert_eq!(s.on_key_at(cancel, at(780)), PaneAction::VoiceCancel);
            assert_eq!(s.input, "keep this");
            assert!(!s.voice.busy());
            assert_eq!(s.hint.as_deref(), Some(crate::voice::CANCELLED));
            // That Ctrl-C was not the first of a pair.
            assert!(s.last_ctrl_c.is_none());
        }
    }

    #[test]
    fn voice_tap_mode_starts_on_an_empty_input_and_stops_on_the_next_tap() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut s = PaneState::new(info(false, true));
        s.voice.on = true;
        s.voice.tap = true;
        assert_eq!(s.on_key_at(space(), at(0)), PaneAction::VoiceStart);
        assert_eq!(s.hint.as_deref(), Some(crate::voice::REC_TAP));
        // The same tap repeating is not the stop.
        assert_eq!(s.on_key_at(space(), at(100)), PaneAction::None);
        assert_eq!(s.on_key_at(space(), at(2000)), PaneAction::VoiceStop);
        s.voice_abort(Some(crate::voice::NO_SPEECH.into()));
        assert_eq!(s.input, "");
        // With text typed, Space is a space.
        s.input = "hi".into();
        assert_eq!(s.on_key_at(space(), at(3000)), PaneAction::None);
        assert_eq!(s.input, "hi ");
    }

    #[test]
    fn the_voice_download_ask_takes_y_or_declines() {
        let mut s = PaneState::new(info(false, true));
        s.voice.offer = true;
        assert_eq!(s.on_key(key(KeyCode::Char('y'))), PaneAction::VoiceInstall);
        assert!(!s.voice.offer && s.input.is_empty());
        s.voice.offer = true;
        // Other keys are ignored while it waits.
        assert_eq!(s.on_key(key(KeyCode::Char('x'))), PaneAction::None);
        assert!(s.voice.offer && s.input.is_empty());
        assert_eq!(s.on_key(key(KeyCode::Char('n'))), PaneAction::None);
        assert_eq!(s.hint.as_deref(), Some(crate::voice::DECLINED));
        assert!(s.input.is_empty() && !s.voice.offer);
        s.voice.offer = true;
        assert_eq!(s.on_key(key(KeyCode::Esc)), PaneAction::None);
        assert!(!s.voice.offer);
        // Esc while the model downloads cancels it.
        s.voice.downloading = true;
        assert_eq!(s.on_key(key(KeyCode::Esc)), PaneAction::VoiceCancel);
        assert!(!s.voice.downloading);
    }

    #[test]
    fn the_footer_shows_the_talk_key_when_voice_is_on() {
        let mut s = PaneState::new(info(false, true));
        let text = |s: &PaneState| {
            crate::full::footer_spans(s, Pal(false))
                .iter()
                .map(|x| x.content.to_string())
                .collect::<String>()
        };
        assert!(!text(&s).contains(crate::voice::HOLD_TO_TALK));
        s.voice.on = true;
        assert!(
            text(&s).contains(crate::voice::HOLD_TO_TALK),
            "{}",
            text(&s)
        );
        s.input = "x".into();
        assert!(!text(&s).contains(crate::voice::HOLD_TO_TALK));
    }

    #[test]
    fn voice_partials_show_dimmed_commits_type_and_esc_discards_both() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut s = PaneState::new(info(false, true));
        s.voice.on = true;
        s.input = "please".into();
        for ms in [0, 500, 580, 660] {
            s.on_key_at(space(), at(ms));
        }
        assert_eq!(s.on_key_at(space(), at(740)), PaneAction::VoiceStart);
        // A partial is display only, and the next replaces it.
        s.voice.partial = Some("run the".into());
        s.voice.partial = Some("run the tests".into());
        assert_eq!(s.input, "please");
        assert_eq!(
            with_partial(&s.input, s.voice.partial.as_deref(), 80),
            ("please".to_string(), " run the tests".to_string())
        );
        // Cut to the width from the end, the partial kept whole.
        assert_eq!(
            with_partial("please", Some("run"), 6),
            ("se".to_string(), " run".to_string())
        );
        // A commit goes into the input in the normal style.
        s.voice_commit("run the tests,");
        assert_eq!(s.input, "please run the tests,");
        assert!(s.voice.partial.is_none());
        s.voice.partial = Some("then fix".into());
        // Esc: the input as it was before the hold, partial gone.
        assert_eq!(
            s.on_key_at(key(KeyCode::Esc), at(900)),
            PaneAction::VoiceCancel
        );
        assert_eq!(s.input, "please");
        assert!(s.voice.partial.is_none());
        // The final replaces the partial.
        let mut s = PaneState::new(info(false, true));
        s.voice.phase = crate::voice::Phase::Transcribing;
        s.voice.saved = Some(String::new());
        s.voice.partial = Some("fix the tst".into());
        s.voice_insert("fix the test");
        assert_eq!(s.input, "fix the test");
        assert!(s.voice.partial.is_none());
    }

    /// A settled full-screen pane holding `items`, as plain rows at `w`.
    fn settled_rows(items: Vec<Item>, w: usize) -> Vec<String> {
        let mut s = PaneState::new(info(false, true));
        s.transcript_rows = true;
        s.items = items;
        s.running = false;
        s.call_started = None;
        s.transcript(w).iter().map(line_text).collect()
    }

    fn done_tool(id: &str) -> Item {
        let mut s = PaneState::new(info(false, true));
        s.apply(PaneEvent::ToolStarted(view(id, "read", "a.rs")));
        s.apply(PaneEvent::ToolFinished {
            call: view(id, "read", "a.rs"),
            summary: "ok".into(),
            verdict: "allow".into(),
        });
        s.items.pop().expect("the tool row")
    }

    #[test]
    fn one_blank_line_after_a_question_and_before_the_next() {
        let rows = settled_rows(
            vec![
                Item::User("summarise".into()),
                Item::Assistant("The build is green.".into()),
                Item::User("what about windows?".into()),
                Item::Assistant("Windows still needs a run.".into()),
            ],
            80,
        );
        assert_eq!(
            rows,
            vec![
                "› summarise",
                "",
                "  The build is green.",
                "",
                "› what about windows?",
                "",
                "  Windows still needs a run.",
            ],
            "{rows:#?}"
        );
    }

    #[test]
    fn a_reply_ending_blank_or_starting_blank_still_leaves_one_blank_line() {
        let rows = settled_rows(
            vec![
                Item::User("one".into()),
                Item::Assistant("\n\nFirst.\n\n\n".into()),
                Item::User("two".into()),
                Item::Assistant("Second.".into()),
            ],
            80,
        );
        let at = |t: &str| rows.iter().position(|l| l == t).expect(t);
        assert_eq!(at("  First.") - at("› one"), 2, "{rows:#?}");
        assert_eq!(at("› two") - 2, at("› one") + 2, "{rows:#?}");
        assert_eq!(rows[at("› two") - 1], "", "{rows:#?}");
        assert!(
            rows.windows(2)
                .all(|p| !(p[0].is_empty() && p[1].is_empty())),
            "{rows:#?}"
        );
    }

    #[test]
    fn a_turn_that_starts_with_a_tool_row_has_one_blank_line_and_no_top_gap() {
        let rows = settled_rows(vec![Item::User("go".into()), done_tool("t1")], 80);
        assert_eq!(rows[0], "› go", "nothing above the first question");
        assert_eq!(rows[1], "", "{rows:#?}");
        assert!(
            rows[2].starts_with("  ") && rows[2].contains("read"),
            "{rows:#?}"
        );
        // Nothing but a tool row: no reply text, no extra blank.
        assert!(!rows[2..].iter().any(|l| l.is_empty()), "{rows:#?}");
    }

    #[test]
    fn a_streaming_turn_keeps_one_blank_line_under_its_question() {
        let mut s = PaneState::new(info(false, true));
        s.items.push(Item::Assistant("Earlier.".into()));
        s.begin_turn("next");
        let rows: Vec<String> = s.transcript(80).iter().map(line_text).collect();
        let q = rows.iter().position(|l| l == "› next").expect("question");
        assert_eq!(rows[q - 1], "", "{rows:#?}");
        assert_ne!(rows[q - 2], "", "{rows:#?}");
        // The live row before the first token.
        assert_eq!(rows[q + 1], "", "{rows:#?}");
        assert!(!rows[q + 2].is_empty(), "{rows:#?}");
        // Text streaming in: still one blank line.
        s.apply(PaneEvent::Text("Stream".into()));
        let rows: Vec<String> = s.transcript(80).iter().map(line_text).collect();
        let q = rows.iter().position(|l| l == "› next").expect("question");
        assert_eq!(rows[q + 1], "", "{rows:#?}");
        assert_eq!(rows[q + 2], "  Stream", "{rows:#?}");
    }

    #[test]
    fn the_reply_sits_in_the_question_text_column_and_wraps_two_narrower() {
        let long = "word ".repeat(40);
        let md =
            format!("## Head\n\n{long}\n\n- item {long}\n  - nested\n\n1. first\n\n```\ncode\n```");
        for w in [80, 40] {
            let rows = settled_rows(vec![Item::User("q".into()), Item::Assistant(md.clone())], w);
            let reply: Vec<&String> = rows[2..].iter().filter(|l| !l.is_empty()).collect();
            for l in &reply {
                assert!(l.starts_with("  "), "{w}: {l:?}");
                assert!(l.chars().count() <= w, "{w}: {l:?}");
            }
            assert_eq!(reply[0], "  Head");
            // A long line wraps at w - 2 inside the two columns.
            let body = govrun_tui::markdown::render(
                &long,
                w - 2,
                &govrun_tui::markdown::Styles {
                    text: Style::default(),
                    secondary: Style::default(),
                    muted: Style::default(),
                },
            );
            assert!(body.len() > 1);
            for b in &body {
                let b = format!("  {}", line_text(b));
                assert!(rows.contains(&b), "{w}: {b:?} in {rows:#?}");
            }
            // Lists keep their own indent inside the column.
            assert!(rows.iter().any(|l| l.starts_with("  • item")), "{rows:#?}");
            assert!(
                rows.iter().any(|l| l.starts_with("    ◦ nested")),
                "{rows:#?}"
            );
            assert!(
                rows.iter().any(|l| l.starts_with("  1. first")),
                "{rows:#?}"
            );
        }
    }

    fn bash_ask(id: &str) -> AskView {
        AskView {
            ask_id: id.into(),
            tool: "bash".into(),
            summary: "rm -rf build".into(),
            subject: "bash · rm -rf build".into(),
            reason: None,
            decision: None,
        }
    }

    fn goal_ask() -> AskView {
        AskView {
            ask_id: crate::goal::GOAL_ASK.into(),
            tool: "goal".into(),
            summary: "goal met? play until the game ends".into(),
            subject: String::new(),
            reason: Some("the agent says: it started".into()),
            decision: None,
        }
    }

    #[test]
    fn goal_met_is_never_answered_yes_by_a_stray_key() {
        let mut s = PaneState::new(info(false, true));
        let t0 = Instant::now();
        s.now_override = Some(t0);
        s.apply(PaneEvent::Ask(goal_ask()));
        // At once: the guard holds every answering key.
        assert_eq!(s.on_key(key(KeyCode::Enter)), PaneAction::None);
        // After it: Enter on the default is no, never yes.
        s.now_override = Some(t0 + ASK_GUARD * 2);
        assert_eq!(
            s.on_key(key(KeyCode::Enter)),
            PaneAction::Answer {
                ask_id: crate::goal::GOAL_ASK.into(),
                allow: false,
            }
        );
        // Yes takes moving to it, or `y`.
        let mut s = PaneState::new(info(false, true));
        s.now_override = Some(t0);
        s.apply(PaneEvent::Ask(goal_ask()));
        s.now_override = Some(t0 + ASK_GUARD * 2);
        s.on_key(key(KeyCode::Up));
        assert_eq!(
            s.on_key(key(KeyCode::Enter)),
            PaneAction::Answer {
                ask_id: crate::goal::GOAL_ASK.into(),
                allow: true,
            }
        );
    }

    #[test]
    fn an_ask_in_a_scheduled_turn_is_guarded_and_one_after_your_own_line_is_not() {
        let t0 = Instant::now();
        let mut s = PaneState::new(info(false, true));
        s.now_override = Some(t0);
        s.sched_turn = true;
        s.begin_turn("look at the board");
        s.apply(PaneEvent::ToolStarted(view("c1", "bash", "rm -rf build")));
        s.apply(PaneEvent::Ask(bash_ask("a1")));
        assert_eq!(s.on_key(key(KeyCode::Char('y'))), PaneAction::None);
        // An ask that answers the user's own line, a moment after they
        // typed it, takes its answer at once: only the asks nobody saw
        // coming are guarded.
        let mut s = PaneState::new(info(false, true));
        s.now_override = Some(t0);
        s.begin_turn("go");
        s.on_key(key(KeyCode::Char('h')));
        s.on_key(key(KeyCode::Backspace));
        s.now_override = Some(t0 + Duration::from_millis(100));
        s.apply(PaneEvent::ToolStarted(view("c1", "bash", "rm -rf build")));
        s.apply(PaneEvent::Ask(bash_ask("a1")));
        s.now_override = Some(t0 + Duration::from_millis(200));
        assert_eq!(
            s.on_key(key(KeyCode::Char('y'))),
            PaneAction::Answer {
                ask_id: "a1".into(),
                allow: true,
            }
        );
        // A quiet moment before it: no guard.
        let mut s = PaneState::new(info(false, true));
        s.now_override = Some(t0);
        s.begin_turn("go");
        s.on_key(key(KeyCode::Char('h')));
        s.on_key(key(KeyCode::Backspace));
        s.now_override = Some(t0 + Duration::from_secs(5));
        s.apply(PaneEvent::ToolStarted(view("c1", "bash", "rm -rf build")));
        s.apply(PaneEvent::Ask(bash_ask("a1")));
        assert_eq!(
            s.on_key(key(KeyCode::Char('n'))),
            PaneAction::Answer {
                ask_id: "a1".into(),
                allow: false,
            }
        );
    }

    #[test]
    fn a_tool_call_being_written_shows_preparing_with_its_time_until_it_starts() {
        let t0 = Instant::now();
        let mut s = PaneState::new(info(false, true));
        s.begin_turn_at("fix it", t0);
        s.apply_at(PaneEvent::CallStarted, t0);
        s.apply_at(PaneEvent::Text("Let me edit the file.".into()), t0);
        s.apply_at(
            PaneEvent::ToolPreparing("ed\u{1b}[2Jit".into()),
            t0 + Duration::from_secs(1),
        );
        s.now_override = Some(t0 + Duration::from_secs(8));
        let live = s.live_step(false).expect("a live step");
        assert!(live.detail.starts_with("preparing ed"), "{}", live.detail);
        assert!(!live.detail.contains('\u{1b}'), "{:?}", live.detail);
        assert_eq!(live.elapsed, Some(Duration::from_secs(7)));
        assert!(s.in_flight(), "the dots move while it is written");
        assert!(s.wait_word().starts_with("preparing "), "{}", s.wait_word());
        let r = rows(&draw(&s, 80, 20));
        assert!(r.iter().any(|l| l.contains("preparing ed")), "{r:#?}");
        // The call starts: its row takes over.
        s.apply_at(
            PaneEvent::ToolStarted(view("c1", "edit", "src/x.rs")),
            t0 + Duration::from_secs(9),
        );
        assert!(
            s.live_step(false)
                .is_none_or(|l| !l.detail.starts_with("preparing")),
            "{:?}",
            s.live_step(false)
        );
        assert!(!s.wait_word().starts_with("preparing"));
    }

    #[test]
    fn preparing_ends_with_the_turn_a_failure_or_a_stop() {
        let t0 = Instant::now();
        let mut s = PaneState::new(info(false, true));
        s.begin_turn_at("fix it", t0);
        s.apply_at(PaneEvent::ToolPreparing("bash".into()), t0);
        assert!(s.wait_word().starts_with("preparing"));
        s.apply(PaneEvent::TurnDone {
            stop: "stopped by you".into(),
            totals: Totals::default(),
        });
        assert!(!s.wait_word().starts_with("preparing"), "{}", s.wait_word());
        assert!(s.live_step(false).is_none());
        // A new turn starts clean.
        s.begin_turn_at("again", t0);
        assert!(!s.wait_word().starts_with("preparing"));
        s.apply_at(PaneEvent::ToolPreparing("bash".into()), t0);
        s.apply(PaneEvent::Fatal("provider error".into()));
        assert!(!s.wait_word().starts_with("preparing"));
    }

    #[test]
    fn a_click_outside_the_drawer_gives_the_keys_back_to_the_input() {
        let mut s = PaneState::new(info(false, true));
        s.open_drawer();
        s.drawer_focus = true;
        {
            let mut h = s.hits.borrow_mut();
            h.transcript = Rect::new(0, 0, 60, 18);
            h.drawer = Some(Rect::new(60, 0, 20, 20));
        }
        // A click in the drawer keeps them there.
        s.on_mouse(mouse_at(left(), 65, 5));
        assert!(s.drawer_focus);
        // In the transcript.
        s.on_mouse(mouse_at(left(), 5, 5));
        assert!(!s.drawer_focus);
        // In the input, below the transcript.
        s.drawer_focus = true;
        s.on_mouse(mouse_at(left(), 5, 19));
        assert!(!s.drawer_focus);
    }

    #[test]
    fn the_focused_drawer_says_how_to_leave_it() {
        let mut s = PaneState::new(info(false, true));
        s.open_drawer();
        let head = |s: &PaneState| {
            let (lines, _) = crate::full::drawer_lines(s, 60, 30, Pal(false));
            lines[0].to_string()
        };
        assert!(
            !head(&s).contains(crate::full::DRAWER_FOCUS_HINT),
            "{}",
            head(&s)
        );
        s.drawer_focus = true;
        assert!(
            head(&s).contains(crate::full::DRAWER_FOCUS_HINT),
            "{}",
            head(&s)
        );
    }

    #[test]
    fn an_ask_with_a_draft_in_the_input_says_how_to_answer_it() {
        let mut s = PaneState::new(info(false, true));
        s.begin_turn("go");
        s.apply(PaneEvent::ToolStarted(view("c1", "bash", "rm -rf build")));
        s.apply(PaneEvent::Ask(bash_ask("a1")));
        // With a draft, the letters type into it, never answer.
        s.input = "please ".into();
        for c in "yes and".chars() {
            let a = s.on_key(key(KeyCode::Char(c)));
            assert!(!matches!(a, PaneAction::Answer { .. }), "{a:?}");
        }
        assert_eq!(s.input, "please yes and");
        assert!(s.ask.is_some());
        // The ask's row says how, the footer is the input's.
        let r = rows(&draw(&s, 100, 30));
        assert!(
            r.iter().any(|l| l.contains(ASK_DRAFT_HINT.trim())),
            "{r:#?}"
        );
        assert!(!r.iter().any(|l| l.contains("↑/↓ and Enter")), "{r:#?}");
    }

    #[test]
    fn an_arriving_ask_closes_the_keys_overlay_and_the_model_picker() {
        let mut s = PaneState::new(info(false, true));
        s.begin_turn("go");
        s.keys_open = true;
        s.apply(PaneEvent::ToolStarted(view("c1", "bash", "rm -rf build")));
        s.apply(PaneEvent::Ask(bash_ask("a1")));
        assert!(!s.keys_open, "the keys overlay closes");
        let mut s = PaneState::new(info(false, true));
        s.begin_turn("go");
        s.picker = Some(Picker::new("claude-sonnet-5"));
        let t0 = Instant::now();
        s.now_override = Some(t0);
        s.apply(PaneEvent::ToolStarted(view("c1", "bash", "rm -rf build")));
        s.apply(PaneEvent::Ask(bash_ask("a1")));
        assert!(s.picker.is_none(), "the picker closes");
        let r = rows(&draw(&s, 100, 30));
        assert!(r.iter().any(|l| l.contains("rm -rf build")), "{r:#?}");
        s.now_override = Some(t0 + ASK_GUARD);
        assert_eq!(
            s.on_key(key(KeyCode::Char('n'))),
            PaneAction::Answer {
                ask_id: "a1".into(),
                allow: false,
            }
        );
    }

    #[test]
    fn a_bare_cd_line_runs_as_the_cd_command_and_anything_more_goes_to_the_model() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::create_dir(dir.path().join("my dir")).unwrap();
        let mut s = PaneState::new(info(false, true));
        s.files_root = Some(dir.path().to_path_buf());
        for (line, sent) in [
            ("cd", PaneAction::Slash("/cd".into())),
            ("cd src", PaneAction::Slash("/cd src".into())),
            ("  cd src/  ", PaneAction::Slash("/cd src/".into())),
            ("cd \"my dir\"", PaneAction::Slash("/cd \"my dir\"".into())),
            ("cd 'my dir'", PaneAction::Slash("/cd 'my dir'".into())),
            (
                "cd into src and run tests",
                PaneAction::Submit("cd into src and run tests".into()),
            ),
            ("cd src && ls", PaneAction::Submit("cd src && ls".into())),
            ("cd nope", PaneAction::Submit("cd nope".into())),
            ("cd my dir", PaneAction::Submit("cd my dir".into())),
            ("cdsrc", PaneAction::Submit("cdsrc".into())),
        ] {
            assert_eq!(type_line(&mut s, line), sent, "{line}");
        }
    }

    #[test]
    fn compaction_names_itself_on_the_state_line_while_it_runs() {
        let t0 = Instant::now();
        let mut s = PaneState::new(info(false, true));
        s.begin_turn_at("go", t0);
        s.apply_at(PaneEvent::Compacting(true), t0);
        assert!(s.wait_word().starts_with("compacting"), "{}", s.wait_word());
        let live = s.live_step(false).unwrap();
        assert_eq!(live.detail, "compacting context");
        assert!(s.in_flight());
        s.apply_at(PaneEvent::Compacting(false), t0);
        assert!(!s.wait_word().starts_with("compacting"));
        // A turn cut mid-compaction never leaves it on.
        s.apply_at(PaneEvent::Compacting(true), t0);
        s.apply(PaneEvent::TurnDone {
            stop: "stopped by you".into(),
            totals: Totals::default(),
        });
        s.begin_turn_at("again", t0);
        assert!(!s.wait_word().starts_with("compacting"));
    }

    #[test]
    fn a_rate_limit_wait_counts_down_on_the_state_line() {
        let t0 = Instant::now();
        let mut s = PaneState::new(info(false, true));
        s.begin_turn_at("go", t0);
        s.apply_at(PaneEvent::CallStarted, t0);
        s.apply_at(
            PaneEvent::RateLimited {
                retry: 1,
                of: 3,
                wait: Duration::from_secs(12),
            },
            t0,
        );
        s.now_override = Some(t0 + Duration::from_secs(2));
        assert_eq!(
            s.wait_word(),
            "rate limited, retrying in 10s · retry 1 of 3"
        );
        assert_eq!(
            s.live_step(false).unwrap().detail,
            "rate limited, retrying in 10s · retry 1 of 3"
        );
        let r = rows(&draw(&s, 100, 20));
        assert!(r.iter().any(|l| l.contains("rate limited")), "{r:#?}");
        // The retry's first token ends it.
        s.apply_at(PaneEvent::Text("Hi".into()), t0 + Duration::from_secs(13));
        assert!(!s.wait_word().starts_with("rate limited"));
    }

    #[test]
    fn a_held_key_never_answers_the_ask_that_closed_its_overlay() {
        let t0 = Instant::now();
        let mut s = PaneState::new(info(false, true));
        s.begin_turn("go");
        s.picker = Some(Picker::new("claude-sonnet-5"));
        s.now_override = Some(t0);
        s.apply(PaneEvent::ToolStarted(view("c1", "bash", "rm -rf build")));
        s.apply(PaneEvent::Ask(bash_ask("a1")));
        // Enter held down: a press every 100 ms for two seconds.
        for i in 0..20u64 {
            s.now_override = Some(t0 + Duration::from_millis(100 * i));
            let a = s.on_key(key(KeyCode::Enter));
            assert!(!matches!(a, PaneAction::Answer { .. }), "{i}: {a:?}");
        }
        // Released, then a deliberate press after a quiet moment.
        s.now_override = Some(t0 + Duration::from_millis(1900) + ASK_GUARD);
        assert!(matches!(
            s.on_key(key(KeyCode::Enter)),
            PaneAction::Answer { .. }
        ));
    }

    #[test]
    fn a_key_meant_for_a_closed_overlay_never_answers_the_ask_that_closed_it() {
        let t0 = Instant::now();
        let mut s = PaneState::new(info(false, true));
        s.begin_turn("go");
        s.picker = Some(Picker::new("claude-sonnet-5"));
        s.now_override = Some(t0);
        s.apply(PaneEvent::ToolStarted(view("c1", "bash", "rm -rf build")));
        s.apply(PaneEvent::Ask(bash_ask("a1")));
        for k in [
            KeyCode::Enter,
            KeyCode::Char('y'),
            KeyCode::Char('n'),
            KeyCode::Char('s'),
            KeyCode::Down,
        ] {
            let a = s.on_key(key(k));
            assert!(!matches!(a, PaneAction::Answer { .. }), "{k:?}: {a:?}");
        }
        assert_eq!(s.ask_at, 0, "the arrow was held too");
        assert!(s.input.is_empty());
        s.now_override = Some(t0 + ASK_GUARD);
        assert_eq!(
            s.on_key(key(KeyCode::Enter)),
            PaneAction::Answer {
                ask_id: "a1".into(),
                allow: true,
            }
        );
        // An ask that arrives with no overlay open takes keys at once.
        let mut s = PaneState::new(info(false, true));
        s.begin_turn("go");
        s.now_override = Some(t0);
        s.apply(PaneEvent::ToolStarted(view("c1", "bash", "rm -rf build")));
        s.apply(PaneEvent::Ask(bash_ask("a1")));
        assert!(matches!(
            s.on_key(key(KeyCode::Char('y'))),
            PaneAction::Answer { .. }
        ));
    }

    #[test]
    fn letters_belong_to_an_overlay_opened_over_a_waiting_ask() {
        for open in ["keys", "picker"] {
            let mut s = PaneState::new(info(false, true));
            s.begin_turn("go");
            s.apply(PaneEvent::ToolStarted(view("c1", "bash", "rm -rf build")));
            s.apply(PaneEvent::Ask(bash_ask("a1")));
            for c in ['y', 'n', 's', 'p'] {
                if open == "keys" {
                    s.keys_open = true;
                } else {
                    s.picker = Some(Picker::new("claude-sonnet-5"));
                }
                s.input.clear();
                let a = s.on_key(key(KeyCode::Char(c)));
                assert!(
                    !matches!(a, PaneAction::Answer { .. } | PaneAction::Remember { .. }),
                    "{open} {c}: {a:?}"
                );
                assert!(s.ask.is_some());
            }
        }
    }

    #[test]
    fn a_rate_limit_or_preparing_line_ends_when_the_call_does() {
        let t0 = Instant::now();
        let mut s = PaneState::new(info(false, true));
        s.begin_turn_at("go", t0);
        s.apply_at(PaneEvent::CallStarted, t0);
        let wait = PaneEvent::RateLimited {
            retry: 1,
            of: 3,
            wait: Duration::from_secs(2),
        };
        s.apply_at(wait.clone(), t0);
        s.now_override = Some(t0 + Duration::from_secs(3));
        assert_eq!(
            s.wait_word(),
            "rate limited, retrying now · retry 1 of 3",
            "never `in 0s`"
        );
        // The retried call measured, with no text: thinking is back.
        s.apply_at(
            PaneEvent::Status(StatusLine {
                context_estimated: false,
                ..StatusLine::default()
            }),
            t0 + Duration::from_secs(3),
        );
        assert!(
            !s.wait_word().starts_with("rate limited"),
            "{}",
            s.wait_word()
        );
        // A new call ends a wait too.
        s.apply_at(wait, t0);
        s.apply_at(PaneEvent::CallStarted, t0 + Duration::from_secs(3));
        assert_eq!(s.wait_word(), "thinking");
        // A call written but never started (denied, malformed, cut).
        s.apply_at(PaneEvent::ToolPreparing("bash".into()), t0);
        s.apply_at(
            PaneEvent::Status(StatusLine {
                context_estimated: false,
                ..StatusLine::default()
            }),
            t0,
        );
        assert!(!s.wait_word().starts_with("preparing"), "{}", s.wait_word());
    }

    #[test]
    fn the_preparing_label_is_capped_and_a_second_tool_restarts_its_time() {
        let t0 = Instant::now();
        let mut s = PaneState::new(info(false, true));
        s.begin_turn_at("go", t0);
        s.apply_at(PaneEvent::ToolPreparing("x".repeat(200)), t0);
        let w = s.wait_word();
        assert!(w.width() <= "preparing ".len() + 40, "{w}");
        s.apply_at(
            PaneEvent::ToolPreparing("edit".into()),
            t0 + Duration::from_secs(5),
        );
        s.now_override = Some(t0 + Duration::from_secs(6));
        assert_eq!(
            s.live_step(false).unwrap().elapsed,
            Some(Duration::from_secs(1))
        );
    }

    #[test]
    fn a_cd_line_mid_turn_steers_the_model_as_before() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::create_dir(dir.path().join("it's")).unwrap();
        let mut s = PaneState::new(info(false, true));
        s.files_root = Some(dir.path().to_path_buf());
        s.begin_turn("go");
        let a = type_line(&mut s, "cd src");
        assert_eq!(a, PaneAction::None);
        assert_eq!(s.queued, vec!["cd src".to_string()]);
        // Quotes in an unquoted argument are not a path.
        let mut s = PaneState::new(info(false, true));
        s.files_root = Some(dir.path().to_path_buf());
        assert_eq!(
            type_line(&mut s, "cd it's"),
            PaneAction::Submit("cd it's".into())
        );
    }
}

#[cfg(test)]
mod mcp_view_tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn a_busy_slot_keeps_the_last_known_local_server_state() {
        let v = McpView::new(Arc::new(Mutex::new(
            crate::extensions::Extensions::default(),
        )));
        // Free: read now (no server runs).
        assert!(!v.local_running());
        // Known running, then the slot is held: still running.
        v.1.store(true, std::sync::atomic::Ordering::Relaxed);
        let held = v.0.lock().unwrap();
        assert!(v.local_running());
        drop(held);
        // Free again: read now.
        assert!(!v.local_running());
    }
}
